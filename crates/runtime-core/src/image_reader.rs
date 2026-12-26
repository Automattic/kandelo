//! Read a finished `/` image without loading it.
//!
//! The build tools and the image policy checks look inside images they just
//! wrote or were given. They ask for inodes, names and bytes; how the format
//! stores those is this module's business.
use alloc::vec::Vec;
use core::cell::RefCell;

use wasm_posix_shared::Errno;

use crate::block_source::BlockSource;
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

pub fn file_type(mode: u32) -> u32 {
    mode & 0xf000
}

/// Open the volume an image is. An image ends where its volume does: more
/// bytes mean this is not the file that was built, and `open` refuses fewer.
///
/// `EOPNOTSUPP` for an image in a format from before KIFS v3, which starts
/// with `VFSI`. Such an image has to be built again.
pub(crate) fn open_volume<S: BlockSource>(
    source: &S,
) -> Result<KifsVolume<ImageStorage<'_, S>>, Errno> {
    let mut magic = [0; 4];
    if source.len() < magic.len() as u64 {
        return Err(Errno::EINVAL);
    }
    source.read_exact_at(0, &mut magic)?;
    if magic == *b"VFSI" {
        return Err(Errno::EOPNOTSUPP);
    }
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

pub struct ImageReader<'a, S: BlockSource> {
    volume: RefCell<KifsNamespace<ImageStorage<'a, S>>>,
    metadata: Option<Vec<u8>>,
    /// Sorted by inode.
    deferred: Vec<DeferredFile>,
    archives: Vec<ImageArchive>,
}

impl<'a, S: BlockSource> ImageReader<'a, S> {
    pub fn open(source: &'a S) -> Result<Self, Errno> {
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
            volume: RefCell::new(namespace),
            metadata,
            deferred,
            archives,
        })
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
        self.volume
            .borrow()
            .usage()
            .capacity_blocks
            .checked_mul(BLOCK_BYTES as u64)
            .ok_or(Errno::EIO)
    }

    pub fn stat(&self, inode: u64) -> Result<ImageStat, Errno> {
        let record = self.volume.borrow_mut().inode(inode)?.ok_or(Errno::ENOENT)?;
        let mut stat = ImageStat {
            mode: record.mode,
            links: record.links,
            uid: record.uid,
            gid: record.gid,
            size: record.size,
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
        let mut entries = Vec::new();
        self.volume.borrow_mut().for_directory(inode, None, |name, inode| {
            entries.push(ImageEntry { inode, name: name.to_vec() });
            Ok(())
        })?;
        Ok(entries)
    }

    pub fn read_at(&self, inode: u64, offset: u64, output: &mut [u8]) -> Result<usize, Errno> {
        self.volume.borrow_mut().read_file(inode, offset, output)
    }

    pub fn read_link(&self, inode: u64) -> Result<Vec<u8>, Errno> {
        let size = self.stat(inode)?.size;
        if size > wasm_posix_shared::platform_limits::PATH_MAX_BYTES as u64 {
            return Err(Errno::EIO);
        }
        let mut target = alloc::vec![0; size as usize];
        self.volume.borrow_mut().read_link(inode, &mut target)?;
        Ok(target)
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
        Ok(self.volume.borrow_mut().lookup(directory, name)?.ok_or(Errno::ENOENT)?.0)
    }
}
