//! The bytes of a regular file that lives in the kernel's memory, on `/` and
//! on the scratch mounts.

use alloc::vec::Vec;
use wasm_posix_shared::Errno;

use crate::kernel_memory::has_room_for;

/// A hole ends, and an extent of its own starts, at a multiple of this.
const BLOCK_BYTES: u64 = 4096;

/// How large writes make an extent.
///
/// WHY not one buffer for the whole file: a growing `Vec` doubles its
/// capacity, and needs the old and the new buffer at once while it moves. A
/// file could then take twice its size, and none could pass a quarter of the
/// kernel's memory, which is all the room this filesystem has.
const EXTENT_BYTES: u64 = 64 * 1024;

struct Extent {
    offset: u64,
    bytes: Vec<u8>,
}

impl Extent {
    fn end(&self) -> u64 {
        self.offset + self.bytes.len() as u64
    }
}

/// Give a file's buffer `capacity` bytes, if files may take that much more.
pub(crate) fn reserve(bytes: &mut Vec<u8>, capacity: usize) -> Result<(), Errno> {
    if !has_room_for(capacity.saturating_sub(bytes.capacity())) {
        return Err(Errno::ENOSPC);
    }
    bytes
        .try_reserve_exact(capacity - bytes.len())
        .map_err(|_| Errno::ENOSPC)
}

/// Extents are in order, do not overlap and end at or before `length`, which
/// can exceed addressable kernel memory. What no extent holds is a hole and
/// reads as zeros.
#[derive(Default)]
pub(crate) struct FileBytes {
    length: u64,
    extents: Vec<Extent>,
}

/// Take over a whole file's bytes without copying them.
impl TryFrom<Vec<u8>> for FileBytes {
    type Error = Errno;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Errno> {
        let length = bytes.len() as u64;
        let mut extents = Vec::new();
        if length != 0 {
            extents.try_reserve_exact(1).map_err(|_| Errno::ENOMEM)?;
            extents.push(Extent { offset: 0, bytes });
        }
        Ok(Self { length, extents })
    }
}

impl FileBytes {
    pub(crate) fn len(&self) -> u64 {
        self.length
    }

    /// The bytes that are in memory: all but the holes.
    pub(crate) fn stored(&self) -> u64 {
        self.extents
            .iter()
            .map(|extent| extent.bytes.len() as u64)
            .sum()
    }

    /// The first extent that ends after `offset`.
    fn extent_after(&self, offset: u64) -> usize {
        self.extents
            .partition_point(|extent| extent.end() <= offset)
    }

    pub(crate) fn read(&self, offset: u64, output: &mut [u8]) -> usize {
        let count = self.length.saturating_sub(offset).min(output.len() as u64) as usize;
        let mut filled = 0;
        for extent in &self.extents[self.extent_after(offset)..] {
            if filled == count {
                break;
            }
            let hole = (extent.offset.saturating_sub(offset) as usize).clamp(filled, count);
            output[filled..hole].fill(0);
            let from = (offset + hole as u64).saturating_sub(extent.offset) as usize;
            let stop = (hole + (extent.bytes.len() - from)).min(count);
            output[hole..stop].copy_from_slice(&extent.bytes[from..from + stop - hole]);
            filled = stop;
        }
        output[filled..count].fill(0);
        count
    }

    /// Write a nonempty slice after the caller has checked the resulting EOF.
    /// When there is no memory for all of it, the contents stay as they were.
    pub(crate) fn write(&mut self, offset: u64, input: &[u8]) -> Result<(), Errno> {
        let end = offset + input.len() as u64;
        if self.fill_holes(offset, end).is_err() {
            // Zeros in a former hole change nothing, but give back what is
            // behind the end of the file.
            self.cut(self.length);
            return Err(Errno::ENOSPC);
        }
        let mut written = 0;
        let first = self.extent_after(offset);
        for extent in &mut self.extents[first..] {
            if written == input.len() {
                break;
            }
            let from = (offset + written as u64 - extent.offset) as usize;
            let count = (extent.bytes.len() - from).min(input.len() - written);
            extent.bytes[from..from + count].copy_from_slice(&input[written..written + count]);
            written += count;
        }
        self.length = self.length.max(end);
        Ok(())
    }

