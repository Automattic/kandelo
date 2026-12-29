//! Build an image on a disk.
//!
//! A builder makes files with the same calls as a computer, and the files go
//! straight to a disk of its own: a KIFS v3 volume in a file that nobody else
//! sees. So neither the contents nor the list of files have to fit in memory.
//! [`export_volume`] then copies the disk as an image.
//!
//! What the image says about itself, and about the archives that its files are
//! in, stays in [`RootfsState`] until then: a builder can change it at any time.
use super::*;
use crate::IoBuffer;
use crate::image_reader::IMAGE_IDENTITY;
use crate::kifs_v3::over_image::OverImage;
use crate::kifs_v3::{
    BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, ImageNote, InodeRecord, Key, KifsVolume, KifsVolumeBuilder, ROOT_INODE, Usage,
    deferred::AssembledDescriptor,
};
use crate::positioned_storage::PositionedStorage;

/// Nobody opens a builder's disk again, so all of them have the same name.
const IDENTITY: [u8; 32] = [0xb1; 32];
/// A builder's disk is as large as its file can become. The image has a size
/// of its own.
const CAPACITY_BLOCKS: u64 = ((1 << 53) - 1) / BLOCK_BYTES as u64;

/// Begin an image with nothing but `/`. `disk` is an empty file.
pub fn build_image(
    mut disk: Box<dyn PositionedStorage + Send>,
    mode: u32,
    uid: u32,
    gid: u32,
) -> Result<(), Errno> {
    let mut root = InodeRecord::new(S_IFDIR | (mode & 0o7777), uid, gid, kifs_mount::now_timestamp());
    (root.links, root.parent) = (2, ROOT_INODE);
    let mut builder = KifsVolumeBuilder::new(&mut disk, CAPACITY_BLOCKS, IDENTITY)?;
    builder.push_metadata(Key::Inode(ROOT_INODE), &root.encode()?)?;
    builder.finish(ROOT_INODE + 1)?;
    mount(disk, IDENTITY)
}

/// `/` of a computer without an image: an empty directory whose contents stay in
/// memory.
pub(super) fn empty() -> Result<kifs_mount::MountedKifs, Errno> {
    let mut volume = Bytes(IoBuffer::new());
    let mut root = InodeRecord::new(S_IFDIR | 0o755, 0, 0, kifs_mount::now_timestamp());
    (root.links, root.parent) = (2, ROOT_INODE);
    let mut builder = KifsVolumeBuilder::new(&mut volume, DEFAULT_VOLUME_BLOCKS, IDENTITY)?;
    builder.push_metadata(Key::Inode(ROOT_INODE), &root.encode()?)?;
    builder.finish(ROOT_INODE + 1)?;
    kifs_mount::MountedKifs::open_in_memory(Box::new(volume), IDENTITY, ImageNote::NO_IMAGE)
}

/// The volume of an empty directory.
struct Bytes(IoBuffer<u8>);

impl PositionedStorage for Bytes {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        let end = start.checked_add(bytes.len()).ok_or(Errno::EIO)?;
        bytes.copy_from_slice(self.0.get(start..end).ok_or(Errno::EIO)?);
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EFBIG)?;
        let end = start.checked_add(bytes.len()).ok_or(Errno::EFBIG)?;
        while self.0.len() < end {
            self.0.try_push(0)?;
        }
        self.0[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.truncate(usize::try_from(length).map_err(|_| Errno::EFBIG)?);
        Ok(())
    }
}

/// Begin an image with the files of another, `base`, which is only read. The
/// changes go to `disk`, an empty file. Returns the number of names, like
/// [`check_image`].
pub fn build_from_image(
    disk: Box<dyn PositionedStorage + Send>,
    mut base: Box<dyn PositionedStorage + Send>,
) -> Result<usize, Errno> {
    let known = Known::check(&mut *base)?;
    let mut disk = OverImage::new(base, disk)?;
    let mut volume = KifsVolume::open(&mut disk, IMAGE_IDENTITY)?;
    kifs_install::adopt_as(&mut volume, IDENTITY, CAPACITY_BLOCKS, &known.image.unproven_setid, None)?;
    mount(Box::new(disk), IDENTITY)?;
    Ok(known.publish())
}

