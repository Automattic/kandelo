//! Read the loaded `/` image, a KIFS v3 volume: its files, and each directory
//! when something first looks in it. [`image_check`] decides what is a good
//! image; a boot may read it in pages, and each read of a file checks its own
//! blocks.
use super::image_check::{CheckedImage, Found};
use super::*;
use crate::IoBuffer;
use crate::block_source::BlockSource;
use crate::image_reader::ImageStorage;
use crate::kifs_v3::{
    BLOCK_BYTES, InodeRecord, KifsNamespace, KifsVolume, KifsVolumeRoot, ROOT_INODE,
    deferred::Descriptor,
};
use crate::page_cache::CachedStorage;
use crate::positioned_storage::PositionedStorage;
use crate::prepared_map::{PreparedEntry, PreparedMap};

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

/// Check an image and make its `/` the root. The rest of its names stay in
/// `storage`, the same bytes, until something looks at them. Returns their
/// number. Whoever calls this resets the store before, and when it fails.
pub(super) fn load(
    source: &impl BlockSource,
    storage: Box<dyn PositionedStorage + Send>,
) -> Result<usize, Errno> {
    let mut fifos = Fifos::default();
    let image = image_check::check(source, |found| {
        match found {
            Found::Inode(number, record) => return fifos.inode(number, record),
            Found::Entry { parent, child, .. } => return fifos.entry(parent, child),
            Found::Archive(id, archive) => {
                let entry = ArchiveEntry::new(
                    archive.reference,
                    archive.uri,
                    archive.digest,
                    archive.payload,
                )?;
                ROOTFS.with(|state| state.archives.insert(id, entry));
            }
            Found::Metadata(bytes) => {
                let metadata = own_metadata(bytes)?;
                ROOTFS.with(|state| state.image_metadata = Some(metadata));
            }
            Found::Symlink(..) | Found::Deferred(..) => {}
        }
        Ok(())
    })?;
    let entries = image.entries;
    let (next_inode, root) = (image.next_inode, image.root);
    let pages = crate::page_cache::Source::new();
    let storage = CachedStorage::of(storage, pages, source.len());
    adopt(source.len(), pages, image);
    ROOTFS.with(|state| {
        let mut tree = Box::new(ImageTree::new(Box::new(storage), root));
        let inode = tree.inode(ROOT_INODE, &state.unproven_setid)?;
        // Set rather than raised: an image loaded and written again keeps the
        // numbers it had, and equal inputs keep giving equal images.
        state.next_ino = next_inode;
        state.root = Some(state.insert_inode(inode)?);
        state.image_tree = Some(tree);
        fifos.directories.iter().try_for_each(|directory| read_down_to(state, *directory))
    })?;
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

/// The FIFOs in an image. The kernel finds a FIFO by its path, so it needs
/// their names from the start.
#[derive(Default)]
struct Fifos {
    /// Sorted.
    numbers: IoBuffer<u64>,
    /// The directories they are in.
    directories: IoBuffer<u64>,
}

impl Fifos {
    fn inode(&mut self, number: u64, record: &InodeRecord) -> Result<(), Errno> {
        if record.mode & S_IFMT == S_IFIFO { self.numbers.try_push(number) } else { Ok(()) }
    }

    /// Entries come grouped by directory.
    fn entry(&mut self, parent: u64, child: u64) -> Result<(), Errno> {
        if self.numbers.binary_search(&child).is_ok() && self.directories.last() != Some(&parent) {
            self.directories.try_push(parent)?;
        }
        Ok(())
    }
}

/// The checked image as the place to read a directory from.
pub(super) struct ImageTree {
    namespace: KifsNamespace<Box<dyn PositionedStorage + Send>>,
    /// Where files with several names are in the arena, once one of the names
    /// was read. A file stays there until all its names are gone.
    linked: PreparedMap<u64, u32>,
}

impl ImageTree {
    fn new(storage: Box<dyn PositionedStorage + Send>, root: KifsVolumeRoot) -> Self {
        let mut namespace = KifsNamespace::at_root(storage, root);
        namespace.enable_lookup_cache();
        Self { namespace, linked: PreparedMap::new() }
    }

    /// The inode is gone from the arena.
    pub(super) fn forget(&mut self, number: u64) {
        self.linked.remove(&number);
    }

    #[cfg(test)]
    pub(super) fn is_unlinked(&self, number: u64) -> bool {
        !self.linked.contains_key(&number)
    }

    fn inode(&mut self, number: u64, unproven_setid: &[u64]) -> Result<Inode, Errno> {
        let record = self.namespace.inode(number)?.ok_or(Errno::EIO)?;
        let kind = match record.mode & S_IFMT {
            S_IFDIR if record.size == 0 => InodeKind::Dir(DirectoryEntries::new()),
            S_IFDIR => InodeKind::ImageDirectory { entries: record.size },
            S_IFREG => InodeKind::BaseRegular {
                blob_id: number,
                size: record.size,
                source: BaseSource::Image,
            },
            S_IFLNK => {
                let length = usize::try_from(record.size).map_err(|_| Errno::EIO)?;
                let mut target = IoBuffer::try_filled(length, 0)?;
                if self.namespace.read_link(number, &mut target)? != length {
                    return Err(Errno::EIO);
                }
                InodeKind::Symlink(own_metadata(&target)?)
            }
            special => InodeKind::Special(special),
        };
        let mut inode =
            Inode::new(kind, record.mode & 0o7777, record.uid, record.gid, record.links, number);
        inode.allocated_blocks = record.data_blocks;
        inode.base_dense = record.data_blocks == record.size.div_ceil(BLOCK_BYTES as u64);
        inode.atime_sec = record.accessed.seconds;
        inode.atime_nsec = record.accessed.nanoseconds;
        inode.mtime_sec = record.modified.seconds;
        inode.mtime_nsec = record.modified.nanoseconds;
        inode.ctime_sec = record.changed.seconds;
        inode.ctime_nsec = record.changed.nanoseconds;
        if record.mode & S_IFMT == S_IFREG
            && record.data_blocks == 0
            && let Some((file, payload)) = self.namespace.deferred_file_and_payload(number)?
        {
            defer(&mut inode, record.size, &file, &payload)?;
        }
        if unproven_setid.binary_search(&number).is_ok() {
            inode.demote_setid_unverified();
        }
        Ok(inode)
    }

    /// The names in directory `number`. `new` gets the inodes this puts in the
    /// arena, also when it fails.
    fn read(
        &mut self,
        state: &mut RootfsState,
        number: u64,
        in_var_log: bool,
        new: &mut IoBuffer<u32>,
    ) -> Result<DirectoryEntries<'static>, Errno> {
        // The names after each other, and where each ends.
        let mut bytes = IoBuffer::new();
        let mut children = IoBuffer::new();
        self.namespace.for_directory(number, None, |name, child| {
            bytes.try_reserve(name.len())?;
            bytes.extend_from_slice(name);
            children.try_push((child, bytes.len()))
        })?;
        let mut names = DirectoryEntries::new();
        let mut start = 0;
        for &(child, end) in children.iter() {
            let index = match self.linked.get(&child) {
                Some(index) => *index,
                None => self.add(state, child, new)?,
            };
            state.get_mut(index).ok_or(Errno::EIO)?.in_var_log |= in_var_log;
            names.try_insert(&bytes[start..end], index)?;
            start = end;
        }
        Ok(names)
    }

    fn add(
        &mut self,
        state: &mut RootfsState,
        number: u64,
        new: &mut IoBuffer<u32>,
    ) -> Result<u32, Errno> {
        let inode = self.inode(number, &state.unproven_setid)?;
        let linked = !inode.is_dir() && inode.nlink > 1;
        new.try_reserve(1)?;
        let index = state.insert_inode(inode)?;
        new.push(index);
        if linked {
            let room = PreparedEntry::<u64, u32>::reserve_in(&ROOTFS_METADATA, 0)?;
            let entry = PreparedEntry::new_reserved_in(&ROOTFS_METADATA, number, index, room)?;
            self.linked.insert_prepared(entry);
        }
        Ok(index)
    }
}

