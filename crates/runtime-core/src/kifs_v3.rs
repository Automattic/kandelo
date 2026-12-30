//! Positioned storage for KIFS v3. Each complete transaction changes the live
//! tree of namespace records and checksummed file blocks. Publication flushes
//! its appended pages before updating both durable root replicas.
use crate::IoBuffer;
use crate::filesystem_tree::{
    CHILD_BYTES,
    EncodedKey, MAX_LEVEL, MAX_VALUE_BYTES, PAGE_BYTES, Page, PageBuilder, PageRef, decode_key,
};
use crate::positioned_storage::PositionedStorage;
pub(crate) mod checksum;
mod coalescing;
use coalescing::{ChangeMap, Epoch};
mod page_cache;
#[doc(hidden)]
pub mod redo_journal;
pub(crate) mod stat_invalidation;
mod record_cache;
mod stream_cursor;
pub(crate) mod image_copy;
mod image_note;
pub(crate) use image_note::ImageNote;
pub(crate) mod over_image;
use image_copy::ImageEdits;
pub(crate) use image_copy::{Copy, Portable};
use page_cache::PageCache;
use record_cache::RecordCache;
use stream_cursor::StreamCursor;
use wasm_posix_shared::Errno;
use wasm_posix_shared::mode::{S_IFMT, S_IFREG};

pub use crate::filesystem_tree::NamespaceKey as Key;

mod namespace;
#[cfg(test)]
pub(crate) use namespace::NEXT_DIRENT_CALLS;
pub(crate) use namespace::{INODE_BYTES, deferred};
pub use namespace::{
    DEFERRED_FILE, IMAGE_METADATA, InodeRecord, KifsNamespace, ROOT_INODE, SYMLINK_TARGET,
    Timestamp,
};

pub const BLOCK_BYTES: usize = 4096;
pub const DEFAULT_VOLUME_BLOCKS: u64 = 1024 * 1024 * 1024 / BLOCK_BYTES as u64;
const STORAGE_START: u64 = 2 * BLOCK_BYTES as u64;
const BLOCK_UNITS: u64 = (BLOCK_BYTES / PAGE_BYTES) as u64;
const MAX_STORAGE_BYTES: u64 = (1 << 53) - 1;
const SUPERBLOCK_BYTES: usize = 168;
const CHECKSUM_START: usize = 136;
const MAGIC: &[u8; 4] = b"KIFS";
pub(crate) const VERSION: u32 = 3;

/// `f_type` of a mounted volume: "KIFS" in ASCII.
///
/// `host/src/kernel/statfs.ts` reports the same value, so a program sees one
/// filesystem type whichever side answers `statfs`.
pub const SUPER_MAGIC: u32 = 0x5346_494B;
const LIVE_DIGEST: [u8; 32] = [0; 32];

fn metadata_cache_budget() -> usize {
    (crate::io_buffer::IO_MEMORY.usage().1 / 128).min(512 * 1024)
}