/// Mount a finished image to look into it. Nothing can be written to it.
/// Returns the number of names, like [`check_image`].
pub fn open_image(mut image: Box<dyn PositionedStorage + Send>) -> Result<usize, Errno> {
    let known = Known::check(&mut *image)?;
    mount(image, IMAGE_IDENTITY)?;
    ROOTFS.with(|state| state.building = false);
    Ok(known.publish())
}

fn mount(disk: Box<dyn PositionedStorage + Send>, identity: [u8; 32]) -> Result<(), Errno> {
    let mut mount = kifs_mount::MountedKifs::open(cached(disk), identity)?;
    // Nobody asks a builder what it changed.
    mount.namespace.set_image_note(ImageNote::NO_IMAGE);
    reset();
    ROOTFS.with(|state| {
        state.kifs = Some(mount);
        state.building = true;
    });
    Ok(())
}

/// What a checked image says, apart from its files.
struct Known {
    image: image_check::CheckedImage,
    metadata: Option<OwnedMetadata>,
    archives: BTreeMap<u32, ArchiveEntry>,
}

impl Known {
    fn check(image: &mut dyn PositionedStorage) -> Result<Self, Errno> {
        let source = Source { length: image.len()?, storage: core::cell::RefCell::new(image) };
        let (mut metadata, mut archives) = (None, BTreeMap::new());
        let image = image_check::check(&source, |found| {
            match found {
                image_check::Found::Metadata(bytes) => metadata = Some(own_metadata(bytes)?),
                image_check::Found::Archive(id, archive) => {
                    let (size, digest) = (archive.reference, archive.digest);
                    archives.insert(id, ArchiveEntry::new(size, archive.uri, digest, archive.payload)?);
                }
            }
            Ok(())
        })?;
        Ok(Self { image, metadata, archives })
    }

    fn publish(self) -> usize {
        ROOTFS.with(|state| {
            state.image_capacity_bytes = Some(self.image.capacity_bytes);
            state.image_metadata = self.metadata;
            state.archives = self.archives;
        });
        self.image.entries
    }
}

/// A file as the check reads it.
struct Source<'a> {
    length: u64,
    storage: core::cell::RefCell<&'a mut dyn PositionedStorage>,
}

impl crate::block_source::BlockSource for Source<'_> {
    fn len(&self) -> u64 {
        self.length
    }

    fn read_exact_at(&self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        // As for a boot image: a read past the end means a damaged image.
        let end = offset.checked_add(bytes.len() as u64).ok_or(Errno::EINVAL)?;
        if end > self.length {
            return Err(Errno::EINVAL);
        }
        self.storage.borrow_mut().read_exact_at(offset, bytes)
    }
}

impl RootfsState {
    /// Put what the builder said about the image on its disk.
    pub(super) fn describe_image(&mut self) -> Result<(), Errno> {
        self.mounted();
        let mount = self.kifs.as_mut().ok_or(Errno::EIO)?;
        let metadata = self.image_metadata.as_ref().map(|bytes| bytes.as_slice());
        let archives = self.archives.iter().map(|(id, archive)| {
            (*id, AssembledDescriptor {
                reference: archive.size,
                path: b"",
                uri: &archive.uri,
                payload: &archive.payload,
                digest: archive.digest,
            })
        });
        mount.namespace.describe_image(metadata, archives)
    }

    pub(super) fn built_usage(&mut self) -> Result<Usage, Errno> {
        self.describe_image()?;
        self.mounted().mount.namespace.image_usage()
    }
}

/// Copy the builder's disk as an image of `capacity_blocks`, and read the copy
/// back: every page and every block has a checksum.
pub(super) fn export<S: PositionedStorage>(
    target: S,
    capacity_blocks: u64,
    time: Option<crate::kifs_v3::Timestamp>,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let mount = state.mounted().mount;
        let copy = crate::kifs_v3::Copy { capacity_blocks: Some(capacity_blocks), time, portable: None };
        mount.copy_as_image(target, copy)?.verify()
    })
}

/// A file whose bytes are elsewhere.
pub(super) struct DeferredFile {
    pub size: u64,
    /// The archive it is in, or 0 when it has an address of its own.
    pub archive: u32,
    /// Its path in the archive, or its own address.
    address: IoBuffer<u8>,
    pub digest: [u8; 32],
    pub payload: IoBuffer<u8>,
}

