//! Read a finished `/` image without loading it, whichever format it is in.
//!
//! The build tools and the image policy checks look inside images they just
//! wrote or were given. They ask for inodes, names and bytes; how the format
//! stores those is this module's business.
use alloc::vec::Vec;
use core::cell::RefCell;

use wasm_posix_shared::Errno;

use crate::kandelo_image_fs::{self, BlockSource, KandeloImageFs, file_type};
use crate::kifs_v3::{
    BLOCK_BYTES, DEFERRED_FILE, IMAGE_METADATA, Key, KifsNamespace, KifsVolume, ROOT_INODE,
    deferred::AssembledDescriptor,
};
use crate::positioned_storage::PositionedStorage;

/// The identity of a volume that belongs to no computer. A saved computer's
/// volume has its own, and is not complete without its journal, so it is not
/// an image.
pub const IMAGE_IDENTITY: [u8; 32] = [0; 32];

const MAX_SYMLINK_HOPS: u32 = 8;

/// Whether an image is a KIFS v3 volume. The older formats keep their
/// filesystem inside a VFSI container.
pub fn is_volume(source: &impl BlockSource) -> Result<bool, Errno> {
    let mut header = [0; 8];
    if source.len() < header.len() as u64 {
        return Ok(false);
    }
    source
        .read_exact_at(0, &mut header)
        .map_err(kandelo_image_fs::container_errno)?;
    Ok(crate::kifs_v3::is_volume_header(header))
}

/// A read-only view of an image for the volume reader.
pub(crate) struct ImageStorage<'a, S>(pub &'a S);

impl<S: BlockSource> PositionedStorage for ImageStorage<'_, S> {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.len())
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        self.0.read_exact_at(offset, dst)
    }

    fn write_all_at(&mut self, _: u64, _: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    fn truncate(&mut self, _: u64) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
}

/// Open the volume an image is. An image ends where its volume does: more
/// bytes mean this is not the file that was built, and `open` refuses fewer.
pub(crate) fn open_volume<S: BlockSource>(
    source: &S,
) -> Result<KifsVolume<ImageStorage<'_, S>>, Errno> {
    let volume = KifsVolume::open(ImageStorage(source), IMAGE_IDENTITY)?;
    if volume.committed_bytes()? != source.len() {
        return Err(Errno::EIO);
    }
    Ok(volume)
}

pub struct ImageStat {
    pub mode: u32,
    pub links: u32,
    pub uid: u32,
    pub gid: u32,
    /// The length a program sees, also when the bytes are elsewhere. Zero for
    /// a directory, whose length is up to the format.
    pub size: u64,
}

pub struct ImageEntry {
    pub inode: u64,
    pub name: Vec<u8>,
}

/// A file whose bytes are not in the image.
pub struct DeferredFile {
    pub inode: u64,
    pub size: u64,
    /// The archive it is a member of, or 0 when it has an address of its own.
    pub archive: u32,
    pub path: Vec<u8>,
    pub uri: Vec<u8>,
    pub digest: [u8; 32],
    pub payload: Vec<u8>,
}

pub struct ImageArchive {
    pub id: u32,
    pub size: u64,
    pub uri: Vec<u8>,
}

enum Format<'a, S: BlockSource> {
    Container {
        fs: KandeloImageFs<crate::rootfs::SubSource<'a, S>>,
        version: u32,
        flags: u32,
    },
    Volume(RefCell<KifsNamespace<ImageStorage<'a, S>>>),
}

pub struct ImageReader<'a, S: BlockSource> {
    format: Format<'a, S>,
    metadata: Option<Vec<u8>>,
    /// Sorted by inode.
    deferred: Vec<DeferredFile>,
    archives: Vec<ImageArchive>,
}

impl<'a, S: BlockSource> ImageReader<'a, S> {
    pub fn open(source: &'a S) -> Result<Self, Errno> {
        if is_volume(source)? {
            Self::open_volume(source)
        } else {
            Self::open_container(source)
        }
    }

