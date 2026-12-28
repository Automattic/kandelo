//! File edits retained over the journaled KIFS tree.

use super::{BLOCK_BYTES, DEFERRED_FILE, InodeRecord, KifsNamespace, Timestamp, reject_deferred};
use crate::IoBuffer;
use crate::kifs_v3::{Key, KifsVolumeBuilder, Usage, redo_journal::Mutation};
use crate::positioned_storage::PositionedStorage;
use core::mem::{align_of, size_of};
use core::ops::Range;
use wasm_posix_shared::Errno;
use wasm_posix_shared::mode::{S_IFMT, S_IFREG};

pub(in crate::kifs_v3) const RANGE_BYTES: usize = 128;
const RANGE_BUDGET: usize = 128 * 1024;
// 2026-12-01: Preserve the earlier reader's admission count. Compact
// offsets leave room for the window start without admitting more inodes.
const ORIGINAL_RANGE_BYTES: usize = (2 * size_of::<u64>() + size_of::<InodeRecord>()
    + 2 * size_of::<usize>() + RANGE_BYTES + size_of::<bool>()).next_multiple_of(align_of::<u64>());
const RANGE_SLOTS: usize = RANGE_BUDGET / ORIGINAL_RANGE_BYTES;
const _: () = assert!(size_of::<BufferedRange>() <= ORIGINAL_RANGE_BYTES);
const _: () = assert!(BLOCK_BYTES <= u16::MAX as usize);

#[derive(Default)]
pub(in crate::kifs_v3) struct WriteBuffer {
    previous: Option<(u64, u64)>,
    dirty: Option<BufferedBlock>,
    ranges: IoBuffer<BufferedRange>,
    reserved_blocks: usize,
}

struct BufferedBlock {
    inode: u64,
    start: u64,
    record: InodeRecord,
    bytes: IoBuffer<u8>,
    changed: Range<usize>,
}

pub(in crate::kifs_v3) struct BufferedRange {
    inode: u64,
    start: u64,
    record: InodeRecord,
    window_start: u16,
    first: u16,
    end: u16,
    bytes: [u8; RANGE_BYTES],
    new_block: bool,
}

impl BufferedRange {
    pub(in crate::kifs_v3) fn location(&self) -> (u64, u64) {
        (self.inode, self.start / BLOCK_BYTES as u64)
    }

    fn offset(&self) -> u64 {
        self.start + self.first as u64
    }

    fn contents(&self) -> &[u8] {
        &self.bytes[(self.first - self.window_start) as usize..(self.end - self.window_start) as usize]
    }

    fn extend(
        &mut self,
        first: usize,
        input: &[u8],
        time: Timestamp,
        load_block: impl FnOnce(&mut [u8; BLOCK_BYTES]) -> Result<(), Errno>,
    ) -> Result<bool, Errno> {
        let write_end = first + input.len();
        let disjoint = first > self.end as usize || write_end < self.first as usize;
        let from = first.min(self.first as usize);
        let end = write_end.max(self.end as usize);
        if end - from > RANGE_BYTES {
            return Ok(false);
        }
        let mut window_start = self.window_start as usize;
        if from < window_start || end > window_start + RANGE_BYTES {
            if disjoint && !self.new_block {
                return Ok(false);
            }
            window_start = from.min(BLOCK_BYTES - RANGE_BYTES);
            let mut window = [0; RANGE_BYTES];
            if !self.new_block {
                let mut base = [0; BLOCK_BYTES];
                load_block(&mut base)?;
                window.copy_from_slice(&base[window_start..window_start + RANGE_BYTES]);
            }
            let old = self.first as usize - window_start..self.end as usize - window_start;
            window[old].copy_from_slice(self.contents());
            self.bytes = window;
            self.window_start = window_start as u16;
        }
        // 2026-12-01: Retain verified base bytes between edits so disjoint
        // writes in one window can share a range without replacing the block.
        let at = first - window_start;
        self.bytes[at..at + input.len()].copy_from_slice(input);
        self.first = from as u16;
        self.end = end as u16;
        self.record.size = self.record.size.max(self.start + end as u64);
        self.record.clear_setid_on_modify();
        self.record.modified = time;
        self.record.changed = time;
        Ok(true)
    }

