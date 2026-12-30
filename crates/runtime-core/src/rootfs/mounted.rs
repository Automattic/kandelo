//! The volume mounted at `/`, and the files that are open on it.

use super::{
    Inode, InodeMetadata, MetadataTarget, ROOTFS, RootfsState, StatStamp, image_build, kifs_mount,
    split_components,
};
use crate::kernel_memory::with_spare_memory;
use crate::ofd::{DirectoryResume, OfdPath};
use alloc::vec::Vec;
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK};
use wasm_posix_shared::{Errno, WasmStat, WasmStatfs};

pub(super) struct Mounted<'a> {
    pub(super) mount: &'a mut kifs_mount::MountedKifs,
    pub(super) pins: &'a mut [Option<Inode>],
}

impl RootfsState {
    /// Without an image or a disk, `/` is an empty directory whose contents stay
    /// in memory.
    pub(super) fn mounted(&mut self) -> Mounted<'_> {
        let mount = self.kifs.get_or_insert_with(|| {
            image_build::empty().expect("memory for an empty file system")
        });
        Mounted { mount, pins: &mut self.inodes }
    }
}

impl Mounted<'_> {
    pub(super) fn watched_aliases(
        &mut self,
        index: u32,
        dir_id: crate::lock::FileId,
        names: &mut crate::vfs_events::DirectoryIndex,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        let (Ok(pin), crate::lock::FileId::Host { dev: super::ROOTFS_DEV, ino }) = (pin(self.pins, index), dir_id)
        else { return };
        names.matching_positioned(pin.ino, |visit| self.mount.namespace.for_directory(ino, None, visit), emit);
    }

    pub(super) fn stat_stamp(&self, route: u64, inode: u64) -> Option<StatStamp> {
        self.mount.namespace.stat_stamp(route, inode)
    }

    pub(super) fn write_stat_lease_buckets(
        &self,
        inode: u64,
        expected: StatStamp,
        out: &mut [u8],
    ) -> Option<usize> {
        self.mount.namespace.write_stat_lease_buckets(inode, expected, out)
    }

    pub(super) fn lstat(&mut self, path: &[u8]) -> Result<WasmStat, Errno> {
        let (number, record) = self.mount.namespace.lookup_path(path)?;
        Ok(kifs_mount::stat(number, &record))
    }

    /// lstat `path`, and return where the walk stands. A `parent` cursor for
    /// the path's parent makes this one directory lookup.
    pub(super) fn lstat_from(
        &mut self,
        path: &[u8],
        parent: Option<super::RootfsCursor>,
    ) -> Result<(WasmStat, super::RootfsCursor), Errno> {
        let name = path.rsplit(|&b| b == b'/').next().filter(|name| !name.is_empty());
        // Each walk begins at the root, and then takes one name after the other.
        let step = match (parent, name) {
            (Some(super::RootfsCursor(parent)), Some(name)) => Some((parent, name)),
            _ if path == b"/" => Some((crate::kifs_v3::ROOT_INODE, &b"."[..])),
            _ => None,
        };
        if let Some((parent, name)) = step {
            let (number, record) = self.mount.namespace.find(parent, name)?.ok_or(Errno::ENOENT)?;
            return Ok((kifs_mount::stat(number, record), super::RootfsCursor(number)));
        }
        let (number, record) = self.mount.namespace.lookup_path(path)?;
        Ok((kifs_mount::stat(number, &record), super::RootfsCursor(number)))
    }

    pub(super) fn readlink(&mut self, components: &[&[u8]], buf: &mut [u8]) -> Result<usize, Errno> {
        let (number, _) = self.mount.lookup(components)?;
        self.mount.namespace.read_link(number, buf)
    }

    pub(super) fn symlink_target(
        &mut self,
        path: &[&[u8]],
    ) -> Result<Option<crate::IoBuffer<u8>>, Errno> {
        self.mount.symlink_target(path)
    }

    pub(super) fn fstat(&mut self, index: u32) -> Result<WasmStat, Errno> {
        let number = pin(self.pins, index)?.ino;
        Ok(kifs_mount::stat(number, self.mount.namespace.record(number)?.ok_or(Errno::EIO)?))
    }

    pub(super) fn size(&mut self, index: u32) -> Result<i64, Errno> {
        self.mount.size(pin(self.pins, index)?.ino)
    }

    pub(super) fn read_file(&mut self, inode: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.mount.namespace.read_file(inode, offset, buf)
    }

    pub(super) fn archive(&mut self, id: u32) -> Result<(u64, [u8; 32], Vec<u8>), Errno> {
        self.mount.archive(id)
    }

    pub(super) fn directory_handle_path(&self, index: u32) -> Result<OfdPath, Errno> {
        self.mount.directory_handle_path(pin(self.pins, index)?)
    }

    pub(super) fn getdents_for_handle(
        &mut self,
        index: u32,
        buf: &mut [u8],
        offset: i64,
        mount_entries: &[(&[u8], u8, u64)],
        resume: &mut DirectoryResume,
    ) -> Result<(usize, i64, bool), Errno> {
        self.mount.getdents_for_inode(pin(self.pins, index)?.ino, buf, offset, mount_entries, resume)
    }

}

