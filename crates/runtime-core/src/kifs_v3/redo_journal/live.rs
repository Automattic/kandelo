//! A mounted volume whose edits a redo journal records.
//!
//! New pages and blocks stay in memory, in a tail that starts where the
//! committed volume ends. Sync writes only the journal. When either is full,
//! [`KifsNamespace::checkpoint`] writes the tail into the volume and starts the
//! journal over.
use super::{RedoJournal, root_identity};
use crate::IoBuffer;
use crate::filesystem_tree::{CHILD_BYTES, PAGE_BYTES, Page, PageRef};
use crate::kifs_v3::{
    AppendWindow, BLOCK_BYTES, BLOCK_UNITS, CHECKPOINT_APPEND_WINDOW_BYTES, KifsNamespace, KifsVolume,
    LIVE_BLOCK_DIGEST, append, checksum, offset, page_cache::PageCache,
};
use crate::positioned_storage::PositionedStorage;
use alloc::boxed::Box;
use wasm_posix_shared::Errno;

const LIVE_TAIL_LIMIT: usize = 8 * 1024 * 1024;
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
    length: usize,
    pieces: IoBuffer<IoBuffer<u8>>,
}

impl Tail {
    fn at(end: u64) -> Self {
        // The end was checked when the volume reached it.
        let start = offset(end).expect("a valid volume end");
        Self { start, length: 0, pieces: IoBuffer::new() }
    }

    fn read(&self, at: usize, dst: &mut [u8]) -> Result<(), Errno> {
        at.checked_add(dst.len()).filter(|&end| end <= self.length).ok_or(Errno::EIO)?;
        let mut read = 0;
        while read < dst.len() {
            let (piece, within) = ((at + read) / PIECE_BYTES, (at + read) % PIECE_BYTES);
            let count = (PIECE_BYTES - within).min(dst.len() - read);
            dst[read..read + count].copy_from_slice(&self.pieces[piece][within..within + count]);
            read += count;
        }
        Ok(())
    }

    /// EAGAIN when the tail is full: a checkpoint empties it. A write that
    /// memory has no room for changes nothing.
    fn write(&mut self, at: usize, src: &[u8]) -> Result<(), Errno> {
        if at > self.length {
            return Err(Errno::EIO);
        }
        let end = at.checked_add(src.len()).filter(|&end| end <= LIVE_TAIL_LIMIT).ok_or(Errno::EAGAIN)?;
        while self.pieces.len() * PIECE_BYTES < end {
            self.pieces.try_push(IoBuffer::try_filled(PIECE_BYTES, 0)?)?;
        }
        let mut written = 0;
        while written < src.len() {
            let (piece, within) = ((at + written) / PIECE_BYTES, (at + written) % PIECE_BYTES);
            let count = (PIECE_BYTES - within).min(src.len() - written);
            self.pieces[piece][within..within + count].copy_from_slice(&src[written..written + count]);
            written += count;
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
    let mut namespace = KifsNamespace::open(volume)?;
    namespace.enable_lookup_cache();
    namespace.enable_group_commit();
    Ok((namespace, binding))
}

impl KifsNamespace<MountStorage> {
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
        let mut cache = PageCache::new();
        cache.inherit_budget(&self.cache);
        self.cache = cache;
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
                tail.read(((from - start) as usize) * PAGE_BYTES, &mut bytes).expect("copied above");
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
        self.tail.read((offset(reference.number)? - self.tail.start) as usize, bytes)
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
        if checksum::digest(&copy) != reference.digest {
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
        if reference.digest != LIVE_BLOCK_DIGEST {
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
            Some(tail) => Ok(tail.start + tail.length as u64),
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
            tail.read((offset + in_file as u64 - tail.start) as usize, from_tail)?;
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
        tail.write(usize::try_from(at).map_err(|_| Errno::EAGAIN)?, src)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        match self.tail {
            Some(_) => Ok(()),
            None => self.file.flush(),
        }
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        match self.tail {
            Some(_) => Err(Errno::EOPNOTSUPP),
            None => self.file.truncate(length),
        }
    }
}