    pub(in crate::kifs_v3) fn overlay_existing(&self, block: &mut [u8; BLOCK_BYTES]) -> Result<(), Errno> {
        if self.new_block {
            return Err(Errno::EIO);
        }
        block[self.first as usize..self.end as usize].copy_from_slice(self.contents());
        Ok(())
    }

    pub(in crate::kifs_v3) fn checkpoint_new(
        &self,
        builder: &mut KifsVolumeBuilder<impl PositionedStorage>,
        page: &mut [u8; BLOCK_BYTES],
    ) -> Result<(), Errno> {
        if !self.new_block {
            return Err(Errno::EIO);
        }
        page.fill(0);
        page[self.first as usize..self.end as usize].copy_from_slice(self.contents());
        let (inode, number) = self.location();
        builder.push_block(inode, number, page)
    }
}

fn copy_changed(start: u64, bytes: &[u8], offset: u64, output: &mut [u8]) {
    let first = start.max(offset);
    let end = (start + bytes.len() as u64).min(offset + output.len() as u64);
    if first < end {
        let dst = (first - offset) as usize..(end - offset) as usize;
        let src = (first - start) as usize..(end - start) as usize;
        output[dst].copy_from_slice(&bytes[src]);
    }
}

impl WriteBuffer {
    fn find_range(&self, inode: u64) -> Result<usize, usize> {
        self.ranges.binary_search_by_key(&inode, |block| block.inode)
    }

    pub(super) fn detach_range(&mut self, inode: u64) -> Option<(usize, BufferedRange)> {
        let index = self.find_range(inode).ok()?;
        let range = self.ranges.remove(index);
        self.reserved_blocks -= usize::from(range.new_block);
        Some((index, range))
    }

    pub(super) fn restore_range(&mut self, detached: Option<(usize, BufferedRange)>) {
        if let Some((index, range)) = detached {
            self.reserved_blocks += usize::from(range.new_block);
            self.ranges.insert(index, range);
        }
    }

    pub(super) fn update_range_metadata(&mut self, inode: u64, links: Option<u32>, changed: Timestamp) {
        if let Ok(index) = self.find_range(inode) {
            let record = &mut self.ranges[index].record;
            if let Some(links) = links {
                record.links = links;
            }
            record.changed = changed;
        }
    }

    pub(in crate::kifs_v3) fn ranges(&self) -> &[BufferedRange] {
        &self.ranges
    }

    pub(super) fn reserved_blocks(&self) -> usize {
        self.reserved_blocks
    }

    pub(in crate::kifs_v3) fn usage(&self, base: Usage) -> Usage {
        base.with_buffered_blocks(self.reserved_blocks)
    }

    pub(in crate::kifs_v3) fn inode(&self, inode: u64) -> Option<InodeRecord> {
        self.dirty
            .as_ref()
            .filter(|block| block.inode == inode)
            .map(|block| block.record)
            .or_else(|| self.find_range(inode).ok().map(|index| self.ranges[index].record))
    }

    pub(super) fn has_reserved_block(&self, inode: u64, number: u64) -> bool {
        self.find_range(inode).ok().is_some_and(|index| {
            let range = &self.ranges[index];
            range.new_block && range.location().1 == number
        })
    }

    pub(super) fn read(&self, inode: u64, offset: u64, output: &mut [u8]) {
        if let Some(block) = self.dirty.as_ref().filter(|block| block.inode == inode) {
            copy_changed(block.start + block.changed.start as u64, &block.bytes[block.changed.clone()], offset, output);
        } else if let Ok(index) = self.find_range(inode) {
            let block = &self.ranges[index];
            copy_changed(block.offset(), block.contents(), offset, output);
        }
    }