fn pin(pins: &[Option<Inode>], index: u32) -> Result<&Inode, Errno> {
    pins.get(index as usize).and_then(Option::as_ref).ok_or(Errno::EBADF)
}

fn with<R>(run: impl FnOnce(Mounted<'_>) -> Result<R, Errno>) -> Result<R, Errno> {
    ROOTFS.with(|state| run(state.mounted()))
}

pub(super) fn open(path: &[u8], flags: u32, mode: u32, uid: u32, gid: u32) -> Result<i64, Errno> {
    with_spare_memory(|| {
        ROOTFS.with(|state| kifs_mount::open_file(state, &split_components(path), flags, mode, uid, gid))
    })
}

pub(super) fn write(index: u32, offset: i64, buf: &[u8]) -> Result<usize, Errno> {
    with_spare_memory(|| with(|Mounted { mount, pins }| mount.write_file(pins, index, offset as u64, buf)))
}

pub(super) fn truncate(index: u32, length: i64) -> Result<(), Errno> {
    ROOTFS.with(|state| state.truncate_kifs(index, length))
}

pub(super) fn open_directory_handle(path: &OfdPath, found: Option<u64>) -> Result<i64, Errno> {
    ROOTFS.with(|state| kifs_mount::open_directory_handle(state, path, found))
}

pub(super) fn read_directory_entry(
    state: &mut RootfsState,
    index: u32,
    name_buf: &mut [u8],
) -> Result<Option<(u64, u32, usize)>, Errno> {
    let iter = state.dir_iters.get_mut(index as usize).and_then(Option::as_mut).ok_or(Errno::EBADF)?;
    if iter.exhausted {
        return Ok(None);
    }
    let directory = pin(&state.inodes, iter.directory)?;
    state.kifs.as_mut().ok_or(Errno::EIO)?.read_directory_entry(directory, iter, name_buf)
}

fn create_named(path: &[&[u8]], mode: u32, uid: u32, gid: u32, target: Option<&[u8]>) -> Result<(), Errno> {
    with_spare_memory(|| with(|root| root.mount.create_named(path, mode, uid, gid, target)))
}

pub(super) fn mkdir(path: &[&[u8]], mode: u32, uid: u32, gid: u32) -> Result<(), Errno> {
    match path {
        [] => Err(Errno::EEXIST),
        _ => create_named(path, S_IFDIR | (mode & 0o7777), uid, gid, None),
    }
}

pub(super) fn make_mount_directory(path: &[&[u8]]) -> Result<(), Errno> {
    with(|root| match path {
        [] => Err(Errno::EEXIST),
        _ => root.mount.create_mount_directory(path),
    })
}

pub(super) fn rmdir(path: &[&[u8]]) -> Result<(), Errno> {
    with(|Mounted { mount, pins }| mount.remove_name(path, true, pins))
}

pub(super) fn unlink(path: &[&[u8]]) -> Result<(), Errno> {
    with(|Mounted { mount, pins }| mount.remove_name(path, false, pins))
}

pub(super) fn rename(old: &[u8], new: &[u8]) -> Result<Option<u64>, Errno> {
    with(|Mounted { mount, pins }| mount.rename(old, new, pins))
}

pub(super) fn link(old: &[&[u8]], new: &[&[u8]]) -> Result<(), Errno> {
    with(|root| root.mount.link(old, new))
}

pub(super) fn symlink(target: &[u8], path: &[&[u8]], uid: u32, gid: u32) -> Result<(), Errno> {
    create_named(path, S_IFLNK | 0o777, uid, gid, Some(target))
}

pub(super) fn mknod_special(
    path: &[&[u8]],
    mode: u32,
    uid: u32,
    gid: u32,
    type_bits: u32,
) -> Result<(), Errno> {
    create_named(path, type_bits | (mode & 0o7777), uid, gid, None)
}

pub(super) fn update_metadata(
    target: MetadataTarget<'_>,
    update: impl FnOnce(&mut InodeMetadata) -> Result<(), Errno>,
) -> Result<(), Errno> {
    with(|Mounted { mount, pins }| mount.update_metadata(pins, target, update))
}

pub(super) fn sync() -> Result<(), Errno> {
    with(|root| root.mount.sync())
}

pub(super) fn statfs() -> Result<WasmStatfs, Errno> {
    let (mut statfs, in_memory) = with(|root| Ok((root.mount.statfs(), root.mount.is_in_memory())))?;
    if in_memory {
        crate::kernel_memory::limit_free_space(&mut statfs);
    }
    Ok(statfs)
}
