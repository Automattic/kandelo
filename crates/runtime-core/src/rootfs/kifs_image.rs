//! Read the loaded `/` image, a KIFS v3 volume, and load its tree into memory.
//! [`image_check`] decides what is a good image; a boot may read it in pages,
//! and each read of a file checks its own blocks.
use super::image_check::{CheckedImage, Found};
use super::*;
use crate::block_source::BlockSource;
use crate::image_reader::ImageStorage;
use crate::kifs_v3::{
    BLOCK_BYTES, InodeRecord, KifsNamespace, KifsVolume, KifsVolumeRoot, ROOT_INODE,
    deferred::AssembledDescriptor,
};

pub(super) fn read_file(
    source: &impl BlockSource,
    root: KifsVolumeRoot,
    inode: u64,
    offset: u64,
    output: &mut [u8],
) -> Result<usize, Errno> {
    KifsNamespace::at_root(ImageStorage(source), root).read_file(inode, offset, output)
}

/// Yield a file's allocated blocks in order, a batch per tree descent.
pub(super) fn with_file_allocations<Output>(
    source: &impl BlockSource,
    root: KifsVolumeRoot,
    inode: u64,
    range: core::ops::Range<u64>,
    query: impl FnOnce(&mut dyn FnMut() -> Result<Option<u32>, Errno>) -> Result<Output, Errno>,
) -> Result<Output, Errno> {
    let mut volume = KifsVolume::at_root(ImageStorage(source), root);
    let mut batch = [0; 64];
    let (mut used, mut filled) = (0, 0);
    let mut start = range.start;
    query(&mut || {
        if used == filled {
            filled = volume.file_blocks(inode, start..range.end, &mut batch)?;
            used = 0;
            if filled == 0 {
                return Ok(None);
            }
            start = batch[filled - 1] + 1;
        }
        used += 1;
        u32::try_from(batch[used - 1])
            .map(Some)
            .map_err(|_| Errno::EFBIG)
    })
}

/// Load the tree of an image into memory. Returns the number of names.
pub(super) fn load(
    source: &impl BlockSource,
    pages: crate::page_cache::Source,
) -> Result<usize, Errno> {
    let mut loader = Loader { directory: 0 };
    let image = image_check::check(source, |found| loader.add(found))?;
    ROOTFS.with(|state| {
        // Set rather than raised: an image loaded and written again keeps the
        // numbers it had, and equal inputs keep giving equal images.
        state.next_ino = image.next_inode;
        for inode in state.inodes.iter_mut().flatten() {
            if image.unproven_setid.binary_search(&inode.ino).is_ok() {
                inode.demote_setid_unverified();
            }
        }
    });
    let entries = image.entries;
    adopt(source.len(), pages, image);
    Ok(entries)
}

/// Remember a checked image, for its bytes and to make a disk of it.
pub(super) fn adopt(length: u64, pages: crate::page_cache::Source, image: CheckedImage) {
    ROOTFS.with(|state| {
        state.image_capacity_bytes = Some(image.capacity_bytes);
        state.image = Some(ImageGeometry { image_len: length, pages, root: image.root });
        state.unproven_setid = image.unproven_setid;
    });
}

/// Builds the tree while the check goes on. Whoever starts it resets the store
/// before, and when it fails.
struct Loader {
    /// The directory the previous entry was in: entries come grouped.
    directory: u32,
}

impl Loader {
    fn add(&mut self, found: Found<'_>) -> Result<(), Errno> {
        match found {
            Found::Inode(number, record) => self.inode(number, record),
            Found::Entry { parent, name, child } => self.entry(parent, name, child),
            Found::Symlink(inode, target) => {
                let target = own_metadata(target)?;
                with_inode(inode, |inode| {
                    inode.kind = InodeKind::Symlink(target);
                    Ok(())
                })
            }
            Found::Deferred(inode, file) => deferred(inode, &file),
            Found::Archive(id, archive) => {
                let entry = ArchiveEntry::new(
                    archive.reference,
                    archive.uri,
                    archive.digest,
                    archive.payload,
                )?;
                ROOTFS.with(|state| state.archives.insert(id, entry));
                Ok(())
            }
            Found::Metadata(bytes) => {
                let metadata = own_metadata(bytes)?;
                ROOTFS.with(|state| state.image_metadata = Some(metadata));
                Ok(())
            }
        }
    }