    /// Returns whether it changed the block.
    pub(in crate::kifs_v3) fn overlay_block(&self, inode: u64, number: u64, output: &mut [u8]) -> bool {
        let block = self.dirty.as_ref().filter(|block| {
            block.inode == inode && block.start / BLOCK_BYTES as u64 == number
        });
        if let Some(block) = block {
            output[block.changed.clone()].copy_from_slice(&block.bytes[block.changed.clone()]);
        }
        block.is_some()
    }
}

impl<S: PositionedStorage> KifsNamespace<S> {
    pub(in crate::kifs_v3) fn journal_gap(
        &self, inode: u64, offset: u64, length: usize,
    ) -> Option<(u64, &[u8])> {
        let range = &self.write_buffer.ranges[self.write_buffer.find_range(inode).ok()?];
        if range.new_block {
            return None;
        }
        let first = usize::try_from(offset.checked_sub(range.start)?).ok()?;
        let end = first.checked_add(length)?;
        let window = range.window_start as usize;
        if first < window || end > window + RANGE_BYTES {
            return None;
        }
        let cached_first = range.first as usize;
        let cached_end = range.end as usize;
        // 2026-12-01: A disjoint edit can extend the verified live span.
        // Store the intervening bytes with that edit so an earlier reader
        // can replay it as a contiguous extension across separate syncs.
        if first > cached_end {
            Some((range.start + cached_end as u64, &range.bytes[cached_end - window..first - window]))
        } else if end < cached_first {
            Some((offset, &range.bytes[end - window..cached_first - window]))
        } else {
            None
        }
    }

    pub(crate) fn write_journaled(
        &mut self,
        inode: u64,
        offset: u64,
        input: &[u8],
        time: Timestamp,
    ) -> Result<(), Errno> {
        let end = offset
            .checked_add(input.len() as u64)
            .filter(|end| *end <= i64::MAX as u64)
            .ok_or(Errno::EFBIG)?;
        let start = offset / BLOCK_BYTES as u64 * BLOCK_BYTES as u64;
        let one_block = !input.is_empty() && end - start <= BLOCK_BYTES as u64;
        let previous = self.write_buffer.previous;

        if one_block && input.len() <= RANGE_BYTES
            && previous.is_none_or(|(owner, _)| owner != inode)
            && self.try_buffer_range(inode, start, offset, input, time)?
        {
            return Ok(());
        }

        // 2026-11-30: A second write into an already allocated block can
        // update the live bytes and inode without rebuilding or hashing the
        // tree. The first write still admits the allocation and validates
        // the file. The journal independently owns the durable byte ranges.
        if one_block && previous == Some((inode, start)) {
            let revision = self
                .volume
                .revision
                .checked_add(1)
                .ok_or(Errno::EOVERFLOW)?;
            if self.write_buffer.dirty.is_none() {
                if let Ok(mut bytes) = IoBuffer::try_filled(BLOCK_BYTES, 0) {
                    let record = self.inode(inode)?.ok_or(Errno::EIO)?;
                    let block = (&mut *bytes).try_into().unwrap();
                    if !self
                        .volume
                        .read_block(inode, start / BLOCK_BYTES as u64, block)?
                    {
                        return Err(Errno::EIO);
                    }
                    self.write_buffer.dirty = Some(BufferedBlock {
                        inode,
                        start,
                        record,
                        bytes,
                        changed: (offset - start) as usize..(offset - start) as usize,
                    });
                }
            }
            if let Some(block) = &mut self.write_buffer.dirty {
                let first = (offset - start) as usize;
                let last = (end - start) as usize;
                let old_end = block.record.size.max(start);
                if offset > old_end {
                    let gap = (old_end - start) as usize;
                    block.bytes[gap..first].fill(0);
                    block.changed.start = block.changed.start.min(gap);
                }
                block.bytes[first..last].copy_from_slice(input);
                block.changed.start = block.changed.start.min(first);
                block.changed.end = block.changed.end.max(last);
                block.record.size = block.record.size.max(end);
                block.record.clear_setid_on_modify();
                block.record.modified = time;
                block.record.changed = time;
                let mut changes = super::super::stat_invalidation::Changes::default();
                changes.block_run(inode, None);
                self.volume.stat_generations.commit(changes, revision);
                self.volume.revision = revision;
                return Ok(());
            }
        }

        self.materialize_recent_write()?;
        self.materialize_range(inode)?;
        self.write_file(inode, offset, input, time)?;
        self.write_buffer.previous = one_block.then_some((inode, start));
        Ok(())
    }

