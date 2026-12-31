//! A mounted volume whose edits a redo journal records.
//!
//! New pages and blocks stay in memory, in a tail that starts where the
//! committed volume ends. Sync writes only the journal. When either is full,
//! [`KifsNamespace::checkpoint`] writes the tail into the volume and starts the
//! journal over.
use super::{RedoJournal, kept::Kept, root_identity};
use crate::IoBuffer;
use crate::filesystem_tree::{CHILD_BYTES, PAGE_BYTES, Page, PageRef};
use crate::kifs_v3::{
    DEFAULT_VOLUME_BLOCKS,
    AppendWindow, BLOCK_BYTES, BLOCK_UNITS, CHECKPOINT_APPEND_WINDOW_BYTES, KifsNamespace, KifsVolume,
    LIVE_DIGEST, append, checksum, offset, page_cache::PageCache,
};
use crate::positioned_storage::{LookAtPage, PositionedStorage};
use alloc::boxed::Box;
use wasm_posix_shared::Errno;

const LIVE_TAIL_LIMIT: usize = 8 * 1024 * 1024;
/// The largest single edit fits into this: a write of
/// [`MAX_BATCH_WRITE_BYTES`](super::MAX_BATCH_WRITE_BYTES), and its index.
const SMALLEST_TAIL_LIMIT: usize = 3584 * 1024;
const _: () = assert!(super::MAX_BATCH_WRITE_BYTES + 256 * 1024 <= SMALLEST_TAIL_LIMIT);

/// How long the buffer may get. It is charged twice its size, and only an edit
/// writes it out when memory runs short. So on a small kernel, half of what may
/// be used stays free for everything else.
fn tail_limit() -> usize {
    (crate::io_buffer::IO_MEMORY.usage().1 / 4).clamp(SMALLEST_TAIL_LIMIT, LIVE_TAIL_LIMIT)
}
/// The tail grows by pieces, so that it never needs room for a copy of itself.
const PIECE_BYTES: usize = 64 * 1024;

/// The file of a mounted volume, and the tail kept in memory after it.
pub(crate) struct MountStorage {
    file: Box<dyn PositionedStorage + Send>,
    /// Without one, everything goes to the file.
    tail: Option<Tail>,
}

struct Tail {
    start: u64,
    length: u64,
    bytes: TailBytes,
}

enum TailBytes {
    /// Until a checkpoint: a buffer, and at most [`tail_limit`].
    Buffer(IoBuffer<IoBuffer<u8>>),
    /// As long as the computer runs: the contents of its files.
    Kept(Kept),
}

impl Tail {
    fn at(end: u64) -> Self {
        // The end was checked when the volume reached it.
        let start = offset(end).expect("a valid volume end");
        Self { start, length: 0, bytes: TailBytes::Buffer(IoBuffer::new()) }
    }

    fn kept(end: u64) -> Self {
        Self { bytes: TailBytes::Kept(Kept::default()), ..Self::at(end) }
    }

    fn read(&self, at: u64, dst: &mut [u8]) -> Result<(), Errno> {
        at.checked_add(dst.len() as u64).filter(|&end| end <= self.length).ok_or(Errno::EIO)?;
        let pieces = match &self.bytes {
            TailBytes::Kept(kept) => return kept.read(at, dst),
            TailBytes::Buffer(pieces) => pieces,
        };
        let at = at as usize;
        let mut read = 0;
        while read < dst.len() {
            let (piece, within) = ((at + read) / PIECE_BYTES, (at + read) % PIECE_BYTES);
            let count = (PIECE_BYTES - within).min(dst.len() - read);
            dst[read..read + count].copy_from_slice(&pieces[piece][within..within + count]);
            read += count;
        }
        Ok(())
    }

    /// The bytes of the index page at `at`, in one or two parts.
    fn page_parts(&self, at: u64) -> Option<(&[u8], &[u8])> {
        match &self.bytes {
            TailBytes::Kept(kept) => kept.page_parts(at),
            TailBytes::Buffer(pieces) => {
                let at = at as usize;
                let page = pieces.get(at / PIECE_BYTES)?.get(at % PIECE_BYTES..)?.get(..PAGE_BYTES)?;
                Some((page, &[]))
            }
        }
    }

