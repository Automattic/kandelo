//! The order in which the frames of a stack were saved, innermost first.
//!
//! Each module of the program has a chain of its own frames, so a stack that
//! crosses modules needs this to put them together again. It is saved among
//! the records: parts of [`PART`] entries (module and function, 4 bytes each)
//! after a header of 24 bytes, and at the end a record that says how many
//! there are.

use wasm_posix_shared::abi;

use crate::records::{Kind, Records};
use crate::{Error, Program, ensure, u16_at, u32_at, u64_at};

const OWNER: u32 = abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENTS_OWNER;
const PART: u64 = abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_CAPACITY as u64;
const PART_HEADER: u64 = abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_HEADER_SIZE as u64;
const ENTRY: u64 = abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENT_SIZE as u64;
const PART_BYTES: u64 = PART_HEADER + PART * ENTRY;
const SUMMARY: usize = abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENTS_HEADER_SIZE as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub module: u32,
    pub function: u32,
}

/// While a stack is saved, `total` counts up; when it is read, `left` counts
/// down from there.
#[derive(Clone, Copy)]
pub struct Order {
    total: u64,
    left: u64,
    /// The contents of the part that is written or read, or 0.
    part: u64,
    number: u64,
}

impl Order {
    pub const fn new() -> Self {
        Self { total: 0, left: 0, part: 0, number: 0 }
    }

    /// Start to save a stack.
    pub fn create(&mut self, program: &mut impl Program, records: &mut Records) -> Result<(), Error> {
        *self = Self::new();
        self.open_part(program, records)
    }

    fn open_part(&mut self, program: &mut impl Program, records: &mut Records) -> Result<(), Error> {
        self.number = self.total / PART;
        self.part = records.reserve(program, Kind::OrderPart, 0, OWNER, PART_BYTES)?;
        Ok(())
    }

    /// Make sure that there is room for the next frame, and for the one after
    /// it.
    pub fn prepare(&mut self, program: &mut impl Program, records: &mut Records) -> Result<(), Error> {
        if self.part == 0 {
            // The memory for it was mapped before the last frame.
            self.open_part(program, records)?;
        }
        if self.total % PART == PART - 1 { records.prepare(program, PART_BYTES) } else { Ok(()) }
    }

    pub fn push(
        &mut self, program: &mut impl Program, records: &mut Records, entry: Entry,
    ) -> Result<(), Error> {
        ensure(self.part != 0, "a frame was saved outside a fork", entry.module.into(), 0)?;
        let mut bytes = [0; ENTRY as usize];
        bytes[..4].copy_from_slice(&entry.module.to_le_bytes());
        bytes[4..].copy_from_slice(&entry.function.to_le_bytes());
        program.write(self.part + PART_HEADER + self.total % PART * ENTRY, &bytes)?;
        self.total += 1;
        if self.total.is_multiple_of(PART) {
            self.close_part(program, records, PART)?;
        }
        Ok(())
    }

    fn close_part(&mut self, program: &mut impl Program, records: &mut Records, count: u64) -> Result<(), Error> {
        let part = core::mem::take(&mut self.part);
        let mut bytes = [0; PART_HEADER as usize];
        let sizes = [
            abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_VERSION,
            PART_HEADER as u16,
            ENTRY as u16,
        ];
        for (index, size) in sizes.into_iter().enumerate() {
            bytes[index * 2..][..2].copy_from_slice(&size.to_le_bytes());
        }
        bytes[8..16].copy_from_slice(&self.number.to_le_bytes());
        bytes[16..20].copy_from_slice(&(count as u32).to_le_bytes());
        program.write(part, &bytes)?;
        records.commit_with(program, part, PART_HEADER + count * ENTRY)
    }

