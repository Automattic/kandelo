use alloc::vec::Vec;
use wasm_posix_shared::Errno;

const BLOCK_BYTES: u64 = 4096;

struct Block {
    number: u64,
    bytes: Vec<u8>,
}

/// A scratch file's logical length can exceed addressable kernel memory.
/// Only the blocks a write touches need to be resident.
#[derive(Default)]
pub(super) struct FileBytes {
    length: u64,
    blocks: Vec<Block>,
}

impl FileBytes {
    pub(super) fn len(&self) -> u64 {
        self.length
    }

    pub(super) fn read(&self, offset: u64, output: &mut [u8]) -> usize {
        let count = self.length.saturating_sub(offset).min(output.len() as u64) as usize;
        if count == 0 {
            return 0;
        }
        output[..count].fill(0);
        let end = offset + count as u64;
        let first = self.blocks.partition_point(|block| block.number < offset / BLOCK_BYTES);
        for block in &self.blocks[first..] {
            let block_start = block.number * BLOCK_BYTES;
            if block_start >= end {
                break;
            }
            let start = block_start.max(offset);
            let stop = (block_start + block.bytes.len() as u64).min(end);
            if start < stop {
                output[(start - offset) as usize..(stop - offset) as usize]
                    .copy_from_slice(&block.bytes[(start - block_start) as usize..(stop - block_start) as usize]);
            }
        }
        count
    }

    /// Write a nonempty slice after the caller has checked the resulting EOF.
    pub(super) fn write(&mut self, offset: u64, input: &[u8]) -> Result<(), Errno> {
        let end = offset + input.len() as u64;
        let first = offset / BLOCK_BYTES;
        let last = (end - 1) / BLOCK_BYTES;
        let before = self.blocks.partition_point(|block| block.number < first);
        let after = self.blocks.partition_point(|block| block.number <= last);
        let missing = (last - first + 1) as usize - (after - before);
        self.blocks.try_reserve(missing).map_err(|_| Errno::ENOSPC)?;
        let mut new_blocks = Vec::new();
        new_blocks.try_reserve_exact(missing).map_err(|_| Errno::ENOSPC)?;

        // Reserve everything before changing existing bytes or publishing EOF.
        // Allocation failure leaves the contents intact.
        let mut existing = self.blocks[before..after].iter_mut().peekable();
        for number in first..=last {
            let needed = (end - number * BLOCK_BYTES).min(BLOCK_BYTES) as usize;
            if let Some(block) = existing.next_if(|block| block.number == number) {
                block.bytes.try_reserve(needed.saturating_sub(block.bytes.len())).map_err(|_| Errno::ENOSPC)?;
            } else {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(needed).map_err(|_| Errno::ENOSPC)?;
                new_blocks.push(Block { number, bytes });
            }
        }
        for block in new_blocks {
            let index = self.blocks.partition_point(|current| current.number < block.number);
            self.blocks.insert(index, block);
        }

        let mut remaining = input;
        for block in &mut self.blocks[before..after + missing] {
            let start = offset.saturating_sub(block.number * BLOCK_BYTES) as usize;
            let count = remaining.len().min(BLOCK_BYTES as usize - start);
            let stop = start + count;
            if block.bytes.len() < stop {
                block.bytes.resize(stop, 0);
            }
            block.bytes[start..stop].copy_from_slice(&remaining[..count]);
            remaining = &remaining[count..];
        }
        self.length = self.length.max(end);
        Ok(())
    }

    pub(super) fn truncate(&mut self, length: u64) {
        if length < self.length {
            let tail = length / BLOCK_BYTES;
            let tail_bytes = (length % BLOCK_BYTES) as usize;
            let keep = self.blocks.partition_point(|block| block.number < tail ||
                (block.number == tail && tail_bytes != 0));
            self.blocks.truncate(keep);
            if let Some(block) = self.blocks.last_mut().filter(|block| block.number == tail) {
                block.bytes.truncate(tail_bytes);
            }
        }
        self.length = length;
    }
}