    /// Put zeros in every hole between `start` and `end`.
    fn fill_holes(
        &mut self,
        start: u64,
        end: u64,
    ) -> Result<(), Errno> {
        let mut at = start;
        let mut index = self.extent_after(at);
        while at < end {
            let next = self
                .extents
                .get(index)
                .map_or(u64::MAX, |extent| extent.offset);
            if next <= at {
                at = self.extents[index].end();
                index += 1;
                continue;
            }
            let block = at - at % BLOCK_BYTES;
            let hole = end.min(next);
            // Continue the extent before the hole when it reaches this block.
            if let Some(last) = index.checked_sub(1).map(|before| &mut self.extents[before])
                && last.end() >= block
                && (last.bytes.len() as u64) < EXTENT_BYTES
            {
                let stop = hole.min(last.offset + EXTENT_BYTES);
                if stop > at {
                    let length = (stop - last.offset) as usize;
                    // Double it, as `Vec` does, but not past a whole extent.
                    let room = length.max((2 * last.bytes.capacity()).min(EXTENT_BYTES as usize));
                    reserve(&mut last.bytes, room)?;
                    last.bytes.resize(length, 0);
                    at = stop;
                    continue;
                }
            }
            let begin = index
                .checked_sub(1)
                .map_or(block, |before| self.extents[before].end().max(block));
            let stop = hole.min(begin + EXTENT_BYTES);
            let mut bytes = Vec::new();
            reserve(&mut bytes, (stop - begin) as usize)?;
            bytes.resize((stop - begin) as usize, 0);
            self.extents.try_reserve(1).map_err(|_| Errno::ENOSPC)?;
            self.extents.insert(
                index,
                Extent {
                    offset: begin,
                    bytes,
                },
            );
            at = stop;
            index += 1;
        }
        Ok(())
    }

    /// Drop the extents' bytes from `length` on.
    fn cut(&mut self, length: u64) {
        let keep = self
            .extents
            .partition_point(|extent| extent.offset < length);
        self.extents.truncate(keep);
        if let Some(last) = self.extents.last_mut().filter(|last| last.end() > length) {
            last.bytes.truncate((length - last.offset) as usize);
            last.bytes.shrink_to_fit();
        }
    }

    pub(crate) fn truncate(&mut self, length: u64) {
        self.cut(length);
        self.length = length;
    }

    /// Give back the room that the last extents were to grow into. For when
    /// the last descriptor closes.
    pub(crate) fn trim(&mut self) {
        if let Some(last) = self.extents.last_mut() {
            last.bytes.shrink_to_fit();
        }
        self.extents.shrink_to_fit();
    }