    fn open_container(source: &'a S) -> Result<Self, Errno> {
        // The kernel refuses these too; see `rootfs::load_image`.
        if kandelo_image_fs::kernel_lazy_span(source)?.is_some() {
            return Err(Errno::EOPNOTSUPP);
        }
        let (offset, len) = kandelo_image_fs::kandelo_image_span(source)?;
        let fs = KandeloImageFs::mount(crate::rootfs::SubSource { inner: source, offset, len })?;
        let metadata = kandelo_image_fs::metadata_span(source)?
            .map(|(offset, length)| {
                let mut bytes = alloc::vec![0; usize::try_from(length).map_err(|_| Errno::EINVAL)?];
                source.read_exact_at(offset, &mut bytes)?;
                Ok::<_, Errno>(bytes)
            })
            .transpose()?;
        let section = fs.deferred_section()?.unwrap_or_default();
        let mut deferred: Vec<_> = section
            .records
            .into_iter()
            .map(|record| DeferredFile {
                inode: u64::from(record.ino),
                size: record.size,
                archive: record.archive_id,
                path: record.source_path,
                uri: record.uri,
                digest: record.digest,
                payload: record.payload,
            })
            .collect();
        deferred.sort_unstable_by_key(|file| file.inode);
        let archives = section
            .archives
            .into_iter()
            .map(|archive| ImageArchive {
                id: archive.archive_id,
                size: archive.bytes,
                uri: archive.uri,
            })
            .collect();
        let version = fs.geometry().version;
        let flags = kandelo_image_fs::container_flags(source)?;
        Ok(Self { format: Format::Container { fs, version, flags }, metadata, deferred, archives })
    }

    fn open_volume(source: &'a S) -> Result<Self, Errno> {
        #[derive(Clone, Copy, PartialEq)]
        enum Owner {
            Attribute(u64, u32),
            Archive(u32),
        }
        let mut volume = open_volume(source)?;
        let mut streams: Vec<(Owner, Vec<u8>)> = Vec::new();
        volume.visit_verified(|key, value| {
            let owner = match key {
                Key::Attribute { inode, kind, .. } => Owner::Attribute(inode, kind),
                Key::Archive { id, .. } => Owner::Archive(id),
                _ => return Ok(()),
            };
            match streams.last_mut() {
                Some((last, bytes)) if *last == owner => bytes.extend_from_slice(value),
                _ => streams.push((owner, value.to_vec())),
            }
            Ok(())
        })?;
        let mut namespace = KifsNamespace::open(volume)?;
        let (mut metadata, mut deferred, mut archives) = (None, Vec::new(), Vec::new());
        for (owner, bytes) in streams {
            match owner {
                Owner::Attribute(ROOT_INODE, IMAGE_METADATA) => metadata = Some(bytes),
                Owner::Attribute(inode, DEFERRED_FILE) => {
                    let file = AssembledDescriptor::decode(&bytes, false)?;
                    deferred.push(DeferredFile {
                        inode,
                        size: namespace.inode(inode)?.ok_or(Errno::EIO)?.size,
                        archive: u32::try_from(file.reference).map_err(|_| Errno::EIO)?,
                        path: file.path.to_vec(),
                        uri: file.uri.to_vec(),
                        digest: file.digest,
                        payload: file.payload.to_vec(),
                    });
                }
                Owner::Attribute(..) => {}
                Owner::Archive(id) => {
                    let archive = AssembledDescriptor::decode(&bytes, true)?;
                    archives.push(ImageArchive {
                        id,
                        size: archive.reference,
                        uri: archive.uri.to_vec(),
                    });
                }
            }
        }
        Ok(Self {
            format: Format::Volume(RefCell::new(namespace)),
            metadata,
            deferred,
            archives,
        })
    }

    pub fn format_version(&self) -> u32 {
        match &self.format {
            Format::Container { version, .. } => *version,
            Format::Volume(_) => crate::kifs_v3::VERSION,
        }
    }

    /// The flags word of the older container. A volume has none.
    pub fn container_flags(&self) -> u32 {
        match &self.format {
            Format::Container { flags, .. } => *flags,
            Format::Volume(_) => 0,
        }
    }

    pub fn metadata(&self) -> Option<&[u8]> {
        self.metadata.as_deref()
    }

    pub fn deferred_files(&self) -> &[DeferredFile] {
        &self.deferred
    }

    pub fn deferred_file(&self, inode: u64) -> Option<&DeferredFile> {
        self.deferred
            .binary_search_by_key(&inode, |file| file.inode)
            .ok()
            .map(|position| &self.deferred[position])
    }

    pub fn archives(&self) -> &[ImageArchive] {
        &self.archives
    }

    /// The size the image may grow to.
    pub fn capacity_bytes(&self) -> Result<u64, Errno> {
        match &self.format {
            Format::Container { fs, .. } => fs.growth_ceiling_bytes(),
            Format::Volume(namespace) => namespace
                .borrow()
                .usage()
                .capacity_blocks
                .checked_mul(BLOCK_BYTES as u64)
                .ok_or(Errno::EIO),
        }
    }

    /// Inodes left in the table the older formats reserve. A volume makes an
    /// inode from free space, so it has no such count.
    pub fn free_inodes(&self) -> Result<Option<u64>, Errno> {
        match &self.format {
            Format::Container { fs, .. } => fs.statfs().map(|statfs| Some(statfs.f_ffree)),
            Format::Volume(_) => Ok(None),
        }
    }