impl DeferredFile {
    pub fn source_path(&self) -> &[u8] {
        if self.archive == 0 { b"" } else { &self.address }
    }

    pub fn uri(&self) -> &[u8] {
        if self.archive == 0 { &self.address } else { b"" }
    }

    fn described(&self) -> AssembledDescriptor<'_> {
        AssembledDescriptor {
            reference: self.archive.into(),
            path: self.source_path(),
            uri: self.uri(),
            payload: &self.payload,
            digest: self.digest,
        }
    }
}

fn deferred_file(
    mount: &mut kifs_mount::MountedKifs,
    inode: u64,
    record: &InodeRecord,
) -> Result<Option<DeferredFile>, Errno> {
    if record.mode & S_IFMT != S_IFREG || record.data_blocks != 0 {
        return Ok(None);
    }
    let found = mount.namespace.deferred_file_and_payload(inode)?;
    found
        .map(|(file, payload)| {
            Ok(DeferredFile {
                size: record.size,
                archive: u32::try_from(file.reference).map_err(|_| Errno::EIO)?,
                address: file.address,
                digest: file.digest,
                payload,
            })
        })
        .transpose()
}

/// The file at `path`: its inode, its size if it is a regular file, and where
/// its bytes are if they are elsewhere.
pub(super) fn look(path: &[u8]) -> Result<(u64, u64, Option<DeferredFile>), Errno> {
    ROOTFS.with(|state| {
        let mount = state.mounted().mount;
        let (inode, record) = mount.lookup(&split_components(path))?;
        let size = if record.mode & S_IFMT == S_IFREG { record.size } else { 0 };
        Ok((inode, size, deferred_file(mount, inode, &record)?))
    })
}

/// Change where the bytes of the deferred file at `path` are, with their
/// digest, or its fetch description.
pub(super) fn describe(
    path: &[u8],
    source: Option<(&[u8], [u8; 32])>,
    payload: Option<&[u8]>,
) -> Result<(), Errno> {
    let (inode, _, file) = look(path)?;
    let file = file.ok_or(Errno::EINVAL)?;
    let mut described = file.described();
    if let Some((uri, digest)) = source {
        (described.uri, described.digest) = (uri, digest);
    }
    if let Some(payload) = payload {
        described.payload = payload;
    }
    ROOTFS.with(|state| {
        let mount = state.mounted().mount;
        mount.namespace.describe_deferred(inode, &described)
    })
}

/// Make a file whose bytes are elsewhere.
pub(super) fn insert_deferred(
    path: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    file: &AssembledDescriptor<'_>,
) -> Result<(), Errno> {
    let time = kifs_mount::now_timestamp();
    let record = InodeRecord::new(S_IFREG | (mode & 0o7777), uid, gid, time);
    ROOTFS.with(|state| {
        let mount = state.mounted().mount;
        let (parent, name) = mount.parent(&split_components(path))?;
        mount.namespace.create_deferred(parent, name, record, size, file).map(|_| ())
    })
}

/// Every deferred file on the disk, in path order.
pub(super) fn visit_deferred(
    mount: &mut kifs_mount::MountedKifs,
    mut visit: impl FnMut(&[u8], u64, &DeferredFile) -> Result<(), Errno>,
) -> Result<(), Errno> {
    // Each directory that the walk is in, and where its name ends in `path`.
    let mut walk = IoBuffer::new();
    let mut path = IoBuffer::new();
    walk.try_push((ROOT_INODE, 0))?;
    let mut name = [0; 255];
    while let Some(&(directory, end)) = walk.last() {
        // What follows is the name visited last: go on after it.
        let after = path.get(end + 1..).filter(|name: &&[u8]| !name.is_empty());
        let Some((length, inode, record)) = mount.namespace.next_dirent(directory, after, &mut name)?
        else {
            walk.pop();
            path.truncate(end);
            continue;
        };
        path.truncate(end);
        path.try_reserve(1 + length)?;
        path.push(b'/');
        path.extend_from_slice(&name[..length]);
        if record.mode & S_IFMT == S_IFDIR {
            walk.try_push((inode, path.len()))?;
        } else if let Some(file) = deferred_file(mount, inode, &record)? {
            visit(&path, inode, &file)?;
        }
    }
    Ok(())
}