    fn inode(&mut self, number: u64, record: &InodeRecord) -> Result<(), Errno> {
        let kind = record.mode & S_IFMT;
        let content = match kind {
            S_IFDIR => InodeKind::Dir(DirectoryEntries::new()),
            // Its `DEFERRED_FILE` attribute, if it has one, comes later.
            S_IFREG => InodeKind::BaseRegular {
                blob_id: number,
                size: record.size,
                source: BaseSource::Image,
            },
            S_IFLNK => InodeKind::Symlink(OwnedMetadata::empty(&ROOTFS_METADATA)),
            _ => InodeKind::Special(kind),
        };
        let mut inode = Inode::new(
            content,
            record.mode & 0o7777,
            record.uid,
            record.gid,
            record.links,
            number,
        );
        inode.allocated_blocks = record.data_blocks;
        inode.base_dense = record.data_blocks == record.size.div_ceil(BLOCK_BYTES as u64);
        inode.atime_sec = record.accessed.seconds;
        inode.atime_nsec = record.accessed.nanoseconds;
        inode.mtime_sec = record.modified.seconds;
        inode.mtime_nsec = record.modified.nanoseconds;
        inode.ctime_sec = record.changed.seconds;
        inode.ctime_nsec = record.changed.nanoseconds;
        ROOTFS.with(|state| {
            let index = state.insert_inode(inode)?;
            if number == ROOT_INODE {
                state.root = Some(index);
            }
            Ok(())
        })
    }

    fn entry(&mut self, parent: u64, name: &[u8], child: u64) -> Result<(), Errno> {
        ROOTFS.with(|state| {
            if state.get(self.directory).is_none_or(|inode| inode.ino != parent) {
                self.directory = position(state, parent)?;
            }
            let child = position(state, child)?;
            match &mut state.get_mut(self.directory).ok_or(Errno::EIO)?.kind {
                InodeKind::Dir(entries) => entries.try_insert(name, child).map(|_| ()),
                _ => Err(Errno::EIO),
            }
        })
    }
}

/// Inodes came in order into an empty arena.
fn position(state: &RootfsState, number: u64) -> Result<u32, Errno> {
    let position = state
        .inodes
        .binary_search_by_key(&number, |inode| inode.as_ref().map_or(0, |inode| inode.ino))
        .map_err(|_| Errno::EIO)?;
    u32::try_from(position).map_err(|_| Errno::EIO)
}

fn with_inode(
    number: u64,
    change: impl FnOnce(&mut Inode) -> Result<(), Errno>,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let index = position(state, number)?;
        change(state.get_mut(index).ok_or(Errno::EIO)?)
    })
}

/// The bytes of this file are elsewhere: at an address of its own, or inside
/// an archive.
fn deferred(inode: u64, file: &AssembledDescriptor<'_>) -> Result<(), Errno> {
    let archive = u32::try_from(file.reference).map_err(|_| Errno::EIO)?;
    let path = own_metadata(file.path)?;
    let uri = own_metadata(file.uri)?;
    let payload = own_metadata(file.payload)?;
    with_inode(inode, |inode| {
        let InodeKind::BaseRegular { size, .. } = inode.kind else { return Err(Errno::EIO) };
        inode.kind = if archive == 0 {
            InodeKind::BaseRegular { blob_id: inode.ino, size, source: BaseSource::Host }
        } else {
            InodeKind::LazyMember { archive_id: archive, source_path: path, size }
        };
        inode.deferred_base = archive == 0;
        inode.base_dense = true;
        inode.deferred_uri = uri;
        inode.deferred_payload = payload;
        inode.deferred_digest = file.digest;
        Ok(())
    })
}