/// See [`RootfsState::read_directory`].
pub(super) fn read_directory(state: &mut RootfsState, directory: u32) -> Result<(), Errno> {
    let inode = state.get(directory).ok_or(Errno::ENOENT)?;
    let (number, in_var_log) = (inode.ino, inode.in_var_log);
    let mut tree = state.image_tree.take().ok_or(Errno::EIO)?;
    let mut new = IoBuffer::new();
    let names = tree.read(state, number, in_var_log, &mut new);
    if names.is_err() {
        for &index in new.iter() {
            if let Some(inode) = state.inodes[index as usize].take() {
                tree.forget(inode.ino);
            }
            state.free_inodes.push(index);
        }
    }
    state.image_tree = Some(tree);
    state.get_mut(directory).ok_or(Errno::EIO)?.kind = InodeKind::Dir(names?);
    Ok(())
}

/// Read the directories from `/` to the one numbered `directory`, and that one.
fn read_down_to(state: &mut RootfsState, directory: u64) -> Result<(), Errno> {
    let tree = state.image_tree.as_mut().ok_or(Errno::EIO)?;
    let mut below = IoBuffer::new();
    let mut number = directory;
    while number != ROOT_INODE {
        below.try_push(number)?;
        number = tree.namespace.inode(number)?.ok_or(Errno::EIO)?.parent;
    }
    let mut index = state.root.ok_or(Errno::EIO)?;
    state.read_directory(index)?;
    while let Some(number) = below.pop() {
        let InodeKind::Dir(names) = &state.get(index).ok_or(Errno::EIO)?.kind else {
            return Err(Errno::EIO);
        };
        index = names
            .values()
            .copied()
            .find(|child| state.get(*child).is_some_and(|inode| inode.ino == number))
            .ok_or(Errno::EIO)?;
        state.read_directory(index)?;
    }
    Ok(())
}