    pub fn stat(&self, inode: u64) -> Result<ImageStat, Errno> {
        let mut stat = match &self.format {
            Format::Container { fs, .. } => {
                let stat = fs.stat_ino(container_inode(inode)?)?;
                ImageStat {
                    mode: stat.mode,
                    links: stat.nlink,
                    uid: stat.uid,
                    gid: stat.gid,
                    size: stat.size,
                }
            }
            Format::Volume(namespace) => {
                let record = namespace.borrow_mut().inode(inode)?.ok_or(Errno::ENOENT)?;
                ImageStat {
                    mode: record.mode,
                    links: record.links,
                    uid: record.uid,
                    gid: record.gid,
                    size: record.size,
                }
            }
        };
        if file_type(stat.mode) == 0x4000 {
            stat.size = 0;
        } else if let Some(file) = self.deferred_file(inode) {
            stat.size = file.size;
        }
        Ok(stat)
    }

    /// A directory's entries, without `.` and `..`.
    pub fn read_dir(&self, inode: u64) -> Result<Vec<ImageEntry>, Errno> {
        match &self.format {
            Format::Container { fs, .. } => Ok(fs
                .read_dir(container_inode(inode)?)?
                .into_iter()
                .filter(|entry| !matches!(entry.name.as_slice(), b"." | b".."))
                .map(|entry| ImageEntry { inode: u64::from(entry.ino), name: entry.name })
                .collect()),
            Format::Volume(namespace) => {
                let mut entries = Vec::new();
                namespace.borrow_mut().export_directory(inode, |name, inode| {
                    entries.push(ImageEntry { inode, name: name.to_vec() });
                    Ok(())
                })?;
                Ok(entries)
            }
        }
    }

    pub fn read_at(&self, inode: u64, offset: u64, output: &mut [u8]) -> Result<usize, Errno> {
        match &self.format {
            Format::Container { fs, .. } => fs.read_at(container_inode(inode)?, offset, output),
            Format::Volume(namespace) => namespace.borrow_mut().read_file(inode, offset, output),
        }
    }

    pub fn read_link(&self, inode: u64) -> Result<Vec<u8>, Errno> {
        match &self.format {
            Format::Container { fs, .. } => fs.read_link(container_inode(inode)?),
            Format::Volume(namespace) => {
                let size = self.stat(inode)?.size;
                if size > wasm_posix_shared::platform_limits::PATH_MAX_BYTES as u64 {
                    return Err(Errno::EIO);
                }
                let mut target = alloc::vec![0; size as usize];
                namespace.borrow_mut().read_link(inode, &mut target)?;
                Ok(target)
            }
        }
    }

    /// The inode an absolute path names.
    pub fn resolve(&self, path: &[u8], follow_final: bool) -> Result<u64, Errno> {
        if path.first() != Some(&b'/') {
            return Err(Errno::EINVAL);
        }
        let components = |path: &[u8]| -> Vec<Vec<u8>> {
            path.split(|&byte| byte == b'/')
                .filter(|name| !matches!(*name, b"" | b"."))
                .map(<[u8]>::to_vec)
                .rev()
                .collect()
        };
        // Last component first, so a symlink's target goes on the end.
        let mut left = components(path);
        let mut parents = Vec::new();
        let mut current = ROOT_INODE;
        let mut hops = 0;
        while let Some(name) = left.pop() {
            if file_type(self.stat(current)?.mode) != 0x4000 {
                return Err(Errno::ENOTDIR);
            }
            if name == b".." {
                current = parents.pop().unwrap_or(ROOT_INODE);
                continue;
            }
            let child = self.lookup(current, &name)?;
            if file_type(self.stat(child)?.mode) == 0xa000 && (follow_final || !left.is_empty()) {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(Errno::ELOOP);
                }
                let target = self.read_link(child)?;
                if target.first() == Some(&b'/') {
                    current = ROOT_INODE;
                    parents.clear();
                }
                left.extend(components(&target));
                continue;
            }
            parents.push(current);
            current = child;
        }
        Ok(current)
    }

    fn lookup(&self, directory: u64, name: &[u8]) -> Result<u64, Errno> {
        match &self.format {
            Format::Container { fs, .. } => {
                fs.lookup(container_inode(directory)?, name).map(u64::from)
            }
            Format::Volume(namespace) => Ok(namespace
                .borrow_mut()
                .lookup(directory, name)?
                .ok_or(Errno::ENOENT)?
                .0),
        }
    }
}

fn container_inode(inode: u64) -> Result<u32, Errno> {
    u32::try_from(inode).map_err(|_| Errno::ENOENT)
}