    /// The whole stack is saved.
    pub fn finish(&mut self, program: &mut impl Program, records: &mut Records) -> Result<(), Error> {
        if self.part != 0 {
            match self.total % PART {
                0 => records.withdraw(),
                count => self.close_part(program, records, count)?,
            }
        }
        let mut bytes = [0; SUMMARY];
        bytes[..4].copy_from_slice(&abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENTS_MAGIC);
        let sizes = [
            abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENTS_VERSION,
            SUMMARY as u16,
            ENTRY as u16,
            PART_HEADER as u16,
        ];
        for (index, size) in sizes.into_iter().enumerate() {
            bytes[4 + index * 2..][..2].copy_from_slice(&size.to_le_bytes());
        }
        bytes[12..16].copy_from_slice(&(PART as u32).to_le_bytes());
        bytes[24..32].copy_from_slice(&self.total.div_ceil(PART).to_le_bytes());
        bytes[32..40].copy_from_slice(&self.total.to_le_bytes());
        records.append(program, Kind::Order, OWNER, &bytes)?;
        self.rewind();
        Ok(())
    }

    /// Read the order that another thread saved.
    pub fn open(&mut self, program: &impl Program, records: &mut Records) -> Result<(), Error> {
        let record = records.find(program, Kind::Order, 0, OWNER, 0)?;
        let mut bytes = [0; SUMMARY];
        ensure(record.bytes as usize == SUMMARY, "the order of a stack has an impossible size", record.at, record.bytes.into())?;
        program.read(record.at, &mut bytes)?;
        let (parts, total) = (u64_at(&bytes, 24), u64_at(&bytes, 32));
        let known = bytes[..4] == abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENTS_MAGIC
            && u16_at(&bytes, 4) == abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENTS_VERSION
            && usize::from(u16_at(&bytes, 6)) == SUMMARY
            && u64::from(u16_at(&bytes, 8)) == ENTRY
            && u64::from(u16_at(&bytes, 10)) == PART_HEADER
            && u64::from(u32_at(&bytes, 12)) == PART
            && bytes[16..24] == [0; 8]
            && parts == total.div_ceil(PART);
        ensure(known, "memory does not hold the order of a stack", record.at, total)?;
        *self = Self { total, ..Self::new() };
        self.rewind();
        Ok(())
    }

    /// Read from the outermost frame again.
    pub fn rewind(&mut self) {
        (self.left, self.part) = (self.total, 0);
    }

    /// The outermost frame that was not taken yet.
    pub fn next(&mut self, program: &impl Program, records: &mut Records) -> Result<Option<Entry>, Error> {
        let Some(at) = self.left.checked_sub(1) else { return Ok(None) };
        let number = at / PART;
        if self.part == 0 || self.number != number {
            (self.part, self.number) = (self.find_part(program, records, number)?, number);
        }
        let mut bytes = [0; ENTRY as usize];
        program.read(self.part + PART_HEADER + at % PART * ENTRY, &mut bytes)?;
        Ok(Some(Entry { module: u32_at(&bytes, 0), function: u32_at(&bytes, 4) }))
    }

    pub const fn is_read(&self) -> bool {
        self.left == 0
    }

    pub fn take(&mut self) {
        self.left = self.left.saturating_sub(1);
    }

    fn find_part(&self, program: &impl Program, records: &mut Records, number: u64) -> Result<u64, Error> {
        let ordinal = u32::try_from(number).unwrap_or(u32::MAX);
        let record = records.find(program, Kind::OrderPart, 0, OWNER, ordinal)?;
        let count = (self.total - number * PART).min(PART);
        let mut bytes = [0; PART_HEADER as usize];
        let sized = u64::from(record.bytes) == PART_HEADER + count * ENTRY;
        ensure(sized, "part of the order of a stack has an impossible size", record.at, record.bytes.into())?;
        program.read(record.at, &mut bytes)?;
        let known = u16_at(&bytes, 0) == abi::KANDELO_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_VERSION
            && u64::from(u16_at(&bytes, 2)) == PART_HEADER
            && u64::from(u16_at(&bytes, 4)) == ENTRY
            && u16_at(&bytes, 6) == 0
            && u64_at(&bytes, 8) == number
            && u64::from(u32_at(&bytes, 16)) == count
            && u32_at(&bytes, 20) == 0;
        ensure(known, "memory does not hold part of the order of a stack", record.at, number)?;
        Ok(record.at)
    }
}