    /// EAGAIN when the tail is full: a checkpoint empties it. A write that
    /// memory has no room for changes nothing.
    fn write(&mut self, at: u64, src: &[u8]) -> Result<(), Errno> {
        if at > self.length {
            return Err(Errno::EIO);
        }
        let end = at.checked_add(src.len() as u64).ok_or(Errno::EAGAIN)?;
        match &mut self.bytes {
            TailBytes::Kept(kept) if at == self.length => kept.append(at, src)?,
            TailBytes::Kept(kept) => kept.overwrite(at, src)?,
            TailBytes::Buffer(pieces) => {
                if end > SMALLEST_TAIL_LIMIT as u64 && end > tail_limit() as u64 {
                    return Err(Errno::EAGAIN);
                }
                let at = at as usize;
                while pieces.len() * PIECE_BYTES < end as usize {
                    pieces.try_push(IoBuffer::try_filled(PIECE_BYTES, 0)?)?;
                }
                let mut written = 0;
                while written < src.len() {
                    let (piece, within) = ((at + written) / PIECE_BYTES, (at + written) % PIECE_BYTES);
                    let count = (PIECE_BYTES - within).min(src.len() - written);
                    pieces[piece][within..within + count].copy_from_slice(&src[written..written + count]);
                    written += count;
                }
            }
        }
        self.length = self.length.max(end);
        Ok(())
    }
}

impl MountStorage {
    pub(crate) fn direct(file: Box<dyn PositionedStorage + Send>) -> Self {
        Self { file, tail: None }
    }
}

/// Keep what follows `base` in memory until a checkpoint. Returns what its
/// journal must be bound to.
pub(crate) fn open_checkpoint(
    base: KifsVolume<Box<dyn PositionedStorage + Send>>,
) -> Result<(KifsNamespace<MountStorage>, [u8; 32]), Errno> {
    if base.pending_operations != 0
        || base.publication_error.is_some()
        || base.handoff_pending
        || base.journal_tail_start.is_some()
    {
        return Err(Errno::EBUSY);
    }
    let binding = root_identity(&base.live);
    let committed = base.live;
    let first_write_slot = base.first_write_slot;
    let storage = MountStorage { file: base.into_storage(), tail: Some(Tail::at(committed.end)) };
    // 2026-12-02: Open or build already selected the checkpoint's committed
    // roots under this owner's handle. The empty tail retains that exact
    // commit, so wrapping it needs no second read of the root replicas.
    let mut volume = KifsVolume::from_committed(storage, committed, first_write_slot);
    volume.verify_root()?;
    volume.roots_deferred = true;
    // 2026-11-30: Only the wrapper created here owns every byte after
    // the verified checkpoint. Scope the in-memory references to it.
    volume.journal_tail_start = Some(committed.end);
    volume.first_made = committed.next_inode;
    let mut namespace = KifsNamespace::open(volume)?;
    namespace.enable_group_commit();
    Ok((namespace, binding))
}

/// Keep every change to `image` in memory. As on a new disk, there is room for
/// more than the image says.
pub(crate) fn open_in_memory(
    image: Box<dyn PositionedStorage + Send>,
    identity: [u8; 32],
) -> Result<KifsNamespace<MountStorage>, Errno> {
    let (mut namespace, _) = open_checkpoint(KifsVolume::open(image, identity)?)?;
    let live = &mut namespace.volume.live;
    live.usage.capacity_blocks = live.usage.capacity_blocks.max(DEFAULT_VOLUME_BLOCKS);
    namespace.volume.storage.tail = Some(Tail::kept(live.end));
    namespace.volume.epoch.in_memory = true;
    namespace.volume.use_caches_for_image();
    Ok(namespace)
}

impl KifsNamespace<MountStorage> {
    /// Memory that the changes since the image take.
    #[cfg(test)]
    pub(crate) fn bytes_in_memory(&self) -> usize {
        match &self.volume.storage.tail {
            Some(Tail { bytes: TailBytes::Kept(kept), .. }) => kept.bytes_in_memory(),
            _ => 0,
        }
    }

    /// Turn the memory of deleted files into one large piece, as far as that is
    /// possible, when it was much.
    pub(crate) fn gather_free_memory(&mut self) {
        let is_scattered = |namespace: &Self| {
            matches!(&namespace.volume.storage.tail, Some(Tail { bytes: TailBytes::Kept(kept), .. }) if kept.is_scattered())
        };
        // The last edits still hold what they replaced.
        if is_scattered(self) && self.volume.publish_pending().is_ok()
            && let Some(Tail { bytes: TailBytes::Kept(kept), .. }) = &mut self.volume.storage.tail
        {
            kept.gather();
        }
    }

