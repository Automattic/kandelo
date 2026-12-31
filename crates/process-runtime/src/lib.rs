//! `fork` on the side of one guest thread (`docs/fork-instrumentation.md`).
//!
//! An instrumented program saves its own stack: each function on it asks for
//! room, stores its locals there and returns to its caller. The program's
//! modules also save their globals and changed tables as records, and how each
//! reference to a function, an exception or an object is made again. This
//! crate hands out that room, remembers in which order the frames of several
//! modules were saved, and says what the host has to do next, in the parent and
//! in the child.
//!
//! It knows nothing of its host. [`Program`] is all it asks for: the bytes of
//! the program's memory, and mappings in it. What only an engine can do, such
//! as calling an export of the program, it returns as a [`Step`]:
//!
//! ```text
//! forks.begin(Operation::Capture)?;
//! let mut answer = 0;
//! loop {
//!     match forks.step(&mut program, answer)? {
//!         Step::Done => break,
//!         step => answer = perform(step),
//!     }
//! }
//! ```
//!
//! WHY steps and not callbacks: the exports a step calls save records through
//! this same [`Forks`], so it cannot be borrowed meanwhile.
//!
//! WHY no allocator: a host may keep a [`Forks`] in memory that never shrinks,
//! as the kernel's does. So whatever grows with the program (frames, their
//! order, records) is in the program's memory, and the size of a [`Forks`] is
//! fixed.
//!
//! What it reads there may have been changed by the program. It checks all it
//! uses, and reports what is wrong as an [`Error`]; nothing in memory makes it
//! panic. It does not check what only the program reads back, such as the
//! contents of a table's record.
#![no_std]

mod forks;
mod frames;
mod list;
mod order;
mod records;
mod references;
mod sequence;
mod tables;

pub use forks::{Forks, Frame, MODULES, Module, Phase};
pub use records::{Kind, Record, RecordCursor, release_records};
pub use references::{Make, Object, Reference, Source};
pub use sequence::{Export, Operation, References, Step};
pub use tables::{RANGES, TABLES};

use core::fmt;
use wasm_posix_shared::Errno;

pub(crate) const PAGE: u64 = 65536;
/// Frames and records begin at multiples of this.
pub(crate) const ALIGNMENT: u64 = 8;

/// The memory of the program that forks.
pub trait Program {
    fn read(&self, at: u64, into: &mut [u8]) -> Result<(), OutOfBounds>;
    /// Fails with an errno, usually `ENOMEM`, if the program may write there
    /// but there is no memory for it: the page was shared until written.
    fn write(&mut self, at: u64, from: &[u8]) -> Result<(), Error>;
    /// Map `bytes` of new, zeroed memory, a multiple of 64 KiB.
    fn map(&mut self, bytes: u64) -> Result<u64, Errno>;
    fn unmap(&mut self, at: u64, bytes: u64) -> Result<(), Errno>;
}

/// The program has no memory at this address, or may not use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfBounds(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The program's `fork` fails with this.
    Errno(Errno),
    /// The program cannot go on: its memory, its instrumentation or its host
    /// is wrong.
    Fault(Fault),
}

/// What is wrong, and two numbers that belong to it, mostly an address or a
/// module and what was found there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub what: &'static str,
    pub at: u64,
    pub found: u64,
}

pub(crate) const fn fault(what: &'static str, at: u64, found: u64) -> Error {
    Error::Fault(Fault { what, at, found })
}

pub(crate) fn ensure(holds: bool, what: &'static str, at: u64, found: u64) -> Result<(), Error> {
    if holds { Ok(()) } else { Err(fault(what, at, found)) }
}

impl From<OutOfBounds> for Error {
    fn from(OutOfBounds(at): OutOfBounds) -> Self {
        fault("fork reached memory the program does not have", at, 0)
    }
}

impl From<Errno> for Error {
    fn from(errno: Errno) -> Self {
        Self::Errno(errno)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Errno(errno) => write!(f, "errno {}", *errno as u32),
            Self::Fault(Fault { what, at, found }) => write!(f, "{what} ({at:#x}, {found:#x})"),
        }
    }
}

impl core::error::Error for Error {}

/// The size of a pointer in the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    W32,
    W64,
}

impl Width {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::W32 => 4,
            Self::W64 => 8,
        }
    }

    pub(crate) fn read(self, program: &impl Program, at: u64) -> Result<u64, Error> {
        let mut bytes = [0; 8];
        program.read(at, &mut bytes[..self.bytes() as usize])?;
        Ok(u64::from_le_bytes(bytes))
    }

    pub(crate) fn write(self, program: &mut impl Program, at: u64, value: u64) -> Result<(), Error> {
        Ok(program.write(at, &self.checked(value)?.to_le_bytes()[..self.bytes() as usize])?)
    }

    /// The pointer at `at` in `bytes`, which has been read.
    pub(crate) fn get(self, bytes: &[u8], at: u64) -> u64 {
        let at = at as usize;
        match self {
            Self::W32 => u32_at(bytes, at).into(),
            Self::W64 => u64_at(bytes, at),
        }
    }

    pub(crate) fn put(self, bytes: &mut [u8], at: u64, value: u64) {
        let size = self.bytes() as usize;
        bytes[at as usize..][..size].copy_from_slice(&value.to_le_bytes()[..size]);
    }

    fn checked(self, value: u64) -> Result<u64, Error> {
        let fits = matches!(self, Self::W64) || value <= u64::from(u32::MAX);
        ensure(fits, "an address does not fit the program's pointers", value, 0)?;
        Ok(value)
    }
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(crate) fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}

/// `at + bytes`, for a range that must not wrap around.
pub(crate) fn end(at: u64, bytes: u64) -> Result<u64, Error> {
    at.checked_add(bytes).ok_or(fault("a range wraps around the program's memory", at, bytes))
}

pub(crate) fn round_up(value: u64, to: u64) -> Result<u64, Error> {
    value.checked_next_multiple_of(to).ok_or(fault("a size is out of range", value, to))
}

/// Copy bytes of the program.
pub(crate) fn copy(program: &mut impl Program, from: u64, to: u64, bytes: u64) -> Result<(), Error> {
    let (mut buffer, mut done) = ([0; 128], 0);
    while done < bytes {
        let part = &mut buffer[..(bytes - done).min(128) as usize];
        program.read(end(from, done)?, part)?;
        program.write(end(to, done)?, part)?;
        done += part.len() as u64;
    }
    Ok(())
}

/// Map a chunk with room for `bytes`. Returns its address and size.
pub(crate) fn map(program: &mut impl Program, width: Width, bytes: u64) -> Result<(u64, u64), Error> {
    let size = round_up(bytes.max(1), PAGE)?;
    let at = program.map(size)?;
    if at == 0 || !at.is_multiple_of(PAGE) || width.checked(end(at, size)? - 1).is_err() {
        return Err(fault("the program's memory was mapped at an impossible address", at, size));
    }
    Ok((at, size))
}

pub(crate) fn unmap(program: &mut impl Program, at: u64, bytes: u64) -> Result<(), Error> {
    program.unmap(at, bytes).map_err(|errno| {
        fault("memory of a fork could not be unmapped", at, errno as u32 as u64)
    })
}