    fn materialize_recent_write(&mut self) -> Result<(), Errno> {
        if let Some(block) = self.write_buffer.dirty.take() {
            if let Err(error) = self.write_file(
                block.inode,
                block.start + block.changed.start as u64,
                &block.bytes[block.changed.clone()],
                block.record.modified,
            ) {
                self.write_buffer.dirty = Some(block);
                return Err(error);
            }
        }
        self.write_buffer.previous = None;
        Ok(())
    }

    fn materialize_range(&mut self, inode: u64) -> Result<(), Errno> {
        let Some(detached) = self.write_buffer.detach_range(inode) else { return Ok(()); };
        let block = &detached.1;
        if let Err(error) = self.write_file_with_times(
            inode, block.offset(), block.contents(), block.record.modified, block.record.changed,
        ) {
            self.write_buffer.restore_range(Some(detached));
            return Err(error);
        }
        Ok(())
    }

    /// Move every edit held here into the tree.
    pub(in crate::kifs_v3) fn materialize_buffered(&mut self) -> Result<(), Errno> {
        self.materialize_recent_write()?;
        while let Some(range) = self.write_buffer.ranges.last() {
            self.materialize_range(range.inode)?;
        }
        Ok(())
    }

    fn materialize_recent_inode(&mut self, inode: u64) -> Result<(), Errno> {
        if self.write_buffer.previous.is_some_and(|(owner, _)| owner == inode) {
            self.materialize_recent_write()?;
        }
        Ok(())
    }

    fn materialize_buffered_inode(&mut self, inode: u64) -> Result<(), Errno> {
        self.materialize_recent_inode(inode)?;
        self.materialize_range(inode)
    }

    pub(crate) fn prepare_journal_metadata(&mut self, mutation: Mutation<'_>) -> Result<(), Errno> {
        match mutation {
            Mutation::SetInode { inode, .. } | Mutation::Truncate { inode, .. } => {
                self.materialize_buffered_inode(inode)
            }
            Mutation::Link { inode, .. } | Mutation::Reclaim { inode } => {
                self.materialize_recent_inode(inode)
            }
            Mutation::Rename { from, to, .. } | Mutation::ReplaceName { from, to, .. } => {
                if self.write_buffer.previous.is_some() || !self.write_buffer.ranges.is_empty() {
                    if let Some((inode, _)) = self.lookup(from.0, from.1)? {
                        self.materialize_recent_inode(inode)?;
                    }
                    if let Some((inode, _)) = self.lookup(to.0, to.1)? {
                        self.materialize_buffered_inode(inode)?;
                    }
                }
                Ok(())
            }
            // Creation only changes the parent and new inode. Removal
            // handles its target after checking links and open pins.
            _ => Ok(()),
        }
    }

    pub(crate) fn remove_journaled_name(
        &mut self,
        parent: u64,
        name: &[u8],
        directory: bool,
        pinned: bool,
        time: Timestamp,
    ) -> Result<(u64, u32), Errno> {
        if self.write_buffer.previous.is_none() && self.write_buffer.ranges.is_empty() {
            return self.remove_name_with_pin(parent, name, directory, time, |_| pinned);
        }
        let (inode, record) = self.lookup(parent, name)?.ok_or(Errno::ENOENT)?;
        self.materialize_recent_inode(inode)?;
        if !directory && !pinned && record.links == 1 {
            // 2026-11-30: The final unlink need not build a block it
            // will discard. Restore its credit and bytes if unlink fails.
            let detached = self.write_buffer.detach_range(inode);
            let result = self.remove_name_with_pin(parent, name, directory, time, |_| false);
            if result.is_err() {
                self.write_buffer.restore_range(detached);
            }
            return result;
        }
        let (number, links) = self.remove_name_with_pin(parent, name, directory, time, |_| pinned)?;
        self.write_buffer.update_range_metadata(number, Some(links), time);
        Ok((number, links))
    }