    /// [`Self::gather_free_memory`], also when little was deleted.
    #[cfg(test)]
    pub(crate) fn gather_now(&mut self) {
        self.volume.publish_pending().unwrap();
        if let Some(Tail { bytes: TailBytes::Kept(kept), .. }) = &mut self.volume.storage.tail {
            kept.gather();
        }
    }

    /// Whether a checkpoint would free memory.
    pub(crate) fn has_tail(&self) -> bool {
        self.volume.storage.tail.as_ref().is_some_and(|tail| tail.length != 0)
    }

    /// Move the tail to the file, past the committed volume, where a restart
    /// ignores it. Everything stays readable and the journal stays needed.
    pub(crate) fn spill(&mut self) -> Result<(), Errno> {
        self.volume.spill()
    }

    /// Make the volume hold every edit, and empty the journal.
    ///
    /// A restart finds the previous root and the whole journal until the new
    /// root is on disk, and after that the new root and an empty journal. The
    /// new root is written last, so an error before it changes nothing that a
    /// restart sees, and the live tree remains complete after any error.
    pub(crate) fn checkpoint(
        &mut self,
        journal: &mut RedoJournal<impl PositionedStorage>,
    ) -> Result<(), Errno> {
        journal.sync()?;
        self.volume.spill()?;
        // Without a tail, the edits that are still buffered and their index
        // go to the file too, and need no memory of their own.
        self.volume.storage.tail = None;
        self.volume.journal_tail_start = None;
        let result = self.write_back(journal);
        let end = self.volume.live.end;
        self.volume.recent_block.reference = None;
        self.volume.replaced_block = None;
        self.volume.storage.tail = Some(Tail::at(end));
        self.volume.journal_tail_start = Some(end);
        result
    }

    fn write_back(
        &mut self,
        journal: &mut RedoJournal<impl PositionedStorage>,
    ) -> Result<(), Errno> {
        self.materialize_buffered()?;
        self.volume.publish_pending()?;
        let live = self.volume.live;
        self.volume.publish_roots(live, |root| journal.announce(root_identity(root)))?;
        journal.restart(root_identity(&self.volume.live));
        Ok(())
    }

    /// The error that leaves it open which root a restart finds.
    pub(crate) fn publication_error(&self) -> Option<Errno> {
        self.volume.publication_error
    }
}

impl KifsVolume<MountStorage> {
    /// Copy what the live tree still uses of the tail. Its pages and blocks
    /// get the digests that they do not need in memory, and new positions.
    fn spill(&mut self) -> Result<(), Errno> {
        let (Some(start), Some(tail)) = (self.journal_tail_start, &self.storage.tail) else {
            return Ok(());
        };
        if tail.length == 0 {
            return Ok(());
        }
        // Its pages are about to move, and memory can be what ran out.
        self.cache = PageCache::new();
        let mut copy = TailCopy {
            file: &mut self.storage.file,
            tail,
            start,
            end: start,
            window: AppendWindow::try_new(CHECKPOINT_APPEND_WINDOW_BYTES)?,
        };
        let root = copy.page(self.live.root, self.live.level)?;
        let first = copy.end;
        for block in self.epoch.points.blocks() {
            let block = PageRef::decode(block, self.live.end)?;
            if block.number >= start {
                copy.block(block)?;
            }
        }
        if let Some(window) = &mut copy.window {
            window.drain(copy.file)?;
        }
        let end = copy.end;

        // Nothing from here on can fail. The blocks of the edits went into the
        // file in order, so their references need no list.
        let mut number = first;
        for block in self.epoch.points.blocks_mut() {
            let from = u64::from_le_bytes(block[..8].try_into().unwrap());
            if from >= start {
                let mut bytes = [0; BLOCK_BYTES];
                tail.read((from - start) * PAGE_BYTES as u64, &mut bytes).expect("copied above");
                block.copy_from_slice(&PageRef { number, digest: checksum::digest(&bytes) }.encode());
                number += BLOCK_UNITS;
            }
        }
        debug_assert_eq!(number, end);
        self.live.root = root;
        self.live.end = end;
        self.published_end = end;
        self.storage.tail = Some(Tail::at(end));
        self.journal_tail_start = Some(end);
        // These name positions that now hold something else.
        self.recent_block.reference = None;
        self.replaced_block = None;
        self.stream_cursor = Default::default();
        self.last_block = None;
        Ok(())
    }
}

