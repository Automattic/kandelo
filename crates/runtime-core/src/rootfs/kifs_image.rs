//! Load a `/` image that is itself a KIFS v3 volume.
//!
//! One pass over the volume checks it and builds the tree. Records arrive in
//! key order: inodes, directory entries, file blocks, attributes, archives.
//! Each kind therefore finds what it refers to already in place, and every
//! promise an inode record makes (links, size, blocks) is counted down as the
//! records that keep it arrive.
//!
//! An image can come from anyone, and its checksums only show that it was not
//! damaged on the way. So nothing here trusts one record to agree with another.
use super::*;
use crate::IoBuffer;
use crate::kandelo_image_fs::BlockSource;
use crate::kifs_v3::{
    BLOCK_BYTES, DEFERRED_FILE, IMAGE_METADATA, InodeRecord, Key, KifsNamespace, KifsVolume,
    KifsVolumeRoot, ROOT_INODE, SYMLINK_TARGET, deferred::AssembledDescriptor,
};
use crate::positioned_storage::PositionedStorage;

/// The identity of a volume that belongs to no computer. A saved computer's
/// volume has its own, and is not complete without its journal, so it is not
/// an image.
pub(super) const IMAGE_IDENTITY: [u8; 32] = [0; 32];

/// A read-only view of the image for the volume reader.
struct ImageStorage<'a, S>(&'a S);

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

pub(super) fn is_volume(source: &impl BlockSource) -> Result<bool, Errno> {
    let mut header = [0; 8];
    if source.len() < header.len() as u64 {
        return Ok(false);
    }
    source
        .read_exact_at(0, &mut header)
        .map_err(crate::kandelo_image_fs::container_errno)?;
    Ok(crate::kifs_v3::is_volume_header(header))
}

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

/// An inode's record, and what is still missing before the volume has kept it.
struct Node {
    number: u64,
    /// For a directory, the parent its record names. For a file, its size.
    parent_or_size: u64,
    /// Directory entries, file blocks, or symlink bytes still to come.
    contents_left: u64,
    links_left: u32,
    index: u32,
    kind: u32,
    /// A directory whose single name has arrived.
    named: bool,
}

struct Loader {
    nodes: IoBuffer<Node>,
    entries: usize,
    /// The directory the previous entry was in: entries come grouped.
    directory: usize,
    stream: Option<Stream>,
    /// Archives that members refer to, sorted.
    archives: IoBuffer<u32>,
}

/// One attribute or archive being put back together from its chunks.
struct Stream {
    owner: StreamOwner,
    chunks: u32,
    bytes: IoBuffer<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum StreamOwner {
    Attribute { inode: u64, kind: u32 },
    Archive(u32),
}

pub(super) fn load(
    source: &impl BlockSource,
    pages: crate::page_cache::Source,
) -> Result<usize, Errno> {
    let mut volume = KifsVolume::open(ImageStorage(source), IMAGE_IDENTITY)?;
    // An image ends where its volume does. More bytes mean this is not the
    // file that was built, and fewer were refused by `open`.
    if volume.committed_bytes()? != source.len() {
        return Err(Errno::EIO);
    }
    let capacity_bytes = volume
        .usage()
        .capacity_blocks
        .checked_mul(BLOCK_BYTES as u64)
        .ok_or(Errno::EIO)?;
    let mut loader = Loader {
        nodes: IoBuffer::new(),
        entries: 0,
        directory: 0,
        stream: None,
        archives: IoBuffer::new(),
    };
    volume.visit_verified(|key, value| loader.record(key, value))?;
    loader.finish()?;
    ROOTFS.with(|state| {
        // Set rather than raised: an image loaded and written again keeps the
        // numbers it had, and equal inputs keep giving equal images.
        state.next_ino = volume.next_inode();
        state.image_capacity_bytes = Some(capacity_bytes);
        state.image = Some(ImageGeometry {
            image_len: source.len(),
            capacity_bytes,
            pages,
            body: ImageBody::Volume(volume.root()),
        });
    });
    demote_unverifiable_setid();
    crate::seal::verify_cohorts(&archive_payloads()?)?;
    Ok(loader.entries + 1)
}

impl Loader {
    fn record(&mut self, key: Key<'_>, value: &[u8]) -> Result<(), Errno> {
        match key {
            Key::Inode(number) => {
                let record = InodeRecord::decode(value.try_into().map_err(|_| Errno::EIO)?)?;
                self.inode(number, record)
            }
            Key::Dirent { parent, name } => {
                let child = u64::from_le_bytes(value.try_into().map_err(|_| Errno::EIO)?);
                self.entry(parent, name, child)
            }
            Key::Block { inode, block } => {
                let node = self.node_mut(inode)?;
                if node.kind != S_IFREG || block >= node.parent_or_size.div_ceil(BLOCK_BYTES as u64)
                {
                    return Err(Errno::EIO);
                }
                count_down(&mut node.contents_left)
            }
            Key::Attribute { inode, kind, chunk } => {
                self.chunk(StreamOwner::Attribute { inode, kind }, chunk, value)
            }
            Key::Archive { id, chunk } => self.chunk(StreamOwner::Archive(id), chunk, value),
            // An open file that lost its last name. Only a mounted computer
            // has one, and a compacted image has none.
            Key::Orphan(_) => Err(Errno::EIO),
        }
    }