    /// The first position at or after `offset` that is not in a hole.
    pub(crate) fn next_data(&self, offset: u64) -> Option<u64> {
        self.extents
            .get(self.extent_after(offset))
            .map(|extent| extent.offset.max(offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl FileBytes {
        fn capacity(&self) -> usize {
            self.extents
                .iter()
                .map(|extent| extent.bytes.capacity())
                .sum()
        }

        fn check(&self, model: &[u8]) {
            assert_eq!(self.len(), model.len() as u64);
            let mut all = vec![0xaa; model.len() + 9];
            assert_eq!(self.read(0, &mut all), model.len());
            assert!(all[..model.len()] == *model, "contents differ");
            assert!(
                all[model.len()..].iter().all(|&byte| byte == 0xaa),
                "wrote past the end"
            );
            let mut end = 0;
            for extent in &self.extents {
                assert!(extent.offset >= end && !extent.bytes.is_empty());
                end = extent.end();
            }
            assert!(end <= self.len());
        }
    }

    #[test]
    fn any_order_of_writes_and_truncates_reads_like_one_buffer() {
        let mut seed = 0x9e37_79b9_u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        for round in 0..50 {
            let mut model = vec![round as u8; random(200_000) as usize];
            let mut file = FileBytes::try_from(model.clone()).unwrap();
            for step in 0..40 {
                let offset = random(400_000) as usize;
                match random(6) {
                    0 => {
                        file.truncate(offset as u64);
                        model.resize(offset, 0);
                    }
                    1 => file.trim(),
                    kind => {
                        let at = if kind == 2 { model.len() } else { offset };
                        let limit = if kind == 3 { 300_000 } else { 5_000 };
                        let input = vec![step as u8 + 1; random(limit) as usize + 1];
                        file.write(at as u64, &input).unwrap();
                        model.resize(model.len().max(at + input.len()), 0);
                        model[at..at + input.len()].copy_from_slice(&input);
                    }
                }
                file.check(&model);
                let from = random(400_000) as usize;
                let mut part = vec![7; random(9_000) as usize];
                let count = file.read(from as u64, &mut part);
                assert_eq!(count, model.len().saturating_sub(from).min(part.len()));
                assert!(count == 0 || part[..count] == model[from..from + count]);
            }
        }
    }

    #[test]
    fn an_appended_file_takes_little_more_than_its_size() {
        let mut file = FileBytes::default();
        for chunk in 0..1000 {
            file.write(chunk * 10_000, &[1; 10_000]).unwrap();
        }
        assert!(file.capacity() <= 10_000_000 + EXTENT_BYTES as usize);
        file.trim();
        assert_eq!(file.capacity(), 10_000_000);
    }

    #[test]
    fn a_write_without_room_changes_nothing() {
        let mut file = FileBytes::default();
        file.write(0, &[1; 100_000]).unwrap();
        file.trim();
        let stored = file.stored();
        crate::kernel_memory::with_test_room(50_000, || {
            assert_eq!(file.write(90_000, &[2; 100_000]), Err(Errno::ENOSPC));
            assert_eq!(file.stored(), stored);
            // What the file has already can still change.
            file.write(0, &[3; 100_000]).unwrap();
        });
        file.check(&[3; 100_000]);
    }

    #[test]
    fn a_buffer_is_taken_over_and_not_grown() {
        let mut bytes = vec![5; 1_000_001];
        bytes.shrink_to_fit();
        let place = bytes.as_ptr();
        let mut file = FileBytes::try_from(bytes).unwrap();
        file.write(1_000_001, &[6; 10]).unwrap();
        assert_eq!(file.extents[0].bytes.as_ptr(), place);
        assert_eq!(file.extents[0].bytes.len(), 1_000_001);
        assert_eq!(file.len(), 1_000_011);
    }

    #[test]
    fn holes_take_no_memory() {
        let mut file = FileBytes::default();
        file.write(1 << 40, b"end").unwrap();
        file.write(10_000, b"middle").unwrap();
        assert!(file.capacity() < 3 * BLOCK_BYTES as usize);
        assert_eq!(file.next_data(0), Some(8192));
        assert_eq!(file.next_data(9_000), Some(9_000));
        assert_eq!(file.next_data(20_000), Some(1 << 40));
        assert_eq!(file.next_data((1 << 40) + 3), None);
        file.truncate(1 << 41);
        let mut tail = [9; 4];
        assert_eq!(file.read((1 << 40) + 1, &mut tail), 4);
        assert_eq!(&tail, b"nd\0\0");
    }

    #[test]
    fn bytes_written_backwards_share_blocks() {
        let mut file = FileBytes::default();
        for at in (0..20_000).rev() {
            file.write(at, &[at as u8]).unwrap();
        }
        assert!(file.extents.len() <= 5);
        file.check(&(0..20_000).map(|at| at as u8).collect::<Vec<_>>());
    }
}