    fn try_buffer_range(
        &mut self,
        inode: u64,
        start: u64,
        offset: u64,
        input: &[u8],
        time: Timestamp,
    ) -> Result<bool, Errno> {
        let revision = self.volume.revision.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        let first = (offset - start) as usize;
        match self.write_buffer.find_range(inode) {
            Ok(index) => {
                let block = &mut self.write_buffer.ranges[index];
                if block.start != start || !block.extend(first, input, time, |base| {
                    if self.volume.read_block(inode, start / BLOCK_BYTES as u64, base)? {
                        Ok(())
                    } else {
                        Err(Errno::EIO)
                    }
                })? {
                    return Ok(false);
                }
            }
            Err(index) => {
                if self.write_buffer.ranges.len() == RANGE_SLOTS {
                    return Ok(false);
                }
                let mut record = self.inode(inode)?.ok_or(Errno::ENOENT)?;
                if record.mode & S_IFMT != S_IFREG {
                    return Ok(false);
                }
                let new_block = record.size == 0;
                if !new_block && start >= record.size {
                    return Ok(false);
                }
                reject_deferred(Errno::EROFS, self.volume.lookup(
                    Key::Attribute { inode, kind: DEFERRED_FILE, chunk: 0 }, &mut [],
                ))?;
                // 2026-12-01: Start with an aligned window when the write
                // fits. Later edits can extend left or right using bytes
                // verified by the first read, without another block fetch.
                let aligned = first / RANGE_BYTES * RANGE_BYTES;
                let window_start = if first + input.len() <= aligned + RANGE_BYTES {
                    aligned
                } else {
                    first.min(BLOCK_BYTES - RANGE_BYTES)
                };
                let mut bytes = [0; RANGE_BYTES];
                if new_block {
                    let usage = self.volume.usage()
                        .with_buffered_blocks(self.write_buffer.reserved_blocks + 1);
                    if usage.allocated_blocks() > usage.capacity_blocks {
                        return Err(Errno::ENOSPC);
                    }
                } else {
                    // 2026-11-30: Verify the allocated block before
                    // retaining only its edits. The tree keeps the original
                    // bytes and allocation. Reads and checkpointing merge
                    // this range without replacing the live tree page.
                    let mut base = [0; BLOCK_BYTES];
                    if !self.volume.read_block(inode, start / BLOCK_BYTES as u64, &mut base)? {
                        return Ok(false);
                    }
                    // A range covers only a part of the block. Bytes that an
                    // image left after the end need the write that clears it.
                    let end = (record.size - start).min(BLOCK_BYTES as u64) as usize;
                    if base[end..].iter().any(|byte| *byte != 0) {
                        return Ok(false);
                    }
                    bytes.copy_from_slice(&base[window_start..window_start + RANGE_BYTES]);
                }
                let entries = &mut self.write_buffer.ranges;
                if entries.capacity() == entries.len() {
                    let capacity = (2 * entries.len()).clamp(4, RANGE_SLOTS);
                    match entries.try_reserve_exact(capacity - entries.len()) {
                        Ok(()) => {}
                        Err(Errno::ENOMEM) => return Ok(false),
                        Err(error) => return Err(error),
                    }
                }
                record.data_blocks += u64::from(new_block);
                record.size = record.size.max(offset + input.len() as u64);
                record.clear_setid_on_modify();
                record.modified = time;
                record.changed = time;
                let at = first - window_start;
                bytes[at..at + input.len()].copy_from_slice(input);
                entries.insert(index, BufferedRange {
                    inode, start, record, window_start: window_start as u16,
                    first: first as u16, end: (first + input.len()) as u16, bytes, new_block,
                });
                self.write_buffer.reserved_blocks += usize::from(new_block);
            }
        }
        let mut changes = super::super::stat_invalidation::Changes::default();
        changes.block_run(inode, None);
        self.volume.stat_generations.commit(changes, revision);
        self.volume.revision = revision;
        Ok(true)
    }
}