    fn inode(&mut self, number: u64, record: InodeRecord) -> Result<(), Errno> {
        let kind = record.mode & S_IFMT;
        let (content, contents_left, links_left) = match kind {
            S_IFDIR => (
                InodeKind::Dir(DirectoryEntries::new()),
                record.size,
                record.links.checked_sub(2).ok_or(Errno::EIO)?,
            ),
            S_IFREG => (
                // Its `DEFERRED_FILE` attribute, if it has one, comes later.
                InodeKind::BaseRegular {
                    blob_id: number,
                    size: record.size,
                    source: BaseSource::Image,
                },
                record.data_blocks,
                record.links,
            ),
            S_IFLNK if record.size != 0 => (
                InodeKind::Symlink(OwnedMetadata::empty(&ROOTFS_METADATA)),
                record.size,
                record.links,
            ),
            S_IFIFO | S_IFSOCK if record.size == 0 => (InodeKind::Special(kind), 0, record.links),
            _ => return Err(Errno::EIO),
        };
        // `/` is the one inode without a name, and the first record.
        if (number == ROOT_INODE) != self.nodes.is_empty()
            || (number == ROOT_INODE && (kind != S_IFDIR || record.parent != ROOT_INODE))
            || record.links == 0
            || i64::try_from(record.size).is_err()
        {
            return Err(Errno::EIO);
        }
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
        let index = ROOTFS.with(|state| {
            let index = state.insert_inode(inode)?;
            if number == ROOT_INODE {
                state.root = Some(index);
            }
            Ok::<_, Errno>(index)
        })?;
        self.nodes.try_push(Node {
            number,
            parent_or_size: if kind == S_IFDIR {
                record.parent
            } else {
                record.size
            },
            contents_left,
            links_left,
            index,
            kind,
            named: number == ROOT_INODE,
        })
    }

    fn entry(&mut self, parent: u64, name: &[u8], child: u64) -> Result<(), Errno> {
        if self
            .nodes
            .get(self.directory)
            .is_none_or(|node| node.number != parent)
        {
            self.directory = self.position(parent)?;
        }
        let position = self.position(child)?;
        let node = &mut self.nodes[position];
        let index = node.index;
        let is_directory = node.kind == S_IFDIR;
        if is_directory {
            if node.named || node.parent_or_size != parent {
                return Err(Errno::EIO);
            }
            node.named = true;
        } else {
            node.links_left = node.links_left.checked_sub(1).ok_or(Errno::EIO)?;
        }
        let directory = &mut self.nodes[self.directory];
        if directory.kind != S_IFDIR {
            return Err(Errno::EIO);
        }
        if is_directory {
            directory.links_left = directory.links_left.checked_sub(1).ok_or(Errno::EIO)?;
        }
        count_down(&mut directory.contents_left)?;
        let directory = directory.index;
        self.entries += 1;
        ROOTFS.with(
            |state| match &mut state.get_mut(directory).ok_or(Errno::EIO)?.kind {
                InodeKind::Dir(entries) => entries.try_insert(name, index).map(|_| ()),
                _ => Err(Errno::EIO),
            },
        )
    }

    fn chunk(&mut self, owner: StreamOwner, chunk: u32, value: &[u8]) -> Result<(), Errno> {
        if self
            .stream
            .as_ref()
            .is_none_or(|stream| stream.owner != owner)
        {
            self.finish_stream()?;
            self.stream = Some(Stream {
                owner,
                chunks: 0,
                bytes: IoBuffer::new(),
            });
        }
        let stream = self.stream.as_mut().ok_or(Errno::EIO)?;
        // Every chunk but the last is full.
        if chunk != stream.chunks
            || stream.bytes.len() != chunk as usize * crate::filesystem_tree::MAX_VALUE_BYTES
        {
            return Err(Errno::EIO);
        }
        stream.chunks = chunk.checked_add(1).ok_or(Errno::EIO)?;
        stream.bytes.try_reserve(value.len())?;
        stream.bytes.extend_from_slice(value);
        Ok(())
    }