/// The addresses of the image's files, with the size of each, unless all its
/// directories were read. Some of the files may have changed since.
pub(super) fn unread_addresses(
    state: &mut RootfsState,
) -> Result<IoBuffer<(IoBuffer<u8>, u64)>, Errno> {
    let mut addresses = IoBuffer::new();
    let unread = |inode: &Inode| matches!(inode.kind, InodeKind::ImageDirectory { .. });
    if !state.inodes.iter().flatten().any(unread) {
        return Ok(addresses);
    }
    let namespace = &mut state.image_tree.as_mut().ok_or(Errno::EIO)?.namespace;
    let mut files = IoBuffer::new();
    namespace.visit_addressed_files(|inode| files.try_push(inode))?;
    for &inode in files.iter() {
        let file = namespace.deferred_file(inode)?.ok_or(Errno::EIO)?;
        if !file.address.is_empty() {
            let size = namespace.inode(inode)?.ok_or(Errno::EIO)?.size;
            addresses.try_push((file.address, size))?;
        }
    }
    Ok(addresses)
}

/// The bytes of this file are elsewhere: at an address of its own, or inside
/// an archive.
fn defer(inode: &mut Inode, size: u64, file: &Descriptor, payload: &[u8]) -> Result<(), Errno> {
    let archive = u32::try_from(file.reference).map_err(|_| Errno::EIO)?;
    let address = own_metadata(&file.address)?;
    if archive == 0 {
        inode.kind =
            InodeKind::BaseRegular { blob_id: inode.ino, size, source: BaseSource::Host };
        inode.deferred_uri = address;
    } else {
        inode.kind = InodeKind::LazyMember { archive_id: archive, source_path: address, size };
    }
    inode.deferred_base = archive == 0;
    inode.base_dense = true;
    inode.deferred_payload = own_metadata(payload)?;
    inode.deferred_digest = file.digest;
    Ok(())
}