/// Names and inodes get half of this each. A small kernel, as on iOS, needs its
/// memory for other things.
fn record_cache_budget() -> usize {
    let limit = crate::io_buffer::IO_MEMORY.usage().1;
    let share = if limit >= crate::page_cache::FULL_IO_LIMIT { 16 } else { 64 };
    (limit / share).min(8 * 1024 * 1024)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Usage {
    pub capacity_blocks: u64,
    pub data_blocks: u64,
    pub metadata_bytes: u64,
}

impl Usage {
    pub(crate) fn add_blocks(&mut self, count: u64) {
        self.data_blocks += count;
        self.metadata_bytes +=
            count * record_bytes(&[0; 17], CHILD_BYTES);
    }

    pub(crate) fn add_metadata(&mut self, key: Key<'_>, value: &[u8]) -> Result<(), Errno> {
        self.metadata_bytes += record_bytes(EncodedKey::new(key)?.bytes(), value.len());
        Ok(())
    }

    fn with_buffered_blocks(mut self, count: usize) -> Self {
        self.add_blocks(count as u64);
        self
    }

    fn remove_record(&mut self, key: &[u8], length: usize, block: bool) -> Result<(), Errno> {
        self.metadata_bytes = self
            .metadata_bytes
            .checked_sub(record_bytes(key, length))
            .ok_or(Errno::EIO)?;
        self.data_blocks = self
            .data_blocks
            .checked_sub(u64::from(block))
            .ok_or(Errno::EIO)?;
        Ok(())
    }

    pub fn allocated_blocks(self) -> u64 {
        STORAGE_START / BLOCK_BYTES as u64
            + self.data_blocks
            + self.metadata_bytes.div_ceil(BLOCK_BYTES as u64)
    }

    /// How many more empty files fit, if their names have one byte.
    pub(crate) fn room_for_files(self) -> u64 {
        let used = STORAGE_START / BLOCK_BYTES as u64 + self.data_blocks;
        let free = (self.capacity_blocks.saturating_sub(used) * BLOCK_BYTES as u64).saturating_sub(self.metadata_bytes);
        // The keys of an inode and of a name.
        free / (record_bytes(&[0; 9], INODE_BYTES) + record_bytes(&[0; 10], size_of::<u64>()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Superblock {
    sequence: u64,
    end: u64,
    usage: Usage,
    next_inode: u64,
    root: PageRef,
    level: u8,
    identity: [u8; 32],
}

/// A committed tree another reader has already checked. An image keeps this
/// between reads, so each one starts at the tree and not at the superblocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KifsVolumeRoot(Superblock);

impl Superblock {
    fn encode(self) -> [u8; SUPERBLOCK_BYTES] {
        let mut bytes = [0; SUPERBLOCK_BYTES];
        bytes[..4].copy_from_slice(MAGIC);
        bytes[4..8].copy_from_slice(&checksum::REVISION.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.end.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.usage.capacity_blocks.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.usage.metadata_bytes.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.usage.data_blocks.to_le_bytes());
        bytes[48..56].copy_from_slice(&self.next_inode.to_le_bytes());
        bytes[56..64].copy_from_slice(&self.root.number.to_le_bytes());
        bytes[64..96].copy_from_slice(&self.root.digest);
        bytes[96..128].copy_from_slice(&self.identity);
        bytes[128] = self.level;
        let checksum = checksum::digest(&bytes[..CHECKSUM_START]);
        bytes[CHECKSUM_START..].copy_from_slice(&checksum);
        bytes
    }

    fn decode_verified(bytes: &[u8; SUPERBLOCK_BYTES]) -> Result<Self, Errno> {
        if &bytes[..4] != MAGIC || bytes[129..CHECKSUM_START] != [0; 7] {
            return Err(Errno::EIO);
        }
        let field = |offset| u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let block = Self {
            sequence: field(8),
            end: field(16),
            usage: Usage {
                capacity_blocks: field(24),
                metadata_bytes: field(32),
                data_blocks: field(40),
            },
            next_inode: field(48),
            root: PageRef {
                number: field(56),
                digest: bytes[64..96].try_into().unwrap(),
            },
            level: bytes[128],
            identity: bytes[96..128].try_into().unwrap(),
        };
        if block.sequence == 0
            || block.root.number >= block.end
            || block.level > MAX_LEVEL
            || block.next_inode == 0
            || block.usage.capacity_blocks > MAX_STORAGE_BYTES / BLOCK_BYTES as u64
            || block.usage.data_blocks > block.usage.capacity_blocks
            || block.usage.allocated_blocks() > block.usage.capacity_blocks
        {
            return Err(Errno::EIO);
        }
        offset(block.end).map_err(|_| Errno::EIO)?;
        Ok(block)
    }
}

fn offset(unit: u64) -> Result<u64, Errno> {
    unit.checked_mul(PAGE_BYTES as u64)
        .and_then(|bytes| STORAGE_START.checked_add(bytes))
        .filter(|end| *end <= MAX_STORAGE_BYTES)
        .ok_or(Errno::EFBIG)
}

fn read_superblock(
    storage: &mut impl PositionedStorage,
    slot: u64,
) -> Result<Option<Superblock>, Errno> {
    let mut bytes = [0; SUPERBLOCK_BYTES];
    storage.read_exact_at(slot * BLOCK_BYTES as u64, &mut bytes)?;
    let revision = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if &bytes[..4] == MAGIC && revision != checksum::REVISION {
        return Err(if revision == checksum::RETIRED_SHA256_REVISION { Errno::EOPNOTSUPP } else { Errno::EIO });
    }
    if checksum::digest(&bytes[..CHECKSUM_START])[..] != bytes[CHECKSUM_START..] {
        return Ok(None);
    }
    Superblock::decode_verified(&bytes).map(Some)
}

pub struct KifsVolume<S> {
    storage: S,
    cache: PageCache,
    records: RecordCache,
    recent_block: RecentBlock,
    replaced_block: Option<ReplacedBlock>,
    stream_cursor: StreamCursor,
    /// The block that a small read was in, for the next one: the revision, the
    /// file, the block, where it is and where the page that says so is.
    last_block: Option<(u64, u64, u64, PageRef, u64)>,
    // Reads use the latest complete transaction, including unsynced changes.
    live: Superblock,
    epoch: Epoch,
    published_end: u64,
    pending_operations: u16,
    group_commit: bool,
    revision: u64,
    stat_generations: stat_invalidation::Generations,
    journal_tail_start: Option<u64>,
    /// A journal makes edits durable. New roots stay in memory until its owner
    /// asks for one with `publish_roots`.
    roots_deferred: bool,
    first_write_slot: u64,
    publication_error: Option<Errno>,
    handoff_pending: bool,
    /// The first inode that programs of this running computer made. From here on
    /// no file has to be fetched, and one without blocks was never written.
    /// `u64::MAX` where that is not certain.
    first_made: u64,
}

impl<S: PositionedStorage> KifsVolume<S> {
    pub fn create(storage: S, capacity_blocks: u64, identity: [u8; 32]) -> Result<Self, Errno> {
        KifsVolumeBuilder::new(storage, capacity_blocks, identity)?.finish(1)
    }

    pub fn open(mut storage: S, identity: [u8; 32]) -> Result<Self, Errno> {
        let first = read_superblock(&mut storage, 0)?;
        let second = read_superblock(&mut storage, 1)?;
        let (committed, first_write_slot) = match (first, second) {
            (Some(first), Some(second)) => {
                if first.identity != second.identity
                    || first.usage.capacity_blocks != second.usage.capacity_blocks
                    || first.sequence.abs_diff(second.sequence) > 1
                    || (first.sequence == second.sequence && first != second)
                {
                    return Err(Errno::EIO);
                }
                match first.sequence.cmp(&second.sequence) {
                    core::cmp::Ordering::Greater => (first, 1),
                    core::cmp::Ordering::Less => (second, 0),
                    core::cmp::Ordering::Equal => (first, (first.sequence % 2) ^ 1),
                }
            }
            // Preserve the only valid copy until the new root is durable.
            (Some(block), None) => (block, 1),
            (None, Some(block)) => (block, 0),
            (None, None) => return Err(Errno::EIO),
        };
        if committed.identity != identity || offset(committed.end)? > storage.len()? {
            return Err(Errno::EIO);
        }
        let mut volume = Self::from_committed(storage, committed, first_write_slot);
        volume.verify_root()?;
        Ok(volume)
    }

    /// Use little memory for what is only kept for speed, for reading each page
    /// about once.
    pub(crate) fn use_small_caches(&mut self) {
        self.cache = PageCache::small();
        self.records = RecordCache::small();
    }

    /// The same for a computer whose changes are in memory. How many names it
    /// remembers depends on the size of its image.
    pub(crate) fn use_caches_for_image(&mut self) {
        self.cache = PageCache::small();
        self.records = RecordCache::for_image(self.live.next_inode);
    }

    pub(crate) fn root(&self) -> KifsVolumeRoot {
        KifsVolumeRoot(self.live)
    }

    /// Read a tree whose root this storage already proved. Read-only: the
    /// superblock slots are not consulted, so publication order is unknown.
    pub(crate) fn at_root(storage: S, root: KifsVolumeRoot) -> Self {
        Self::from_committed(storage, root.0, 0)
    }

    /// The bytes the committed volume occupies.
    pub(crate) fn committed_bytes(&self) -> Result<u64, Errno> {
        offset(self.live.end)
    }

    fn from_committed(storage: S, committed: Superblock, first_write_slot: u64) -> Self {
        Self {
            storage,
            cache: PageCache::new(),
            records: RecordCache::new(),
            recent_block: RecentBlock::default(),
            replaced_block: None,
            stream_cursor: StreamCursor::default(),
            last_block: None,
            live: committed,
            epoch: Epoch::default(),
            published_end: committed.end,
            pending_operations: 0,
            group_commit: false,
            revision: 0,
            stat_generations: stat_invalidation::Generations::new(),
            journal_tail_start: None,
            roots_deferred: false,
            first_write_slot,
            publication_error: None,
            handoff_pending: false,
            first_made: u64::MAX,
        }
    }

    fn verify_root(&mut self) -> Result<(), Errno> {
        let committed = self.live;
        let mut bytes = [0; PAGE_BYTES];
        let root = self
            .tree()
            .read(committed.root, committed.level, &mut bytes, true)?;
        root.verify_records(committed.root, committed.level)
    }

    pub fn usage(&self) -> Usage {
        self.live.usage
    }

    pub fn next_inode(&self) -> u64 {
        self.live.next_inode
    }

    pub fn publication_error(&self) -> Option<Errno> {
        self.publication_error
    }

    pub fn into_storage(self) -> S {
        self.storage
    }

    fn tree(&mut self) -> Tree<'_, S> {
        self.make_tree(false)
    }

    fn make_tree(&mut self, cache_file_block: bool) -> Tree<'_, S> {
        Tree {
            storage: &mut self.storage,
            cache: &mut self.cache,
            records: self.group_commit.then_some(&mut self.records),
            // 2026-11-30: Live payload references identify a location, not
            // its bytes. Read them from the tail so reuse cannot hit a stale copy.
            recent_block: (cache_file_block && self.journal_tail_start.is_none())
                .then_some(&mut self.recent_block),
            replaced_block: cache_file_block.then_some(&mut self.replaced_block),
            published_end: self.published_end,
            journal_tail_start: self.journal_tail_start,
            block_patch: None,
            end: self.live.end,
            base_usage: self.epoch.base_usage.unwrap_or(self.live.usage),
            base_edits: self.epoch.enabled.then_some(&self.epoch.points),
            edits: ChangeMap::new(),
            scan: None,
            appends: None,
            try_append_window: false,
            retired: self.epoch.in_memory.then(IoBuffer::new),
        }
    }

    pub fn lookup(&mut self, key: Key<'_>, output: &mut [u8]) -> Result<Option<usize>, Errno> {
        if matches!(key, Key::Block { .. }) {
            return Err(Errno::EINVAL);
        }
        let root = self.live;
        self.tree()
            .lookup_record(root, EncodedKey::new(key)?.bytes(), output)
    }

    pub fn read_block(
        &mut self,
        inode: u64,
        block: u64,
        output: &mut [u8; BLOCK_BYTES],
    ) -> Result<bool, Errno> {
        let root = self.live;
        self.tree().read_block(root, inode, block, output)
    }

    /// Give back the memory of remembered names and inodes.
    pub(crate) fn forget_records(&mut self) {
        self.records.clear();
    }

    /// What the cache knows about a name: the inode, or 0 for no such name.
    fn cached_name(&mut self, parent: u64, name: &[u8]) -> Option<u64> {
        self.records.name(parent, name)
    }

    fn cached_inode(&mut self, inode: u64) -> Option<&InodeRecord> {
        self.records.inode(inode)
    }

    /// An inode that is not in the cache yet.
    #[optimize(speed)]
    fn uncached_inode(&mut self, inode: u64) -> Result<Option<InodeRecord>, Errno> {
        if inode == 0 {
            return Err(Errno::EINVAL);
        }
        let key = key_prefix(1, inode);
        let decode = |bytes: &[u8]| InodeRecord::decode(bytes.try_into().map_err(|_| Errno::EIO)?);
        let root = self.live;
        let mut tree = self.tree();
        let record = match tree.pending_record(&key) {
            Some(change) => change.map(decode).transpose()?,
            None => tree.find_base(root, &key, decode)?.map(|(record, _)| record),
        };
        if let (Some(record), Some(cache)) = (record, &mut tree.records) {
            cache.remember_inode(inode, record);
        }
        Ok(record)
    }

    /// The inode of a name that is not in the cache, or 0 when there is no such
    /// name.
    #[optimize(speed)]
    fn uncached_name(&mut self, parent: u64, name: &[u8]) -> Result<u64, Errno> {
        let decode = |bytes: &[u8]| {
            let inode = u64::from_le_bytes(bytes.try_into().map_err(|_| Errno::EIO)?);
            if inode == 0 { Err(Errno::EIO) } else { Ok(inode) }
        };
        let root = self.live;
        let mut tree = self.tree();
        let inode = EncodedKey::with_name(parent, name, |key| match tree.pending_record(key) {
            Some(change) => change.map(decode).transpose(),
            None => Ok(tree.find_base(root, key, decode)?.map(|(inode, _)| inode)),
        })?;
        if inode.is_none() {
            // The tree has only names that can be one.
            crate::path::validate_dirent_name(parent, name)?;
        }
        let inode = inode.unwrap_or(0);
        if let Some(cache) = &mut tree.records {
            cache.remember_name(parent, name, inode);
        }
        Ok(inode)
    }

    /// What kind of file `inode` is: its mode. `listing` keeps the page that the
    /// last one was in, because the files of a directory mostly follow each
    /// other. One that does not, as with names that are hashes, is looked up alone
    /// and remembered, so that the next listing need not search for it. For names
    /// that are in the tree, so their inodes are, too, and pending edits do not
    /// change what kind they are.
    #[optimize(speed)]
    fn listed_mode(&mut self, inode: u64, listing: &mut Listing) -> Result<u32, Errno> {
        let key = key_prefix(1, inode);
        let mode = |page: &Page<'_>, slot: usize| {
            let value = page.record(slot)?.1;
            let word = |at: usize| value.get(at..at + 4).map(|word| u32::from_le_bytes(word.try_into().unwrap()));
            match (word(0), word(12)) {
                (Some(mode), Some(links)) if links != 0 => Ok(mode),
                _ => Err(Errno::EIO),
            }
        };
        if let Some(last) = listing.last {
            let page = Page::open(&listing.inodes, 0)?;
            let (slot, exact) = page.search_from(last + 1, &key)?;
            if exact {
                (listing.last, listing.inode) = (Some(slot), inode);
                return mode(&page, slot);
            }
        }
        if let Some(record) = self.cached_inode(inode).filter(|record| record.links != 0) {
            let mode = record.mode;
            listing.inode = inode;
            return Ok(mode);
        }
        #[cfg(test)]
        LISTING_SEARCHES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let distance = inode.wrapping_sub(core::mem::replace(&mut listing.inode, inode));
        if distance > FOLLOWS {
            let record = self.uncached_inode(inode)?.filter(|record| record.links != 0);
            return record.map(|record| record.mode).ok_or(Errno::EIO);
        }
        if listing.inodes.is_empty() {
            listing.inodes = IoBuffer::try_filled(PAGE_BYTES, 0)?;
        }
        listing.last = None;
        let root = self.live;
        let mut tree = self.tree();
        let leaf = tree.find_leaf(root, &key)?.ok_or(Errno::EIO)?;
        let page = tree.read(leaf, 0, &mut listing.inodes, true)?;
        let (slot, exact) = page.search(&key)?;
        if !exact {
            return Err(Errno::EIO);
        }
        let mode = mode(&page, slot)?;
        listing.last = Some(slot);
        Ok(mode)
    }

    /// Copy the index page that has the first name of `parent` at or after `from`
    /// to `bytes`, unless names in it changed since the tree was written. Returns
    /// the first key of the page after it.
    fn names_page(
        &mut self, parent: u64, from: &EncodedKey, bytes: &mut [u8],
    ) -> Result<Option<Option<EncodedKey>>, Errno> {
        if self.epoch.points.has_names_of(parent) {
            return Ok(None);
        }
        let root = self.live;
        self.tree().copy_leaf(root.root, root.level, from, true, bytes).map(|(_, next)| Some(next))
    }

    /// Read `output` from `within` a block; zeros when the file has a hole there.
    fn read_in_block(
        &mut self,
        inode: u64,
        block: u64,
        within: usize,
        output: &mut [u8],
    ) -> Result<(), Errno> {
        let root = self.live;
        let known = self.last_block.filter(|known| (known.0, known.1, known.2) == (self.revision, inode, block));
        let (location, leaf) = match known {
            Some((_, _, _, location, leaf)) => (location, leaf),
            None => {
                let Some((location, leaf)) = self.tree().block_location(root, inode, block)? else {
                    output.fill(0);
                    return Ok(());
                };
                self.last_block = Some((self.revision, inode, block, location, leaf));
                (location, leaf)
            }
        };
        if let Some(at) = block_in_memory(self.journal_tail_start, location)? {
            return self.storage.read_exact_at(at + within as u64, output);
        }
        let tree = self.tree();
        let mut bytes = [0; BLOCK_BYTES];
        read_block_at(tree.storage, None, tree.recent_block.as_deref(), location, leaf,
            tree.journal_tail_start, &mut bytes)?;
        output.copy_from_slice(&bytes[within..within + output.len()]);
        Ok(())
    }

    // Read aligned blocks in verified physical runs. Old volumes can have
    // interleaved index pages, and absent logical blocks still read as zeros.
    fn read_file_blocks(&mut self, inode: u64, first: u64, output: &mut [u8]) -> Result<(), Errno> {
        let count = output.len() / BLOCK_BYTES;
        debug_assert!(count > 0 && count <= BLOCK_BATCH && output.len() % BLOCK_BYTES == 0);
        let mut locations = [None; BLOCK_BATCH];
        let root = self.live;
        let revision = self.revision;
        let mut cursor = core::mem::take(&mut self.stream_cursor);
        let locations_found = cursor.collect(
            &mut self.tree(), root, revision, inode, first, &mut locations[..count],
        );
        self.stream_cursor = cursor;
        locations_found?;
        let mut i = 0;
        while i < count {
            let Some(start) = locations[i] else {
                output[i * BLOCK_BYTES..(i + 1) * BLOCK_BYTES].fill(0);
                i += 1;
                continue;
            };
            let mut end = i + 1;
            while end < count
                && locations[end]
                    .is_some_and(|r| r.number == start.number + (end - i) as u64 * BLOCK_UNITS)
            {
                end += 1;
            }
            let run = &mut output[i * BLOCK_BYTES..end * BLOCK_BYTES];
            self.storage.read_exact_at(offset(start.number)?, run)?;
            let verified = self.journal_tail_start.map_or(end - i, |tail| {
                locations[i..end].partition_point(|location| {
                    location.is_some_and(|location| location.number < tail)
                })
            });
            checksum::for_each_block(&run[..verified * BLOCK_BYTES], |slot, digest| {
                if digest != locations[i + slot].ok_or(Errno::EIO)?.digest {
                    return Err(Errno::EIO);
                }
                Ok(())
            })?;
            if locations[i + verified..end].iter().any(|location| {
                location.is_none_or(|location| location.digest != LIVE_DIGEST)
            }) {
                return Err(Errno::EIO);
            }
            i = end;
        }
        Ok(())
    }

    pub fn for_directory(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        mut visit: impl FnMut(&[u8], &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.visit_directory(parent, after, |name, value| {
            visit(name, value)?;
            Ok(true)
        })
        .map(|_| ())
    }

    /// The records between two keys, until `visit` returns false.
    fn visit_range(
        &mut self,
        after: &[u8],
        end: &[u8],
        mut visit: impl FnMut(Key<'_>, &[u8]) -> Result<bool, Errno>,
    ) -> Result<(), Errno> {
        let root = self.live;
        self.scan()?.visit(root.root, root.level, None, Bounds { after: Some(after), end: Some(end) },
            &mut |_, _, key, value| visit(decode_key(key)?, value))?;
        Ok(())
    }

    /// The inodes after the one numbered `after`, until `visit` returns false.
    pub(crate) fn visit_inodes(
        &mut self,
        after: u64,
        mut visit: impl FnMut(u64, &[u8]) -> Result<bool, Errno>,
    ) -> Result<(), Errno> {
        self.visit_range(&key_prefix(1, after), &[2], |key, value| match key {
            Key::Inode(number) => visit(number, value),
            _ => Err(Errno::EIO),
        })
    }

    /// The inode that each name in the volume stands for.
    pub(crate) fn visit_names(
        &mut self,
        mut visit: impl FnMut(u64) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.visit_range(&[2], &[3], |_, value| {
            visit(u64::from_le_bytes(value.try_into().map_err(|_| Errno::EIO)?))?;
            Ok(true)
        })
    }

    pub fn next_in_directory(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        output: &mut [u8],
    ) -> Result<Option<(usize, u64)>, Errno> {
        let mut found = None;
        self.visit_directory(parent, after, |name, value| {
            let number = u64::from_le_bytes(value.try_into().map_err(|_| Errno::EIO)?);
            if number == 0 {
                return Err(Errno::EIO);
            }
            output
                .get_mut(..name.len())
                .ok_or(Errno::ERANGE)?
                .copy_from_slice(name);
            found = Some((name.len(), number));
            Ok(false)
        })?;
        Ok(found)
    }

    fn visit_directory(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        visit: impl FnMut(&[u8], &[u8]) -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        let root = self.live;
        self.tree().visit_directory(root, parent, after, visit)
    }

    /// Verify referenced metadata and persistent content, and recompute the
    /// allocation counters. The mount layer also checks inode semantics.
    pub fn verify(&mut self) -> Result<(), Errno> {
        self.verified_record_count().map(|_| ())
    }

    pub(crate) fn verified_record_count(&mut self) -> Result<u64, Errno> {
        let mut records = 0u64;
        self.visit_verified(|_, _| {
            records += 1;
            Ok(())
        })?;
        Ok(records)
    }

    /// Check everything [`Self::verify`] does and hand over each record in key
    /// order. A block's value is its location, not its content. A record is
    /// visited before the checks that need the whole tree, so the caller must
    /// discard what it built when this fails.
    pub(crate) fn visit_verified(
        &mut self,
        visit: impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.visit_records(Contents::Checked, visit)
    }

    /// [`Self::visit_verified`] without reading file contents. A damaged file
    /// block is then found by the read that needs it, which checks it too.
    pub(crate) fn visit_tree(
        &mut self,
        visit: impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.visit_records(Contents::Unread, visit)
    }

    /// Make this volume a disk of its own, with at least the space it has now.
    /// `apply` runs in the same transaction. One published commit changes
    /// everything: before its first copy is written the volume opens under its
    /// old identity, and afterwards only under the new one.
    pub(crate) fn adopt(
        &mut self,
        identity: [u8; 32],
        capacity_blocks: u64,
        apply: impl FnOnce(&mut Transaction<'_, S>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.transaction(|transaction| {
            apply(transaction)?;
            transaction.next.identity = identity;
            transaction.next.usage.capacity_blocks = capacity_blocks;
            Ok(())
        })?;
        // As in `KifsVolumeBuilder::finish`: a new disk starts with both.
        for slot in [0, 1] {
            if read_superblock(&mut self.storage, slot)? != Some(self.live) {
                return Err(Errno::EIO);
            }
        }
        Ok(())
    }

    fn visit_records(
        &mut self,
        contents: Contents,
        mut visit: impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let root = self.live;
        let journal_tail_start = self.journal_tail_start;
        let mut found = Usage {
            capacity_blocks: root.usage.capacity_blocks,
            data_blocks: 0,
            metadata_bytes: 0,
        };
        let mut last: Option<EncodedKey> = None;
        let mut scan = self.scan()?;
        let mut payload_reads = CheckpointReadBatch::new()?;
        scan.visit(
            root.root,
            root.level,
            None,
            Bounds::ALL,
            &mut |storage, leaf, key, value| {
                if last
                    .as_ref()
                    .is_some_and(|previous| previous.bytes() >= key)
                {
                    return Err(Errno::EIO);
                }
                last = Some(EncodedKey::from_bytes(key));
                let key_bytes = key;
                let key = decode_key(key)?;
                match key {
                    Key::Inode(inode) if inode >= root.next_inode => return Err(Errno::EIO),
                    Key::Block { .. } => {
                        let location = PageRef::decode(value, leaf)?;
                        check_block_extent(location, leaf)?;
                        if contents == Contents::Checked {
                            if !payload_reads.can_append(location) {
                                payload_reads.drain(storage, journal_tail_start, |_, _, _| Ok(()))?;
                            }
                            payload_reads.append(location);
                        }
                        found.data_blocks += 1;
                    }
                    _ => {}
                }
                found.metadata_bytes += record_bytes(key_bytes, value.len());
                visit(key, value)?;
                Ok(true)
            },
        )?;
        payload_reads.drain(scan.storage, journal_tail_start, |_, _, _| Ok(()))?;
        if found != root.usage {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    /// Stream reachable records into an empty target and verify the result
    /// from storage. Publication belongs to the generation owner.
    pub fn compact_into<T: PositionedStorage>(
        &mut self,
        target: T,
    ) -> Result<KifsVolume<T>, Errno> {
        self.compact_into_as(target, self.live.identity)
    }

    fn compact_into_as<T: PositionedStorage>(
        &mut self,
        target: T,
        identity: [u8; 32],
    ) -> Result<KifsVolume<T>, Errno> {
        self.publish_pending()?;
        let mut candidate = self.build_checkpoint(target, identity, None, None)?;
        candidate.verify()?;
        Ok(candidate)
    }

    fn build_checkpoint<T: PositionedStorage>(
        &mut self,
        target: T,
        identity: [u8; 32],
        buffered: Option<&namespace::WriteBuffer>,
        mut edits: Option<&mut ImageEdits<'_>>,
    ) -> Result<KifsVolume<T>, Errno> {
        if let Some(error) = self.publication_error {
            return Err(error);
        }
        let root = self.live;
        let journal_tail_start = self.journal_tail_start;
        let expected_usage = buffered.map_or(root.usage, |buffer| buffer.usage(root.usage));
        let orphans = edits.as_deref().map_or(&[][..], |edits| edits.orphans);
        let mut ranges = buffered
            .into_iter()
            .flat_map(|buffer| buffer.ranges())
            .filter(|range| orphans.binary_search(&range.location().0).is_err())
            .peekable();
        let capacity = edits.as_deref().map_or(root.usage.capacity_blocks, |edits| edits.capacity_blocks);
        let mut builder = KifsVolumeBuilder::new(target, capacity, identity)?;
        if buffered.is_some() {
            // 2026-12-02: Checkpoint writes form one contiguous stream.
            // Group more blocks per positioned call while the target is
            // inactive. Finish drains the window before publishing roots.
            builder.append_window = AppendWindow::try_new(CHECKPOINT_APPEND_WINDOW_BYTES)?;
        }
        let mut data = IoBuffer::try_filled(BLOCK_BYTES, 0)?;
        let data: &mut [u8; BLOCK_BYTES] = (&mut *data).try_into().unwrap();
        let mut scan = self.scan()?;
        let mut payload_reads = CheckpointReadBatch::new()?;
        let mut batch_start = None;
        let mut emit_batch = |storage: &mut S,
                              reads: &mut CheckpointReadBatch,
                              first: Option<(u64, u64)>,
                              builder: &mut KifsVolumeBuilder<T>,
                              finish_ranges: bool| -> Result<(), Errno> {
            if let Some((inode, first_block)) = first {
                reads.drain(storage, journal_tail_start, |slot, payload, mut digest| {
                    let block = first_block + slot as u64;
                    // Insert buffered allocations in tree order without
                    // growing the predecessor's in-memory tail.
                    while let Some(range) = ranges.next_if(|range| range.location() < (inode, block)) {
                        range.checkpoint_new(builder, data)?;
                    }
                    if let Some(range) = ranges.next_if(|range| range.location() == (inode, block)) {
                        range.overlay_existing(payload)?;
                        digest = None;
                    }
                    if buffered.is_some_and(|buffer| buffer.overlay_block(inode, block, payload)) {
                        digest = None;
                    }
                    builder.push_known_block(inode, block, payload, digest)
                })?;
            }
            if finish_ranges {
                for range in ranges.by_ref() {
                    range.checkpoint_new(builder, data)?;
                }
            }
            Ok(())
        };
        scan.visit(
            root.root,
            root.level,
            None,
            Bounds::ALL,
            &mut |storage, leaf, key, value| {
                let key = decode_key(key)?;
                if edits.is_some() && image_copy::belongs_to_orphan(orphans, key) {
                    return Ok(true);
                }
                if let Key::Block { inode, block } = key {
                    let location = PageRef::decode(value, leaf)?;
                    check_block_extent(location, leaf)?;
                    let follows = batch_start.is_none_or(|(owner, first): (u64, u64)| {
                        owner == inode && first.checked_add(payload_reads.len as u64) == Some(block)
                    });
                    if !follows || !payload_reads.can_append(location) {
                        emit_batch(storage, &mut payload_reads, batch_start.take(), &mut builder, false)?;
                    }
                    batch_start.get_or_insert((inode, block));
                    payload_reads.append(location);
                    return Ok(true);
                }

                // Metadata and reserved extents are emitted in key order
                // relative to every block in the run already collected.
                let finish_ranges = !matches!(key, Key::Inode(_) | Key::Dirent { .. });
                emit_batch(storage, &mut payload_reads, batch_start.take(), &mut builder, finish_ranges)?;
                if let Key::Inode(inode) = key {
                    let buffered = buffered.and_then(|buffer| buffer.inode(inode));
                    if buffered.is_some() || edits.as_deref().is_some_and(|edits| edits.time.is_some()) {
                        let mut record = match buffered {
                            Some(record) => record,
                            None => InodeRecord::decode(value.try_into().map_err(|_| Errno::EIO)?)?,
                        };
                        if let Some(edits) = &edits {
                            edits.inode(&mut record);
                        }
                        builder.push_metadata(key, &record.encode()?)?;
                        return Ok(true);
                    }
                }
                match &mut edits {
                    Some(edits) => edits.record(key, value, &mut |key, value| {
                        builder.push_metadata(key, value)
                    })?,
                    None => builder.push_metadata(key, value)?,
                }
                Ok(true)
            },
        )?;
        emit_batch(scan.storage, &mut payload_reads, batch_start, &mut builder, true)?;
        if let Some(edits) = &mut edits {
            edits.finish(&mut |key, value| builder.push_metadata(key, value))?;
        }
        drop(payload_reads);
        if edits.is_none() && builder.usage != expected_usage {
            return Err(Errno::EIO);
        }
        builder.finish(root.next_inode)
    }

    fn scan(&mut self) -> Result<Tree<'_, S>, Errno> {
        let mut tree = self.tree();
        let window = || Ok(ScanWindow { bytes: IoBuffer::try_filled(BLOCK_BYTES, 0)?, start: None });
        tree.scan = Some([window()?, window()?]);
        Ok(tree)
    }

    /// Publish an atomic mutation batch. Payload writes can fail without
    /// changing the published root. An uncertain root write poisons this
    /// handle and must be resolved by reopening the volume.
    pub fn transaction<R>(
        &mut self,
        apply: impl FnOnce(&mut Transaction<'_, S>) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        self.transaction_with_buffered_blocks(0, apply)
    }

    fn transaction_with_buffered_blocks<R>(
        &mut self,
        buffered_blocks: usize,
        apply: impl FnOnce(&mut Transaction<'_, S>) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        let result = self.apply_transaction(buffered_blocks, apply);
        self.records.settle(result.is_ok());
        if result.is_err() {
            self.recent_block.reference = None;
            self.replaced_block = None;
            self.cache.forget_leaves();
            self.drop_after_end();
        }
        result
    }

    /// Give back the memory of what a refused edit wrote. The next edit needs
    /// its place.
    fn drop_after_end(&mut self) {
        if self.epoch.in_memory
            && let Ok(end) = offset(self.live.end)
        {
            self.storage.truncate(end).expect("the end is in memory");
        }
    }

    fn apply_transaction<R>(
        &mut self,
        buffered_blocks: usize,
        apply: impl FnOnce(&mut Transaction<'_, S>) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        if let Some(error) = self.publication_error {
            return Err(error);
        }
        if self.handoff_pending {
            return Err(Errno::EBUSY);
        }
        // Bound unpublished operations and appended file data independently.
        // The change map also limits the resident set of unpublished index edits.
        if self.pending_operations >= self.epoch.operations_limit()
            || (self.live.end - self.published_end) >= self.epoch.publication_limit()
        {
            self.publish_pending()?;
        }
        let previous = self.live;
        let grouped = self.group_commit;
        let first = self.epoch.enabled && self.pending_operations == 0;
        let mut tree = self.make_tree(grouped);
        if first { tree.base_edits = None; }
        tree.try_append_window = grouped && tree.retired.is_none();
        let mut pending = Transaction {
            next: previous,
            tree,
            error: None,
            stat_changes: stat_invalidation::Changes::default(),
        };
        let value = apply(&mut pending)?;
        if let Some(error) = pending.error {
            return Err(error);
        }
        let stat_changes = pending.stat_changes;
        let materialized = pending.tree.base_edits.is_none();
        let edits = core::mem::take(&mut pending.tree.edits);
        let retired = pending.tree.retired.take();
        let mut next = pending.next;
        next.end = pending.tree.end;
        if next == previous && edits.is_empty() {
            return Ok(value);
        }
        // 2026-11-30: Namespace edits can leave unrelated ranges live
        // outside the tree. Reserve their exact charge during admission.
        if next.usage.with_buffered_blocks(buffered_blocks).allocated_blocks() > next.usage.capacity_blocks {
            return Err(Errno::ENOSPC);
        }
        if let Some((offset, bytes)) = &pending.tree.block_patch {
            pending.tree.storage.write_all_at(*offset, bytes)?;
        }
        if let Some(window) = &mut pending.tree.appends {
            window.drain(pending.tree.storage)?;
        }
        let revision = self.revision.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        if self.epoch.enabled && materialized && !first {
            // This large operation folded the whole pending epoch in its
            // private transaction. The previous map remains intact on failure.
            self.publish(next)?;
            self.epoch.points.clear();
            self.epoch.base_usage = None;
            // It has not heard of what followed the fold.
            self.records.clear();
        } else if self.group_commit {
            // Reserve a representable publication sequence before acknowledging.
            next.sequence.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            if self.epoch.enabled && !first {
                self.epoch.points.merge(edits)?;
                self.epoch.base_usage.get_or_insert(previous.usage);
            }
            self.pending_operations += 1;
            self.live = next;
        } else {
            self.publish(next)?;
        }
        for &(number, length) in retired.iter().flat_map(|retired| retired.iter()) {
            self.storage.discard(offset(number)?, length);
        }
        self.stat_generations.commit(stat_changes, revision);
        self.revision = revision;
        Ok(value)
    }

    fn publish_pending(&mut self) -> Result<(), Errno> {
        if let Some(error) = self.publication_error {
            return Err(error);
        }
        if self.pending_operations != 0 {
            if self.epoch.base_usage.is_some() {
                self.publish_coalesced()?;
            } else {
                self.publish(self.live)?;
            }
        }
        Ok(())
    }

    fn publish(&mut self, next: Superblock) -> Result<(), Errno> {
        if self.roots_deferred {
            self.live = next;
            self.published_end = next.end;
            self.pending_operations = 0;
            return Ok(());
        }
        self.publish_roots(next, |_| Ok(()))
    }

    /// Write both root replicas. `announce` runs when everything the root
    /// refers to is durable and the root itself is not written yet.
    fn publish_roots(
        &mut self,
        mut next: Superblock,
        announce: impl FnOnce(&Superblock) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        next.sequence = next.sequence.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        self.storage.flush()?;
        announce(&next)?;
        let first = self.first_write_slot;
        for slot in [first, 1 - first] {
            if let Err(error) = write_superblock(&mut self.storage, slot, next) {
                self.publication_error = Some(error);
                return Err(error);
            }
        }
        self.live = next;
        self.published_end = next.end;
        self.pending_operations = 0;
        self.first_write_slot = (next.sequence % 2) ^ 1;
        Ok(())
    }
}

/// An inode follows another if its number is at most so much higher: then it is
/// likely to be on the same index page, which has 5 to 9, and so are those after it.
const FOLLOWS: u64 = 4;

/// The index page that the inodes of a listed directory were in last, and the
/// place in it.
struct Listing {
    inodes: IoBuffer<u8>,
    last: Option<usize>,
    /// The one listed last, and first the directory, which its files follow in an
    /// image.
    inode: u64,
}

impl Listing {
    fn of(directory: u64) -> Self {
        Self { inodes: IoBuffer::new(), last: None, inode: directory }
    }
}

/// Searches in the tree with which listings learned what kind files are.
#[cfg(test)]
static LISTING_SEARCHES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// What a pass over the records does with the blocks of files.
#[derive(Clone, Copy, PartialEq)]
enum Contents {
    Unread,
    Checked,
}

fn record_bytes(key: &[u8], value_length: usize) -> u64 {
    // Two slot bytes and the two length fields accompany each leaf record.
    (key.len() + value_length + 6) as u64
}

/// Coalesce only adjacent, referenced payloads during a checkpoint scan.
/// Each reference is checked against its containing leaf before admission.
struct CheckpointReadBatch {
    bytes: IoBuffer<u8>,
    locations: [Option<PageRef>; BLOCK_BATCH],
    len: usize,
}

impl CheckpointReadBatch {
    fn new() -> Result<Self, Errno> {
        let bytes = match IoBuffer::try_filled(BLOCK_BYTES * BLOCK_BATCH, 0) {
            Err(Errno::ENOMEM) => IoBuffer::try_filled(BLOCK_BYTES, 0)?,
            result => result?,
        };
        Ok(Self {
            bytes,
            locations: [None; BLOCK_BATCH],
            len: 0,
        })
    }

    fn can_append(&self, location: PageRef) -> bool {
        self.len < self.bytes.len() / BLOCK_BYTES
            && (self.len == 0 || self.locations[self.len - 1].is_some_and(|previous| {
                previous.number.checked_add(BLOCK_UNITS) == Some(location.number)
            }))
    }

    fn append(&mut self, location: PageRef) {
        debug_assert!(self.can_append(location));
        self.locations[self.len] = Some(location);
        self.len += 1;
    }

    fn drain(
        &mut self,
        storage: &mut impl PositionedStorage,
        journal_tail_start: Option<u64>,
        mut emit: impl FnMut(usize, &mut [u8; BLOCK_BYTES], Option<[u8; 32]>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if self.len == 0 {
            return Ok(());
        }
        let bytes = &mut self.bytes[..self.len * BLOCK_BYTES];
        let first = self.locations[0].expect("nonempty checkpoint batch").number;
        storage.read_exact_at(offset(first)?, bytes)?;
        for (slot, payload) in bytes.chunks_exact_mut(BLOCK_BYTES).enumerate() {
            let location = self.locations[slot].expect("admitted checkpoint block");
            verify_block_payload(location, journal_tail_start, payload)?;
            // A block that is still in memory has no digest yet.
            let digest = (location.digest != LIVE_DIGEST).then_some(location.digest);
            emit(slot, payload.try_into().unwrap(), digest)?;
        }
        self.len = 0;
        Ok(())
    }
}

fn check_block_extent(location: PageRef, end: u64) -> Result<(), Errno> {
    if location
        .number
        .checked_add(BLOCK_UNITS)
        .is_none_or(|end_of_block| end_of_block > end)
    {
        return Err(Errno::EIO);
    }
    Ok(())
}

fn read_block_at(
    storage: &mut impl PositionedStorage,
    appends: Option<&AppendWindow>,
    recent: Option<&RecentBlock>,
    location: PageRef,
    end: u64,
    journal_tail_start: Option<u64>,
    output: &mut [u8],
) -> Result<(), Errno> {
    check_block_extent(location, end)?;
    if recent.is_some_and(|block| block.copy(location, output)) {
        return Ok(());
    }
    if !appends.is_some_and(|window| window.read(location.number, output)) {
        storage.read_exact_at(offset(location.number)?, output)?;
    }
    verify_block_payload(location, journal_tail_start, output)
}

/// Where a block in memory begins. Such a block has no digest, so a part of
/// it can be read, and written in place.
fn block_in_memory(tail_start: Option<u64>, location: PageRef) -> Result<Option<u64>, Errno> {
    if tail_start.is_none_or(|start| location.number < start) {
        return Ok(None);
    }
    if location.digest != LIVE_DIGEST {
        return Err(Errno::EIO);
    }
    offset(location.number).map(Some)
}

fn verify_page(reference: PageRef, tail_start: Option<u64>, bytes: &[u8]) -> Result<(), Errno> {
    let live = tail_start.is_some_and(|start| reference.number >= start);
    let digest = if live { LIVE_DIGEST } else { checksum::digest(bytes) };
    if digest == reference.digest { Ok(()) } else { Err(Errno::EIO) }
}

fn verify_block_payload(
    location: PageRef,
    journal_tail_start: Option<u64>,
    output: &[u8],
) -> Result<(), Errno> {
    let digest = if journal_tail_start.is_some_and(|start| location.number >= start) {
        LIVE_DIGEST
    } else {
        checksum::digest(output)
    };
    if digest != location.digest {
        return Err(Errno::EIO);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Bounds<'a> {
    after: Option<&'a [u8]>,
    end: Option<&'a [u8]>,
}

impl Bounds<'_> {
    const ALL: Self = Self {
        after: None,
        end: None,
    };
}

struct Tree<'a, S> {
    storage: &'a mut S,
    cache: &'a mut PageCache,
    records: Option<&'a mut RecordCache>,
    recent_block: Option<&'a mut RecentBlock>,
    replaced_block: Option<&'a mut Option<ReplacedBlock>>,
    published_end: u64,
    journal_tail_start: Option<u64>,
    block_patch: Option<(u64, IoBuffer<u8>)>,
    end: u64,
    base_usage: Usage,
    base_edits: Option<&'a ChangeMap>,
    edits: ChangeMap,
    /// For leaves, and for the index pages between them, which can be far away.
    scan: Option<[ScanWindow; 2]>,
    appends: Option<AppendWindow>,
    try_append_window: bool,
    /// What this edit replaced in a tail that is only in memory.
    retired: Option<IoBuffer<(u64, usize)>>,
}

// Each transaction appends whole tree pages or data blocks. A spill never
// splits either one, so readers can satisfy each reference from a single source.
const APPEND_WINDOW_BYTES: usize = 16 * 1024;
const CHECKPOINT_APPEND_WINDOW_BYTES: usize = 64 * 1024;

struct AppendWindow {
    first_unit: u64,
    bytes: IoBuffer<u8>,
}

impl AppendWindow {
    fn try_new(capacity: usize) -> Result<Option<Self>, Errno> {
        match IoBuffer::try_with_capacity(capacity) {
            Ok(bytes) => Ok(Some(Self {
                first_unit: 0,
                bytes,
            })),
            Err(Errno::ENOMEM) => Ok(None), // Direct writes need no window.
            Err(error) => Err(error),
        }
    }

    /// Whether `unit` is in here, or can be.
    fn holds(&self, unit: u64) -> bool {
        !self.bytes.is_empty() && unit >= self.first_unit
    }

    fn read(&self, unit: u64, dst: &mut [u8]) -> bool {
        let Some(index) = unit
            .checked_sub(self.first_unit)
            .filter(|delta| *delta < (self.bytes.len() / PAGE_BYTES) as u64)
        else {
            return false;
        };
        let start = index as usize * PAGE_BYTES;
        let Some(bytes) = self.bytes.get(start..start + dst.len()) else {
            return false;
        };
        dst.copy_from_slice(bytes);
        true
    }

    fn drain(&mut self, storage: &mut impl PositionedStorage) -> Result<(), Errno> {
        if !self.bytes.is_empty() {
            storage.write_all_at(offset(self.first_unit)?, &self.bytes)?;
            self.bytes.clear();
        }
        Ok(())
    }

    fn append(
        &mut self,
        storage: &mut impl PositionedStorage,
        unit: u64,
        src: &[u8],
    ) -> Result<(), Errno> {
        if self.bytes.len() + src.len() > self.bytes.capacity() {
            self.drain(storage)?;
        }
        if self.bytes.is_empty() {
            self.first_unit = unit;
        }
        self.bytes.extend_from_slice(src);
        Ok(())
    }
}

// 2026-11-27: One verified block avoids backing reads during partial
// overwrites and appends and reuses the digest when the bytes are identical.
// Each transaction submits its replacement to positioned storage before success.
#[derive(Default)]
struct RecentBlock {
    reference: Option<PageRef>,
    bytes: IoBuffer<u8>,
}

struct ReplacedBlock {
    current: PageRef,
    spare: u64,
    changed: core::ops::Range<usize>,
}

impl RecentBlock {
    fn digest(&self, bytes: &[u8; BLOCK_BYTES]) -> Option<[u8; 32]> {
        self.reference
            .filter(|_| &*self.bytes == bytes)
            .map(|reference| reference.digest)
    }

    fn copy(&self, reference: PageRef, output: &mut [u8]) -> bool {
        if self.reference != Some(reference) {
            return false;
        }
        output.copy_from_slice(&self.bytes);
        true
    }

    fn remember(&mut self, reference: PageRef, bytes: &[u8; BLOCK_BYTES], same_bytes: bool) {
        if self.bytes.is_empty() {
            let Ok(owned) = IoBuffer::copy_from(bytes) else {
                return;
            };
            self.bytes = owned;
        } else if !same_bytes {
            self.bytes.copy_from_slice(bytes);
        }
        self.reference = Some(reference);
    }
}

struct ScanWindow {
    bytes: IoBuffer<u8>,
    start: Option<u64>,
}

impl<S: PositionedStorage> Tree<'_, S> {
    fn admit_append_window(&mut self) -> Result<(), Errno> {
        // Metadata-only edits and direct bulk payload writes can finish
        // without a window. Try admission once when a buffered append
        // would actually use it.
        if core::mem::take(&mut self.try_append_window) {
            self.appends = AppendWindow::try_new(APPEND_WINDOW_BYTES)?;
        }
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<PageRef, Errno> {
        self.admit_append_window()?;
        let digest = self.journal_tail_start.map(|_| LIVE_DIGEST);
        let reference = append(self.storage, &mut self.end, bytes, self.appends.as_mut(), digest)?;
        // An edit that failed can have left another page with this number, and
        // in memory no digest tells them apart.
        // A computer that is not saved reads such a page where it is.
        if (self.appends.is_some() || digest.is_some()) && self.retired.is_none() && bytes.len() == PAGE_BYTES {
            self.cache.remember(reference, bytes)?;
        }
        Ok(reference)
    }

    fn append_block(&mut self, bytes: &[u8; BLOCK_BYTES]) -> Result<PageRef, Errno> {
        self.admit_append_window()?;
        let digest = self.reusable_block_digest(bytes);
        let reference = append(self.storage, &mut self.end, bytes, self.appends.as_mut(), digest)?;
        if let Some(recent) = &mut self.recent_block {
            recent.remember(reference, bytes, digest.is_some());
        }
        Ok(reference)
    }

    fn reusable_block_digest(&self, bytes: &[u8; BLOCK_BYTES]) -> Option<[u8; 32]> {
        if self.journal_tail_start.is_some() {
            // 2026-11-30: The tail is Rust-owned RAM. The redo frames
            // check persisted edits and the checkpoint builder checksums
            // whole blocks before installing a new durable root.
            return Some(LIVE_DIGEST);
        }
        self.recent_block.as_ref().and_then(|recent| recent.digest(bytes))
    }

    fn replace_block(
        &mut self,
        previous: PageRef,
        bytes: &[u8; BLOCK_BYTES],
        changed: core::ops::Range<usize>,
    ) -> Result<PageRef, Errno> {
        if self.base_edits.is_none() || previous.number < self.published_end {
            return self.append_block(bytes);
        }
        // 2026-11-27: Two unpublished copies let a partial write submit the
        // changed bytes without growing the backing file by a whole block.
        // Keep the current copy intact through quota checks and torn writes.
        let spare = self.replaced_block.as_deref_mut().and_then(Option::take);
        let mut reuse = None;
        if let Some(spare) = spare.filter(|spare| {
            spare.current == previous && spare.spare >= self.published_end
        }) {
            let start = changed.start.min(spare.changed.start);
            let end = changed.end.max(spare.changed.end);
            match IoBuffer::copy_from(&bytes[start..end]) {
                Ok(patch) => {
                    let at = offset(spare.spare)? + start as u64;
                    self.block_patch = Some((at, patch));
                    let digest = self.reusable_block_digest(bytes);
                    let reference = PageRef {
                        number: spare.spare,
                        digest: digest.unwrap_or_else(|| checksum::digest(bytes)),
                    };
                    if let Some(recent) = &mut self.recent_block {
                        recent.remember(reference, bytes, digest.is_some());
                    }
                    reuse = Some(reference);
                }
                Err(Errno::ENOMEM) => {}
                Err(error) => return Err(error),
            }
        }
        let reference = match reuse {
            Some(reference) => reference,
            None => self.append_block(bytes)?,
        };
        // In memory, the block that this one replaces is given back.
        if self.retired.is_none() && let Some(entry) = &mut self.replaced_block {
            **entry = Some(ReplacedBlock { current: reference, spare: previous.number, changed });
        }
        Ok(reference)
    }

    /// Whether `reference` is to something in memory, which has no digest.
    #[inline(always)]
    fn is_live(&self, reference: PageRef) -> bool {
        self.journal_tail_start.is_some_and(|start| reference.number >= start)
    }

    /// Show a page to `look` where it is in memory. False when it is not.
    #[inline(always)]
    fn look_at_page(
        &mut self,
        reference: PageRef,
        level: u8,
        look: &mut dyn FnMut(&Page<'_>),
    ) -> Result<bool, Errno> {
        // What this edit wrote can still be on its way to the storage.
        if self.scan.is_some() || self.appends.as_ref().is_some_and(|window| window.holds(reference.number)) {
            return Ok(false);
        }
        let live = self.is_live(reference);
        if live && reference.digest != LIVE_DIGEST {
            return Err(Errno::EIO);
        }
        let check = u32::from_le_bytes(reference.digest[..4].try_into().unwrap());
        let mut result = Ok(());
        let found = self.storage.look_at_page(offset(reference.number)?, check, &mut |records, slots, known| {
            result = (|| {
                let page = Page::open_parts(records, slots, level)?;
                if !known && !live {
                    if checksum::digest(records) != reference.digest {
                        return Err(Errno::EIO);
                    }
                    page.verify_records(reference, level)?;
                }
                look(&page);
                Ok(())
            })();
            result.is_ok()
        });
        result.map(|()| found)
    }

    /// Use a page where it is in memory, or else through the cache.
    #[inline(always)]
    fn on_page<R>(
        &mut self,
        reference: PageRef,
        level: u8,
        admit: bool,
        read: impl FnOnce(&Page<'_>) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        if reference.number >= self.end {
            return Err(Errno::EIO);
        }
        let mut read = Some(read);
        let mut result = None;
        self.look_at_page(reference, level, &mut |page| {
            if let Some(read) = read.take() {
                result = Some(read(page));
            }
        })?;
        let Some(read) = read else { return result.unwrap_or(Err(Errno::EIO)) };
        if self.scan.is_none() && let Some(slot) = self.cache.locate(reference) {
            return read(&Page::open(self.cache.page(slot), level)?);
        }
        read(&self.read_uncached(reference, level, &mut [0; PAGE_BYTES], admit)?)
    }

    fn read<'a>(
        &mut self,
        reference: PageRef,
        level: u8,
        bytes: &'a mut [u8],
        admit: bool,
    ) -> Result<Page<'a>, Errno> {
        if reference.number >= self.end {
            return Err(Errno::EIO);
        }
        if self.look_at_page(reference, level, &mut |page| page.copy_to(bytes))?
            || self.scan.is_none() && self.cache.copy(reference, bytes)
        {
            return Page::open(bytes, level);
        }
        self.read_uncached(reference, level, bytes, admit)
    }

    fn read_uncached<'a>(
        &mut self,
        reference: PageRef,
        level: u8,
        bytes: &'a mut [u8],
        admit: bool,
    ) -> Result<Page<'a>, Errno> {
        // What follows is in memory, where the pages around one that is used
        // can be gone.
        let file_end = self.journal_tail_start.unwrap_or(u64::MAX);
        if self
            .appends
            .as_ref()
            .is_some_and(|window| window.read(reference.number, bytes))
        {
            verify_page(reference, self.journal_tail_start, bytes)?;
        } else if let Some(scan) = &mut self.scan
            && reference.number < file_end
        {
            let scan = &mut scan[usize::from(level != 0)];
            let start = reference.number / BLOCK_UNITS * BLOCK_UNITS;
            if scan.start != Some(start) {
                let length = (self.end.min(file_end) - start).min(BLOCK_UNITS) as usize * PAGE_BYTES;
                self.storage
                    .read_exact_at(offset(start)?, &mut scan.bytes[..length])?;
                scan.start = Some(start);
            }
            let in_window = (reference.number - start) as usize * PAGE_BYTES;
            bytes.copy_from_slice(&scan.bytes[in_window..in_window + PAGE_BYTES]);
            verify_page(reference, self.journal_tail_start, bytes)?;
        } else {
            self.storage
                .read_exact_at(offset(reference.number)?, bytes)?;
            verify_page(reference, self.journal_tail_start, bytes)?;
            if admit {
                // Whoever finds the page in the cache need not check it again.
                Page::open(bytes, level)?.verify_records(reference, level)?;
                self.cache.remember(reference, bytes)?;
            }
        }
        Page::open(bytes, level)
    }

    fn lookup_record(
        &mut self,
        root: Superblock,
        key: &[u8],
        output: &mut [u8],
    ) -> Result<Option<usize>, Errno> {
        if let Some(cache) = &mut self.records {
            if let Some(hit) = cache.lookup(key, output)? {
                return Ok(hit);
            }
        }
        let count = match self.pending_record(key) {
            Some(change) => Self::copy_value(change, output)?,
            None => self.lookup_base(root, key, output)?.map(|(length, _)| length),
        };
        if let Some(cache) = &mut self.records {
            cache.remember(key, count.map(|n| &output[..n]));
        }
        Ok(count)
    }

    fn lookup(
        &mut self,
        root: Superblock,
        key: &[u8],
        output: &mut [u8],
    ) -> Result<Option<(usize, u64)>, Errno> {
        if let Some(change) = self.pending_record(key) {
            return Ok(Self::copy_value(change, output)?.map(|length| (length, self.end)));
        }
        self.lookup_base(root, key, output)
    }

    fn pending_record(&self, key: &[u8]) -> Option<Option<&[u8]>> {
        self.edits
            .get(key)
            .or_else(|| self.base_edits.and_then(|map| map.get(key)))
    }

    fn copy_value(value: Option<&[u8]>, output: &mut [u8]) -> Result<Option<usize>, Errno> {
        let Some(value) = value else {
            return Ok(None);
        };
        output
            .get_mut(..value.len())
            .ok_or(Errno::ERANGE)?
            .copy_from_slice(value);
        Ok(Some(value.len()))
    }

    fn lookup_base(
        &mut self,
        root: Superblock,
        key: &[u8],
        output: &mut [u8],
    ) -> Result<Option<(usize, u64)>, Errno> {
        self.find_base(root, key, |value| {
            output.get_mut(..value.len()).ok_or(Errno::ERANGE)?.copy_from_slice(value);
            Ok(value.len())
        })
    }

    /// What `read` makes of the value of `key` in the tree, where pending edits
    /// are not, and the page that has it.
    #[inline]
    fn find_base<R>(
        &mut self,
        root: Superblock,
        key: &[u8],
        mut read: impl FnMut(&[u8]) -> Result<R, Errno>,
    ) -> Result<Option<(R, u64)>, Errno> {
        if self.scan.is_none()
            && let Some((leaf, last)) = self.cache.last_leaf(root.root.number, key)
        {
            let found = self.on_page(leaf, 0, true, |page| {
                let (slot, exact) = page.search_from(last + 1, key)?;
                if exact {
                    return Ok(Some((Some(read(page.record(slot)?.1)?), slot)));
                }
                // A key between two of a leaf is in that leaf or nowhere.
                Ok((slot != 0 && slot != page.count).then_some((None, last)))
            })?;
            if let Some((value, slot)) = found {
                self.cache.remember_leaf(root.root.number, key, leaf, slot);
                return Ok(value.map(|value| (value, leaf.number)));
            }
        }
        let Some(reference) = self.find_leaf(root, key)? else { return Ok(None) };
        let (value, slot) = self.on_page(reference, 0, true, |page| {
            let (slot, exact) = page.search(key)?;
            Ok((if exact { Some(read(page.record(slot)?.1)?) } else { None }, slot))
        })?;
        if self.scan.is_none() {
            self.cache.remember_leaf(root.root.number, key, reference, slot);
        }
        Ok(value.map(|value| (value, reference.number)))
    }

    /// The leaf that has `key`, if any has it.
    #[optimize(speed)]
    fn find_leaf(&mut self, root: Superblock, key: &[u8]) -> Result<Option<PageRef>, Errno> {
        // What follows a leaf is mostly below the same page.
        if self.scan.is_none()
            && root.level > 1
            && let Some(above) = self.cache.page_above(root.root.number, key)
        {
            let child = self.on_page(above, 1, true, |page| {
                let (slot, exact) = page.search(key)?;
                // Where the last child ends, only the page above this one says.
                if !exact && (slot == 0 || slot == page.count) {
                    return Ok(None);
                }
                PageRef::decode(page.record(if exact { slot } else { slot - 1 })?.1, above.number).map(Some)
            })?;
            if child.is_some() {
                return Ok(child);
            }
        }
        let mut reference = root.root;
        for level in (1..=root.level).rev() {
            let child = self.on_page(reference, level, true, |page| {
                let (slot, exact) = page.search(key)?;
                let Some(slot) = (if exact { Some(slot) } else { slot.checked_sub(1) }) else { return Ok(None) };
                PageRef::decode(page.record(slot)?.1, reference.number).map(Some)
            })?;
            let Some(child) = child else { return Ok(None) };
            if level == 1 && self.scan.is_none() {
                self.cache.remember_above(root.root.number, key, reference);
            }
            reference = child;
        }
        Ok(Some(reference))
    }

    fn read_block(
        &mut self,
        root: Superblock,
        inode: u64,
        block: u64,
        output: &mut [u8; BLOCK_BYTES],
    ) -> Result<bool, Errno> {
        self.read_block_location(root, inode, block, output)
            .map(|location| location.is_some())
    }

    fn read_block_location(
        &mut self,
        root: Superblock,
        inode: u64,
        block: u64,
        output: &mut [u8; BLOCK_BYTES],
    ) -> Result<Option<PageRef>, Errno> {
        let Some((location, leaf)) = self.block_location(root, inode, block)? else {
            output.fill(0);
            return Ok(None);
        };
        read_block_at(
            self.storage,
            self.appends.as_ref(),
            self.recent_block.as_deref(),
            location,
            leaf,
            self.journal_tail_start,
            output,
        )?;
        Ok(Some(location))
    }

    /// Where a block of a file is, and where the page that says so is.
    fn block_location(
        &mut self,
        root: Superblock,
        inode: u64,
        block: u64,
    ) -> Result<Option<(PageRef, u64)>, Errno> {
        if inode == 0 {
            return Err(Errno::EINVAL);
        }
        let mut key = [0; 17];
        key[..9].copy_from_slice(&key_prefix(3, inode));
        key[9..].copy_from_slice(&block.to_be_bytes());
        // Which page the value is in is known only afterwards, but a reference
        // is to something before it, so before the end.
        let end = self.end;
        let decode = |value: &[u8]| PageRef::decode(value, end);
        let found = match self.pending_record(&key) {
            Some(change) => change.map(decode).transpose()?.map(|location| (location, end)),
            None => self.find_base(root, &key, decode)?,
        };
        let Some((location, leaf)) = found else { return Ok(None) };
        if location.number >= leaf {
            return Err(Errno::EIO);
        }
        check_block_extent(location, leaf)?;
        Ok(Some((location, leaf)))
    }

    /// Nothing refers to these bytes any more once this edit is done.
    fn retire(&mut self, reference: PageRef, length: usize) {
        if let Some(retired) = &mut self.retired
            && self.journal_tail_start.is_some_and(|start| reference.number >= start)
        {
            // Bytes that are not on the list stay until the tail is copied.
            let _ = retired.try_push((reference.number, length));
        }
    }

    fn visit_directory(
        &mut self,
        root: Superblock,
        parent: u64,
        after: Option<&[u8]>,
        mut visit: impl FnMut(&[u8], &[u8]) -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        if parent == 0 {
            return Err(Errno::EINVAL);
        }
        let first = match after {
            Some(name) => EncodedKey::new(Key::Dirent { parent, name })?,
            None => EncodedKey::from_bytes(&key_prefix(2, parent)),
        };
        let last = parent
            .checked_add(1)
            .map_or_else(|| key_prefix(3, 0), |next| key_prefix(2, next));
        self.visit(
            root.root,
            root.level,
            None,
            Bounds {
                after: Some(first.bytes()),
                end: Some(&last),
            },
            // The names were checked with their page.
            &mut |_, _, key, value| match key.strip_prefix(&key_prefix(2, parent)) {
                Some(name) => visit(name, value),
                None => Err(Errno::EIO),
            },
        )
    }

    fn visit(
        &mut self,
        reference: PageRef,
        level: u8,
        first: Option<&[u8]>,
        bounds: Bounds<'_>,
        visit: &mut impl FnMut(&mut S, u64, &[u8], &[u8]) -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        if self.base_edits.is_some_and(|m| !m.is_empty()) || !self.edits.is_empty() {
            return self.visit_merged(reference, level, first, bounds, visit);
        }
        self.visit_base(reference, level, first, bounds, visit)
    }

    /// Copy the leaf where a walk from `from` on begins to `bytes`. Returns where
    /// it is, and the first key of the leaf after it.
    fn copy_leaf(
        &mut self, root: PageRef, level: u8, from: &EncodedKey, admit: bool, bytes: &mut [u8],
    ) -> Result<(PageRef, Option<EncodedKey>), Errno> {
        let mut reference = root;
        let mut next = None;
        for level in (1..=level).rev() {
            reference = self.on_page(reference, level, admit, |page| {
                let (slot, exact) = page.search(from.bytes())?;
                let slot = if exact { slot } else { slot.saturating_sub(1) };
                if slot + 1 < page.count {
                    next = Some(EncodedKey::from_bytes(page.record(slot + 1)?.0));
                }
                PageRef::decode(page.record(slot)?.1, reference.number)
            })?;
        }
        self.read(reference, 0, bytes, admit)?;
        Ok((reference, next))
    }

    /// The records in `bounds`, one leaf after the other. Each one is found from
    /// the root, so that only leaves are copied.
    fn visit_in_order(
        &mut self, root: PageRef, level: u8, bounds: Bounds<'_>,
        visit: &mut impl FnMut(&mut S, u64, &[u8], &[u8]) -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        let admit = bounds.after.is_some_and(|key| key[0] == 2);
        let mut bytes = IoBuffer::try_filled(PAGE_BYTES, 0)?;
        let mut from = EncodedKey::from_bytes(bounds.after.unwrap_or(&[]));
        loop {
            let (reference, next) = self.copy_leaf(root, level, &from, admit, &mut bytes)?;
            let page = Page::open(&bytes, 0)?;
            for slot in page.lower_bound(from.bytes())?..page.count {
                let (key, value) = page.record(slot)?;
                if bounds.end.is_some_and(|end| key >= end) {
                    return Ok(true);
                }
                if bounds.after != Some(key) && !visit(self.storage, reference.number, key, value)? {
                    return Ok(false);
                }
            }
            match next {
                Some(next) if bounds.end.is_none_or(|end| next.bytes() < end) => from = next,
                _ => return Ok(true),
            }
        }
    }

    fn visit_base(
        &mut self, reference: PageRef, level: u8, first: Option<&[u8]>, bounds: Bounds<'_>,
        visit: &mut impl FnMut(&mut S, u64, &[u8], &[u8]) -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        if self.scan.is_none() {
            return self.visit_in_order(reference, level, bounds, visit);
        }
        let mut bytes = IoBuffer::try_filled(PAGE_BYTES, 0)?;
        // Directories are read again and again, the index of a file's blocks is not.
        let admit = self.scan.is_none() && bounds.after.is_some_and(|key| key[0] == 2);
        let page = self.read(reference, level, &mut bytes, admit)?;
        if !admit {
            page.verify_records(reference, level)?;
        }
        if let Some(first) = first {
            if page.record(0)?.0 != first {
                return Err(Errno::EIO);
            }
        }
        let mut start = bounds
            .after
            .map_or(Ok(0), |after| page.lower_bound(after))?;
        if level != 0
            && start > 0
            && (start == page.count || Some(page.record(start)?.0) != bounds.after)
        {
            start -= 1;
        }
        for slot in start..page.count {
            let (key, value) = page.record(slot)?;
            if bounds.end.is_some_and(|end| key >= end) {
                break;
            }
            if level == 0 {
                if bounds.after.is_none_or(|after| key > after)
                    && !visit(self.storage, reference.number, key, value)?
                {
                    return Ok(false);
                }
            } else {
                let child = PageRef::decode(value, reference.number)?;
                if !self.visit_base(child, level - 1, Some(key), bounds, visit)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

fn append(
    storage: &mut impl PositionedStorage,
    end: &mut u64,
    bytes: &[u8],
    window: Option<&mut AppendWindow>,
    digest: Option<[u8; 32]>,
) -> Result<PageRef, Errno> {
    debug_assert_eq!(bytes.len() % PAGE_BYTES, 0);
    let number = *end;
    let next = number
        .checked_add((bytes.len() / PAGE_BYTES) as u64)
        .ok_or(Errno::EFBIG)?;
    offset(next)?;
    match window {
        Some(window) => window.append(storage, number, bytes)?,
        None => storage.write_all_at(offset(number)?, bytes)?,
    }
    *end = next;
    Ok(PageRef {
        number,
        digest: digest.unwrap_or_else(|| checksum::digest(bytes)),
    })
}

/// Most memory for the leaves that no index page has yet: about 15,000 of them.
const WAITING_LEAVES_BYTES: usize = if cfg!(test) { 128 * 1024 } else { 1024 * 1024 };

/// Build a sealed volume from sorted records. Images, migration and
/// compaction can all stream into this builder.
pub struct KifsVolumeBuilder<S> {
    storage: S,
    levels: IoBuffer<PageBuilder>,
    /// Leaves that are written, as the length and bytes of the first key and
    /// the reference. Their index pages are written together, because the
    /// leaves compress better without them in between: with 29,000 files the
    /// whole image is 1.6 % smaller.
    waiting_leaves: IoBuffer<u8>,
    pending_pages: IoBuffer<u8>,
    pending_units: u64,
    append_window: Option<AppendWindow>,
    last: Option<EncodedKey>,
    max_inode: u64,
    end: u64,
    usage: Usage,
    identity: [u8; 32],
    error: Option<Errno>,
}

impl<S: PositionedStorage> KifsVolumeBuilder<S> {
    pub fn new(mut storage: S, capacity_blocks: u64, identity: [u8; 32]) -> Result<Self, Errno> {
        if storage.len()? != 0 {
            return Err(Errno::EEXIST);
        }
        let usage = Usage {
            capacity_blocks,
            data_blocks: 0,
            metadata_bytes: 0,
        };
        if capacity_blocks < usage.allocated_blocks()
            || capacity_blocks > MAX_STORAGE_BYTES / BLOCK_BYTES as u64
        {
            return Err(Errno::EINVAL);
        }
        let mut levels = IoBuffer::try_with_capacity(1)?;
        levels.push(PageBuilder::new(0));
        Ok(Self {
            storage,
            levels,
            waiting_leaves: IoBuffer::new(),
            pending_pages: IoBuffer::try_filled(BLOCK_BYTES, 0)?,
            pending_units: 0,
            append_window: None,
            last: None,
            max_inode: 0,
            end: 0,
            usage,
            identity,
            error: None,
        })
    }

    pub fn push_metadata(&mut self, key: Key<'_>, value: &[u8]) -> Result<(), Errno> {
        if matches!(key, Key::Block { .. }) || value.is_empty() || value.len() > MAX_VALUE_BYTES {
            return Err(Errno::EINVAL);
        }
        let encoded = EncodedKey::new(key)?;
        self.push_record(&encoded, value, 0)?;
        if let Key::Inode(inode) = key {
            self.max_inode = self.max_inode.max(inode);
        }
        Ok(())
    }

    pub fn push_block(
        &mut self,
        inode: u64,
        block: u64,
        data: &[u8; BLOCK_BYTES],
    ) -> Result<(), Errno> {
        self.push_known_block(inode, block, data, None)
    }

    /// [`Self::push_block`] for a block whose digest the caller has checked.
    fn push_known_block(
        &mut self,
        inode: u64,
        block: u64,
        data: &[u8; BLOCK_BYTES],
        digest: Option<[u8; 32]>,
    ) -> Result<(), Errno> {
        let key = EncodedKey::new(Key::Block { inode, block })?;
        let result = (|| {
            self.check_key(&key)?;
            self.flush_pages()?;
            let reference = append(
                &mut self.storage,
                &mut self.end,
                data,
                self.append_window.as_mut(),
                digest,
            )?;
            self.push_record(&key, &reference.encode(), 1)
        })();
        if let Err(error) = result {
            self.error = Some(error);
        }
        result
    }

    fn check_key(&self, key: &EncodedKey) -> Result<(), Errno> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self
            .last
            .as_ref()
            .is_some_and(|last| last.bytes() >= key.bytes())
        {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    fn push_record(&mut self, key: &EncodedKey, value: &[u8], blocks: u64) -> Result<(), Errno> {
        self.check_key(key)?;
        self.usage.metadata_bytes += record_bytes(key.bytes(), value.len());
        self.usage.data_blocks += blocks;
        let result = if self.usage.allocated_blocks() > self.usage.capacity_blocks {
            Err(Errno::ENOSPC)
        } else {
            self.push_at(0, key, value)
        };
        if let Err(error) = result {
            self.error = Some(error);
            return Err(error);
        }
        self.last = Some(*key);
        Ok(())
    }

    fn push_at(&mut self, level: u8, key: &EncodedKey, value: &[u8]) -> Result<(), Errno> {
        if level > MAX_LEVEL {
            return Err(Errno::EFBIG);
        }
        let index = usize::from(level);
        if index == self.levels.len() {
            self.levels.try_reserve_exact(1)?;
            self.levels.push(PageBuilder::new(level));
        }
        if !self.levels[index].push(key, value) {
            let (first, reference) = self.spill(level)?;
            if level == 0 {
                self.push_leaf(&first, reference)?;
            } else {
                self.push_at(level + 1, &first, &reference.encode())?;
            }
            if !self.levels[index].push(key, value) {
                return Err(Errno::EIO);
            }
        }
        Ok(())
    }

    fn push_leaf(&mut self, first: &EncodedKey, reference: PageRef) -> Result<(), Errno> {
        let length = 2 + first.bytes().len() + CHILD_BYTES;
        if self.waiting_leaves.len() + length > WAITING_LEAVES_BYTES
            || self.waiting_leaves.try_reserve(length).is_err()
        {
            self.push_waiting_leaves()?;
            if self.waiting_leaves.try_reserve(length).is_err() {
                return self.push_at(1, first, &reference.encode());
            }
        }
        self.waiting_leaves.extend_from_slice(&(first.bytes().len() as u16).to_le_bytes());
        self.waiting_leaves.extend_from_slice(first.bytes());
        self.waiting_leaves.extend_from_slice(&reference.encode());
        Ok(())
    }

    fn push_waiting_leaves(&mut self) -> Result<(), Errno> {
        let mut leaves = core::mem::take(&mut self.waiting_leaves);
        let mut rest = &leaves[..];
        while let Some((length, entry)) = rest.split_first_chunk() {
            let length = usize::from(u16::from_le_bytes(*length));
            let (first, entry) = entry.split_at_checked(length).ok_or(Errno::EIO)?;
            let (reference, entry) = entry.split_at_checked(CHILD_BYTES).ok_or(Errno::EIO)?;
            self.push_at(1, &EncodedKey::from_bytes(first), reference)?;
            rest = entry;
        }
        leaves.clear();
        self.waiting_leaves = leaves;
        Ok(())
    }

    fn spill(&mut self, level: u8) -> Result<(EncodedKey, PageRef), Errno> {
        let page = &mut self.levels[usize::from(level)];
        page.finish();
        let reference = PageRef {
            number: self.end,
            digest: checksum::digest(&page.bytes),
        };
        offset(self.end + 1)?;
        let start = self.pending_units as usize * PAGE_BYTES;
        self.pending_pages[start..start + PAGE_BYTES].copy_from_slice(&page.bytes);
        self.pending_units += 1;
        self.end += 1;
        let first = page.first_key();
        *page = PageBuilder::new(level);
        if self.pending_units == BLOCK_UNITS {
            self.flush_pages()?;
        }
        Ok((first, reference))
    }

    fn flush_pages(&mut self) -> Result<(), Errno> {
        if self.pending_units != 0 {
            let first = self.end - self.pending_units;
            let length = self.pending_units as usize * PAGE_BYTES;
            let bytes = &self.pending_pages[..length];
            match self.append_window.as_mut() {
                Some(window) => window.append(&mut self.storage, first, bytes)?,
                None => self.storage.write_all_at(offset(first)?, bytes)?,
            }
            self.pending_units = 0;
        }
        Ok(())
    }

    pub fn finish(mut self, next_inode: u64) -> Result<KifsVolume<S>, Errno> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if next_inode <= self.max_inode {
            return Err(Errno::EINVAL);
        }
        let mut level = 0;
        if !self.waiting_leaves.is_empty() || self.levels.len() > 1 {
            let (first, reference) = self.spill(0)?;
            self.push_leaf(&first, reference)?;
            self.push_waiting_leaves()?;
            level = 1;
        }
        while usize::from(level) + 1 < self.levels.len() {
            let (first, reference) = self.spill(level)?;
            self.push_at(level + 1, &first, &reference.encode())?;
            level += 1;
        }
        let (_, root) = self.spill(level)?;
        self.flush_pages()?;
        if let Some(window) = &mut self.append_window {
            window.drain(&mut self.storage)?;
        }
        let committed = Superblock {
            sequence: 1,
            root,
            level,
            end: self.end,
            usage: self.usage,
            next_inode,
            identity: self.identity,
        };
        self.storage.flush()?;
        for slot in [1, 0] {
            write_superblock(&mut self.storage, slot, committed)?;
        }
        // A new generation must start with two intact authorities. A mounted
        // computer can recover an older commit with one surviving replica.
        for slot in [0, 1] {
            if read_superblock(&mut self.storage, slot)? != Some(committed) {
                return Err(Errno::EIO);
            }
        }
        Ok(KifsVolume::from_committed(self.storage, committed, 0))
    }
}

fn write_superblock(
    storage: &mut impl PositionedStorage,
    slot: u64,
    block: Superblock,
) -> Result<(), Errno> {
    storage.write_all_at(slot * BLOCK_BYTES as u64, &block.encode())?;
    storage.flush()
}

pub struct Transaction<'a, S> {
    stat_changes: stat_invalidation::Changes,
    next: Superblock,
    tree: Tree<'a, S>,
    error: Option<Errno>,
}

impl<S: PositionedStorage> Transaction<'_, S> {
    pub fn allocate_inode(&mut self) -> Result<u64, Errno> {
        let number = self.next.next_inode;
        self.next.next_inode = number.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        Ok(number)
    }

    pub fn lookup(&mut self, key: Key<'_>, output: &mut [u8]) -> Result<Option<usize>, Errno> {
        if matches!(key, Key::Block { .. }) {
            return Err(Errno::EINVAL);
        }
        self.tree
            .lookup_record(self.next, EncodedKey::new(key)?.bytes(), output)
    }

    pub fn read_block(
        &mut self,
        inode: u64,
        block: u64,
        output: &mut [u8; BLOCK_BYTES],
    ) -> Result<bool, Errno> {
        self.tree.read_block(self.next, inode, block, output)
    }

    /// Remove every part of an attribute.
    fn remove_attribute(&mut self, inode: u64, kind: u32) -> Result<(), Errno> {
        let start = EncodedKey::new(Key::Attribute { inode, kind, chunk: 0 })?;
        let end = match kind.checked_add(1) {
            Some(kind) => EncodedKey::new(Key::Attribute { inode, kind, chunk: 0 })?,
            None => EncodedKey::from_bytes(&prefix_end(4, inode)),
        };
        self.apply_edits(&[Edit::range(start.bytes(), end.bytes())])
    }

    fn remove_archives(&mut self) -> Result<(), Errno> {
        self.apply_edits(&[Edit::range(&key_prefix(5, 0), &key_prefix(6, 0))])
    }

    pub fn directory_is_empty(&mut self, inode: u64) -> Result<bool, Errno> {
        self.tree
            .visit_directory(self.next, inode, None, |_, _| Ok(false))
    }

    pub fn put_metadata(&mut self, key: Key<'_>, value: &[u8]) -> Result<(), Errno> {
        if matches!(key, Key::Block { .. })
            || matches!(key, Key::Inode(number) if number >= self.next.next_inode)
            || value.is_empty()
            || value.len() > MAX_VALUE_BYTES
        {
            return Err(Errno::EINVAL);
        }
        self.change(EncodedKey::new(key)?, Some(value))
    }

    pub fn put_block(
        &mut self,
        inode: u64,
        block: u64,
        bytes: &[u8; BLOCK_BYTES],
    ) -> Result<(), Errno> {
        let key = EncodedKey::new(Key::Block { inode, block })?;
        let result = (|| {
            if let Some(error) = self.error {
                return Err(error);
            }
            let reference = self.tree.append_block(bytes)?;
            self.change(key, Some(&reference.encode()))
        })();
        if let Err(error) = result {
            self.error = Some(error);
        }
        result
    }

    pub fn remove(&mut self, key: Key<'_>) -> Result<(), Errno> {
        self.change(EncodedKey::new(key)?, None)
    }

    /// Retire all data and metadata after the caller releases the last
    /// namespace link, descriptor and shared mapping.
    pub fn reclaim_inode(&mut self, inode: u64, record: &InodeRecord) -> Result<(), Errno> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let key = EncodedKey::new(Key::Inode(inode))?;
        let result = self.retire_records(inode, record, &[Edit::point(key.bytes(), None)]);
        if let Err(error) = result {
            self.error = Some(error);
        }
        result
    }

    fn retire_records(
        &mut self,
        inode: u64,
        record: &InodeRecord,
        metadata: &[Edit<'_>],
    ) -> Result<(), Errno> {
        let blocks = key_prefix(3, inode);
        let blocks_end = prefix_end(3, inode);
        let attrs = key_prefix(4, inode);
        let attrs_end = prefix_end(4, inode);
        // Metadata contains the inode and, on unlink, its parent and name.
        debug_assert!(!metadata.is_empty() && metadata.len() <= 3);
        let mut edits = [metadata[0]; 5];
        edits[..metadata.len()].copy_from_slice(metadata);
        let mut count = metadata.len();
        // A range costs a search, and most files have no attributes.
        if record.data_blocks != 0 {
            edits[count] = Edit::range(&blocks, &blocks_end);
            count += 1;
        }
        if record.data_blocks == 0 || record.mode & S_IFMT != S_IFREG {
            edits[count] = Edit::range(&attrs, &attrs_end);
            count += 1;
        }
        self.apply_edits(&edits[..count])
    }

    fn remove_blocks_from(&mut self, inode: u64, first: u64) -> Result<u64, Errno> {
        let start = EncodedKey::new(Key::Block {
            inode,
            block: first,
        })?;
        let end = prefix_end(3, inode);
        let before = self.next.usage.data_blocks;
        self.apply_edits(&[Edit::range(start.bytes(), &end)])?;
        Ok(before - self.next.usage.data_blocks)
    }

    fn change(&mut self, key: EncodedKey, value: Option<&[u8]>) -> Result<(), Errno> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let result = self.apply_edits(&[Edit::point(key.bytes(), value)]);
        if let Err(error) = result {
            self.error = Some(error);
        }
        result
    }

    // Edits are unique and sorted in the namespace's encoded key order.
    fn apply_edits(&mut self, edits: &[Edit<'_>]) -> Result<(), Errno> {
        self.stat_changes.observe(edits);
        debug_assert!(edits.windows(2).all(|pair| pair[0].key < pair[1].key));
        if self.tree.base_edits.is_some() {
            return self.stage_edits(edits);
        }
        let Some(mut replacements) =
            self.tree
                .rewrite(self.next.root, self.next.level, edits, &mut self.next.usage)?
        else {
            return Ok(());
        };
        let mut level = self.next.level;
        while replacements.children().len() > 1 {
            if level == MAX_LEVEL {
                replacements = self.tree.repack_top(&replacements, level)?;
                break;
            }
            level += 1;
            let mut writer = PageRewriter::new(level, None);
            for child in replacements.children() {
                writer.push(
                    &mut self.tree,
                    child.first.bytes(),
                    &child.reference.encode(),
                )?;
            }
            replacements = writer.finish(&mut self.tree)?;
        }
        self.set_root(replacements.children().first(), level)?;
        if let Some(cache) = &mut self.tree.records {
            for edit in edits {
                // Range erasure only removes blocks, attributes and archives.
                // Nothing about these is cached.
                debug_assert!(edit.end.is_none() || matches!(edit.key[0], 3 | 4 | 5));
                if edit.end.is_none() {
                    cache.edit(edit.key, edit.value);
                }
            }
        }
        Ok(())
    }

    // All these complete blocks lie beyond the old logical EOF. Partial
    // overwrites take the ordinary read-modify-write path with verification.
    fn append_file_blocks(
        &mut self,
        inode: u64,
        first: u64,
        bytes: &[u8],
        inode_value: Option<&[u8]>,
        // The file has no blocks yet.
        is_first: bool,
    ) -> Result<(), Errno> {
        // Most files have one block. Room for a whole batch takes time to clear.
        if bytes.len() == BLOCK_BYTES {
            self.append_blocks::<1, 2>(inode, first, bytes, inode_value, is_first)
        } else {
            self.append_blocks::<BLOCK_BATCH, { BLOCK_BATCH + 1 }>(inode, first, bytes, inode_value, is_first)
        }
    }

    /// Up to `BLOCKS` blocks, with an edit for each and one for the inode.
    fn append_blocks<const BLOCKS: usize, const EDITS: usize>(
        &mut self,
        inode: u64,
        first: u64,
        bytes: &[u8],
        inode_value: Option<&[u8]>,
        is_first: bool,
    ) -> Result<(), Errno> {
        let count = bytes.len() / BLOCK_BYTES;
        debug_assert!(count > 0 && count <= BLOCKS && bytes.len() % BLOCK_BYTES == 0);
        let mut keys = [[0u8; 17]; BLOCKS];
        let mut references = [[0u8; CHILD_BYTES]; BLOCKS];
        let start = self.tree.end;
        let direct = bytes.len() >= APPEND_WINDOW_BYTES;
        let stage_run =
            direct && self.can_stage_block_run(inode, first, count, inode_value.is_some())?;
        if direct {
            if let Some(window) = &mut self.tree.appends {
                window.drain(self.tree.storage)?;
            }
            let next = start
                .checked_add(count as u64 * BLOCK_UNITS)
                .ok_or(Errno::EFBIG)?;
            offset(next)?;
            self.tree.storage.write_all_at(offset(start)?, bytes)?;
            self.tree.end = next;
        }
        if direct {
            let mut remember = |index, digest| {
                references[index] = PageRef {
                    number: start + index as u64 * BLOCK_UNITS,
                    digest,
                }.encode();
                Ok(())
            };
            if self.tree.journal_tail_start.is_some() {
                for index in 0..count {
                    remember(index, LIVE_DIGEST)?;
                }
            } else {
                checksum::for_each_block(bytes, remember)?;
            }
        }
        for (i, block) in bytes.chunks_exact(BLOCK_BYTES).enumerate() {
            keys[i][..9].copy_from_slice(&key_prefix(3, inode));
            keys[i][9..].copy_from_slice(&(first + i as u64).to_be_bytes());
            if !direct {
                references[i] = self.tree.append_block(block.try_into().unwrap())?.encode();
            }
        }
        let inode_key = key_prefix(1, inode);
        let mut edits = [Edit::point(&inode_key, inode_value); EDITS];
        for i in 0..count {
            edits[i + 1] = Edit { is_new: is_first, ..Edit::point(&keys[i], Some(&references[i])) };
        }
        let old = self.next.usage.data_blocks;
        if stage_run {
            self.stat_changes.block_run(inode, inode_value);
            self.stage_new_block_run(inode_value.map(|_| edits[0]), &edits[1..count + 1])?;
        } else {
            self.apply_edits(&edits[usize::from(inode_value.is_none())..count + 1])?;
        }
        if self.next.usage.data_blocks.checked_sub(old) != Some(count as u64) {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    fn set_root(&mut self, replacement: Option<&Child>, level: u8) -> Result<(), Errno> {
        let (mut root, mut level) = match replacement {
            Some(child) => (child.reference, level),
            None => {
                let mut page = PageBuilder::new(0);
                page.finish();
                (self.tree.append(&page.bytes)?, 0)
            }
        };
        let mut bytes = [0; PAGE_BYTES];
        while level != 0 {
            let page = self.tree.read(root, level, &mut bytes, false)?;
            if page.count != 1 {
                break;
            }
            self.tree.retire(root, PAGE_BYTES);
            root = PageRef::decode(page.record(0)?.1, root.number)?;
            level -= 1;
        }
        self.next.root = root;
        self.next.level = level;
        Ok(())
    }
}

fn key_prefix(kind: u8, inode: u64) -> [u8; 9] {
    let mut key = [kind; 9];
    key[1..].copy_from_slice(&inode.to_be_bytes());
    key
}

#[derive(Clone, Copy)]
struct Edit<'a> {
    key: &'a [u8],
    value: Option<&'a [u8]>,
    end: Option<&'a [u8]>,
    /// The caller knows that there is no such record.
    is_new: bool,
}

impl<'a> Edit<'a> {
    fn new_point(key: &'a [u8], value: &'a [u8]) -> Self {
        Self { is_new: true, ..Self::point(key, Some(value)) }
    }

    fn point(key: &'a [u8], value: Option<&'a [u8]>) -> Self {
        Self {
            key,
            value,
            end: None,
            is_new: false,
        }
    }

    fn range(start: &'a [u8], end: &'a [u8]) -> Self {
        Self {
            key: start,
            value: None,
            end: Some(end),
            is_new: false,
        }
    }
}

fn prefix_end(kind: u8, inode: u64) -> [u8; 9] {
    inode
        .checked_add(1)
        .map_or_else(|| key_prefix(kind + 1, 0), |next| key_prefix(kind, next))
}

// Bounds the workspace for keys and references, independently of the syscall size.
const BLOCK_BATCH: usize = 16;

struct Child {
    first: EncodedKey,
    reference: PageRef,
}

/// A page normally produces exactly one child. Splits alone need a vector.
enum Replacements {
    Empty,
    One(Child),
    Split(IoBuffer<Child>),
}

impl Replacements {
    fn push(&mut self, child: Child) -> Result<(), Errno> {
        match self {
            Self::Empty => *self = Self::One(child),
            Self::One(_) => {
                let mut split = IoBuffer::try_with_capacity(2)?;
                let Self::One(first) = core::mem::replace(self, Self::Empty) else {
                    unreachable!()
                };
                split.push(first);
                split.push(child);
                *self = Self::Split(split);
            }
            Self::Split(split) => {
                split.try_reserve(1)?;
                split.push(child);
            }
        }
        Ok(())
    }

    fn children(&self) -> &[Child] {
        match self {
            Self::Empty => &[],
            Self::One(child) => core::slice::from_ref(child),
            Self::Split(children) => children,
        }
    }
}

struct PageRewriter<'a> {
    level: u8,
    original_last_key: Option<&'a [u8]>,
    page: PageBuilder,
    children: Replacements,
}

impl<'a> PageRewriter<'a> {
    fn new(level: u8, original_last_key: Option<&'a [u8]>) -> Self {
        Self {
            level,
            original_last_key,
            page: PageBuilder::new(level),
            children: Replacements::Empty,
        }
    }

    fn push<S: PositionedStorage>(
        &mut self,
        tree: &mut Tree<'_, S>,
        key: &[u8],
        value: &[u8],
    ) -> Result<(), Errno> {
        if !self.page.push_bytes(key, value) {
            // An interior insertion displaced an existing key. Sealing a
            // full left page here would let reverse inserts repeatedly split
            // the same path, building a spine of single-child index pages.
            if self.original_last_key.is_some_and(|last| key <= last) {
                let right = self.page.split_with_record(key, value)?;
                self.spill(tree)?;
                self.page = right;
                return Ok(());
            }
            self.spill(tree)?;
            if !self.page.push_bytes(key, value) {
                return Err(Errno::EIO);
            }
        }
        Ok(())
    }

    fn spill<S: PositionedStorage>(&mut self, tree: &mut Tree<'_, S>) -> Result<(), Errno> {
        self.page.finish();
        self.children.push(Child {
            first: self.page.first_key(),
            reference: tree.append(&self.page.bytes)?,
        })?;
        self.page = PageBuilder::new(self.level);
        Ok(())
    }

    fn finish<S: PositionedStorage>(
        mut self,
        tree: &mut Tree<'_, S>,
    ) -> Result<Replacements, Errno> {
        if self.page.count != 0 {
            self.spill(tree)?;
        }
        Ok(self.children)
    }
}

impl<S: PositionedStorage> Tree<'_, S> {
    // Older sparse trees can reach the wire-format depth ceiling while
    // neighboring index pages remain nearly empty. Repack just the top
    // two levels before refusing a root split.
    fn repack_top(&mut self, roots: &Replacements, level: u8) -> Result<Replacements, Errno> {
        let mut lower = PageRewriter::new(level - 1, None);
        let mut last_key: Option<EncodedKey> = None;
        for top in roots.children() {
            let mut top_bytes = [0; PAGE_BYTES];
            let top_page = self.read(top.reference, level, &mut top_bytes, false)?;
            top_page.verify_records(top.reference, level)?;
            if top_page.record(0)?.0 != top.first.bytes() {
                return Err(Errno::EIO);
            }
            for slot in 0..top_page.count {
                let (separator, value) = top_page.record(slot)?;
                let child = PageRef::decode(value, top.reference.number)?;
                let mut bytes = [0; PAGE_BYTES];
                let page = self.read(child, level - 1, &mut bytes, false)?;
                page.verify_records(child, level - 1)?;
                if page.record(0)?.0 != separator
                    || last_key.as_ref().is_some_and(|last| last.bytes() >= separator)
                {
                    return Err(Errno::EIO);
                }
                for i in 0..page.count {
                    let (key, value) = page.record(i)?;
                    lower.push(self, key, value)?;
                }
                last_key = Some(EncodedKey::from_bytes(page.record(page.count - 1)?.0));
            }
        }
        let children = lower.finish(self)?;
        let mut packed = PageRewriter::new(level, None);
        for child in children.children() {
            packed.push(self, child.first.bytes(), &child.reference.encode())?;
        }
        let result = packed.finish(self)?;
        if result.children().len() != 1 {
            return Err(Errno::EFBIG);
        }
        Ok(result)
    }

    fn rewrite(
        &mut self,
        reference: PageRef,
        level: u8,
        edits: &[Edit<'_>],
        usage: &mut Usage,
    ) -> Result<Option<Replacements>, Errno> {
        let mut bytes = IoBuffer::try_filled(PAGE_BYTES, 0)?;
        let page = self.read(reference, level, &mut bytes, true)?;
        let last_key = if page.count == 0 {
            None
        } else {
            Some(page.record(page.count - 1)?.0)
        };
        let mut writer = PageRewriter::new(level, last_key);
        let mut changed = false;
        if level == 0 {
            let mut slot = 0;
            for edit in edits {
                while slot < page.count && page.record(slot)?.0 < edit.key {
                    let (key, value) = page.record(slot)?;
                    writer.push(self, key, value)?;
                    slot += 1;
                }
                if let Some(end) = edit.end {
                    while slot < page.count {
                        let (key, value) = page.record(slot)?;
                        if key >= end {
                            break;
                        }
                        let block = matches!(decode_key(key)?, Key::Block { .. });
                        if block {
                            self.retire(PageRef::decode(value, reference.number)?, BLOCK_BYTES);
                        }
                        usage.remove_record(key, value.len(), block)?;
                        changed = true;
                        slot += 1;
                    }
                    continue;
                }
                let old = if slot < page.count && page.record(slot)?.0 == edit.key {
                    let value = page.record(slot)?.1;
                    slot += 1;
                    Some(value)
                } else {
                    None
                };
                if old != edit.value {
                    changed = true;
                    let block = u64::from(edit.key[0] == 3);
                    if let Some(value) = old {
                        if block != 0 {
                            self.retire(PageRef::decode(value, reference.number)?, BLOCK_BYTES);
                        }
                        usage.remove_record(edit.key, value.len(), block != 0)?;
                    }
                    if let Some(value) = edit.value {
                        usage.metadata_bytes += record_bytes(edit.key, value.len());
                        usage.data_blocks += block;
                    }
                }
                if let Some(value) = edit.value {
                    writer.push(self, edit.key, value)?;
                }
            }
            for slot in slot..page.count {
                let (key, value) = page.record(slot)?;
                writer.push(self, key, value)?;
            }
        } else {
            let mut remaining = edits;
            // Until a separator changes, only fixed-size child references
            // differ. Keep the original page layout and patch those references.
            let mut patched = [0u8; PAGE_BYTES];
            let mut repacking = false;
            for slot in 0..page.count {
                let (key, value) = page.record(slot)?;
                let boundary = if slot + 1 < page.count {
                    Some(page.record(slot + 1)?.0)
                } else {
                    None
                };
                let count = boundary.map_or(remaining.len(), |end| {
                    remaining.partition_point(|edit| edit.key < end)
                });
                if count != 0 {
                    let child = PageRef::decode(value, reference.number)?;
                    let subset = &remaining[..count];
                    let crosses = boundary
                        .is_some_and(|key| subset[count - 1].end.is_some_and(|end| end > key));
                    remaining = &remaining[count - usize::from(crosses)..];
                    if let Some(replacements) = self.rewrite(child, level - 1, subset, usage)? {
                        if !repacking {
                            if !changed {
                                page.copy_to(&mut patched);
                            }
                            if let [new] = replacements.children() {
                                if new.first.bytes() == key {
                                    let start = page.value_offset(slot, key.len());
                                    patched[start..start + value.len()]
                                        .copy_from_slice(&new.reference.encode());
                                    changed = true;
                                    continue;
                                }
                            }
                            let preceding = Page::open(&patched, level)?;
                            for previous in 0..slot {
                                let (key, value) = preceding.record(previous)?;
                                writer.push(self, key, value)?;
                            }
                            repacking = true;
                        }
                        for new in replacements.children() {
                            writer.push(self, new.first.bytes(), &new.reference.encode())?;
                        }
                        changed = true;
                        continue;
                    }
                }
                if repacking {
                    writer.push(self, key, value)?;
                }
            }
            if changed && !repacking {
                self.cache.discard(reference);
                self.retire(reference, PAGE_BYTES);
                return Ok(Some(Replacements::One(Child {
                    first: EncodedKey::from_bytes(page.record(0)?.0),
                    reference: self.append(&patched)?,
                })));
            }
        }
        if changed {
            self.cache.discard(reference);
            self.retire(reference, PAGE_BYTES);
            Ok(Some(writer.finish(self)?))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