    fn finish_stream(&mut self) -> Result<(), Errno> {
        let Some(Stream { owner, bytes, .. }) = self.stream.take() else {
            return Ok(());
        };
        match owner {
            StreamOwner::Attribute {
                inode: ROOT_INODE,
                kind: IMAGE_METADATA,
            } => {
                // `EPROTO`, not `EIO`: the image is whole, and was built for
                // another kernel. See `load_image_inner`.
                crate::image_policy::check_declared_abi(
                    Some(&bytes),
                    wasm_posix_shared::ABI_VERSION,
                )
                .map_err(|_| Errno::EPROTO)?;
                let metadata = own_metadata(&bytes)?;
                ROOTFS.with(|state| state.image_metadata = Some(metadata));
                Ok(())
            }
            StreamOwner::Attribute {
                inode,
                kind: SYMLINK_TARGET,
            } => {
                let node = self.node_mut(inode)?;
                if node.kind != S_IFLNK || node.contents_left != bytes.len() as u64 {
                    return Err(Errno::EIO);
                }
                node.contents_left = 0;
                let index = node.index;
                let target = own_metadata(&bytes)?;
                ROOTFS.with(|state| {
                    state.get_mut(index).ok_or(Errno::EIO)?.kind = InodeKind::Symlink(target);
                    Ok(())
                })
            }
            StreamOwner::Attribute {
                inode,
                kind: DEFERRED_FILE,
            } => self.deferred(inode, &bytes),
            StreamOwner::Attribute { .. } => Err(Errno::EIO),
            StreamOwner::Archive(id) => {
                let archive = AssembledDescriptor::decode(&bytes, true)?;
                let entry = ArchiveEntry::new(
                    archive.reference,
                    archive.uri,
                    archive.digest,
                    archive.payload,
                )?;
                ROOTFS.with(|state| state.archives.insert(id, entry));
                Ok(())
            }
        }
    }

    /// The bytes of this file are elsewhere: at an address of its own, or
    /// inside an archive.
    fn deferred(&mut self, inode: u64, bytes: &[u8]) -> Result<(), Errno> {
        let node = self.node_mut(inode)?;
        let index = node.index;
        let size = node.parent_or_size;
        let file = AssembledDescriptor::decode(bytes, false)?;
        let archive = u32::try_from(file.reference).map_err(|_| Errno::EIO)?;
        let path = own_metadata(file.path)?;
        let uri = own_metadata(file.uri)?;
        let payload = own_metadata(file.payload)?;
        if archive != 0 {
            if let Err(slot) = self.archives.binary_search(&archive) {
                self.archives.try_reserve(1)?;
                self.archives.insert(slot, archive);
            }
        }
        ROOTFS.with(|state| {
            let inode = state.get_mut(index).ok_or(Errno::EIO)?;
            // Not a regular file, or one that also has blocks of its own.
            if !matches!(inode.kind, InodeKind::BaseRegular { .. }) || inode.allocated_blocks != 0 {
                return Err(Errno::EIO);
            }
            inode.kind = if archive == 0 {
                InodeKind::BaseRegular {
                    blob_id: inode.ino,
                    size,
                    source: BaseSource::Host,
                }
            } else {
                InodeKind::LazyMember {
                    archive_id: archive,
                    source_path: path,
                    size,
                }
            };
            inode.deferred_base = archive == 0;
            inode.base_dense = true;
            inode.deferred_uri = uri;
            inode.deferred_payload = payload;
            inode.deferred_digest = file.digest;
            Ok(())
        })
    }

    /// Everything promised has arrived, and every directory hangs off `/`.
    fn finish(&mut self) -> Result<(), Errno> {
        self.finish_stream()?;
        let unkept = |node: &Node| {
            (node.kind == S_IFDIR && !node.named) || node.links_left != 0 || node.contents_left != 0
        };
        if self.nodes.is_empty() || self.nodes.iter().any(unkept) {
            return Err(Errno::EIO);
        }
        ROOTFS.with(|state| {
            if self
                .archives
                .iter()
                .any(|id| !state.archives.contains_key(id))
            {
                return Err(Errno::EIO);
            }
            Ok(())
        })?;
        self.reach_every_directory()
    }

    /// Each directory has one name, in the parent its record gives. A loop of
    /// directories satisfies that too, and no path would ever enter it. Climb
    /// from each one to a directory already known to reach `/`.
    fn reach_every_directory(&mut self) -> Result<(), Errno> {
        // `contents_left` is zero everywhere now; reuse it as the mark of the
        // climb that passed through.
        self.nodes[0].contents_left = u64::MAX;
        for start in 0..self.nodes.len() {
            if self.nodes[start].kind != S_IFDIR {
                continue;
            }
            let climb = start as u64 + 1;
            let mut position = start;
            while self.nodes[position].contents_left == 0 {
                self.nodes[position].contents_left = climb;
                position = self.position(self.nodes[position].parent_or_size)?;
                if self.nodes[position].contents_left == climb {
                    return Err(Errno::EIO);
                }
            }
        }
        Ok(())
    }

    fn position(&self, number: u64) -> Result<usize, Errno> {
        self.nodes
            .binary_search_by_key(&number, |node| node.number)
            .map_err(|_| Errno::EIO)
    }

    fn node_mut(&mut self, number: u64) -> Result<&mut Node, Errno> {
        let position = self.position(number)?;
        Ok(&mut self.nodes[position])
    }
}

fn count_down(left: &mut u64) -> Result<(), Errno> {
    *left = left.checked_sub(1).ok_or(Errno::EIO)?;
    Ok(())
}