struct TailCopy<'a> {
    file: &'a mut Box<dyn PositionedStorage + Send>,
    tail: &'a Tail,
    start: u64,
    end: u64,
    window: Option<AppendWindow>,
}

impl TailCopy<'_> {
    fn read(&self, reference: PageRef, bytes: &mut [u8]) -> Result<(), Errno> {
        self.tail.read(offset(reference.number)? - self.tail.start, bytes)
    }

    fn append(&mut self, bytes: &[u8]) -> Result<PageRef, Errno> {
        append(self.file, &mut self.end, bytes, self.window.as_mut(), None)
    }

    /// Children go first: a page only refers to what precedes it.
    fn page(&mut self, reference: PageRef, level: u8) -> Result<PageRef, Errno> {
        if reference.number < self.start {
            return Ok(reference);
        }
        let mut copy = IoBuffer::try_filled(PAGE_BYTES, 0)?;
        self.read(reference, &mut copy)?;
        if reference.digest != LIVE_DIGEST {
            return Err(Errno::EIO);
        }
        let page = Page::open(&copy, level)?;
        page.verify_records(reference, level)?;
        for slot in 0..page.count {
            let page = Page::open(&copy, level)?;
            let (key, value) = page.record(slot)?;
            if level == 0 && key[0] != 3 {
                continue;
            }
            let child = PageRef::decode(value, reference.number)?;
            if child.number >= self.start {
                let at = page.value_offset(slot, key.len());
                let child = if level == 0 { self.block(child)? } else { self.page(child, level - 1)? };
                copy[at..at + CHILD_BYTES].copy_from_slice(&child.encode());
            }
        }
        self.append(&copy)
    }

    fn block(&mut self, reference: PageRef) -> Result<PageRef, Errno> {
        if reference.digest != LIVE_DIGEST {
            return Err(Errno::EIO);
        }
        let mut bytes = [0; BLOCK_BYTES];
        self.read(reference, &mut bytes)?;
        self.append(&bytes)
    }
}

impl PositionedStorage for MountStorage {
    fn len(&mut self) -> Result<u64, Errno> {
        match &self.tail {
            Some(tail) => Ok(tail.start + tail.length),
            None => self.file.len(),
        }
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        let Some(tail) = &self.tail else {
            return self.file.read_exact_at(offset, dst);
        };
        let in_file = tail.start.saturating_sub(offset).min(dst.len() as u64) as usize;
        let (from_file, from_tail) = dst.split_at_mut(in_file);
        if !from_tail.is_empty() {
            tail.read(offset + in_file as u64 - tail.start, from_tail)?;
        }
        if !from_file.is_empty() {
            self.file.read_exact_at(offset, from_file)?;
        }
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        let Some(tail) = &mut self.tail else {
            return self.file.write_all_at(offset, src);
        };
        let at = offset.checked_sub(tail.start).ok_or(Errno::EIO)?;
        tail.write(at, src)
    }

    fn look_at_page(&mut self, offset: u64, check: u32, look: &mut LookAtPage<'_>) -> bool {
        match &self.tail {
            Some(tail) if offset >= tail.start => match tail.page_parts(offset - tail.start) {
                Some((records, slots)) => {
                    look(records, slots, true);
                    true
                }
                None => false,
            },
            _ => self.file.look_at_page(offset, check, look),
        }
    }

    fn flush(&mut self) -> Result<(), Errno> {
        match self.tail {
            Some(_) => Ok(()),
            None => self.file.flush(),
        }
    }

    fn discard(&mut self, offset: u64, length: usize) {
        if let Some(Tail { start, bytes: TailBytes::Kept(kept), .. }) = &mut self.tail
            && let Some(at) = offset.checked_sub(*start)
        {
            kept.discard(at, length);
        }
    }

    fn reserve(&mut self, offset: u64, length: usize) -> Result<(), Errno> {
        match &mut self.tail {
            Some(Tail { start, bytes: TailBytes::Kept(kept), .. }) => {
                kept.reserve(offset.checked_sub(*start).ok_or(Errno::EIO)?, length)
            }
            _ => Ok(()),
        }
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        match &mut self.tail {
            Some(Tail { start, length: end, bytes: TailBytes::Kept(kept) }) => {
                let length = length.checked_sub(*start).ok_or(Errno::EINVAL)?;
                if length < *end {
                    kept.discard(length, (*end - length) as usize);
                    *end = length;
                }
                Ok(())
            }
            Some(_) => Err(Errno::EOPNOTSUPP),
            None => self.file.truncate(length),
        }
    }
}
