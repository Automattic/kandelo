//! The saved frames of one module: a chain of nodes in chunks of the
//! program's memory, each a mapping of its own.
//!
//! A chunk begins with this header, where P is the size of a pointer:
//!
//! | At | |
//! |---|---|
//! | 0 | `KFCH`, version (2 bytes), 0 (2 bytes) |
//! | 8 | address of the first chunk |
//! | 8 + P | of the previous chunk, or 0 |
//! | 8 + 2P | of the next chunk, or 0 |
//! | 8 + 3P | size of the chunk |
//! | 8 + 4P | bytes in use, this header included |
//! | 8 + 5P | in the first chunk: the last node, which is the outermost frame |
//!
//! In the first chunk the module's prefix follows, where it saves its globals.
//! Its second pointer is the address of the first record, so a child finds
//! everything from the prefix of one module.
//!
//! A node is a header (`KFCN`, version, state, address of the node saved
//! before it, size of the frame, size of the node) and the frame, which begins
//! with the number of its function and that of the call it stopped at.

use wasm_posix_shared::abi;

use crate::{ALIGNMENT, Error, PAGE, Program, Width, end, ensure, map, round_up, u16_at, u32_at, unmap};

const CHUNK_MAGIC: &[u8; 4] = b"KFCH";
const NODE_MAGIC: &[u8; 4] = b"KFCN";
const VERSION: u16 = abi::KANDELO_FORK_LINKED_FRAME_FORMAT_VERSION;
const RESERVED: u16 = 1;
const COMMITTED: u16 = 2;
const LARGEST_CHUNK_HEADER: usize = 56;
const LARGEST_NODE_HEADER: usize = 32;

const NEXT: u64 = 2;
const USED: u64 = 4;
const LAST: u64 = 5;

pub(crate) const fn chunk_header(width: Width) -> u64 {
    match abi::kandelo_fork_linked_chunk_header_size(width.bytes() as u8) {
        Some(size) => size as u64,
        None => panic!("no such pointer"),
    }
}

pub(crate) const fn node_header(width: Width) -> u64 {
    match abi::kandelo_fork_linked_node_header_size(width.bytes() as u8) {
        Some(size) => size as u64,
        None => panic!("no such pointer"),
    }
}

const fn field(width: Width, index: u64) -> u64 {
    8 + index * width.bytes()
}

/// How much of a chunk a frame of `bytes` takes.
pub(crate) fn node_size(width: Width, bytes: u64) -> Result<u64, Error> {
    round_up(end(bytes, node_header(width))?, ALIGNMENT)
}

/// A chunk as its header describes it.
#[derive(Clone, Copy)]
struct Chunk {
    at: u64,
    previous: u64,
    next: u64,
    size: u64,
    used: u64,
    last: u64,
}

impl Chunk {
    fn read(program: &impl Program, width: Width, root: u64, at: u64) -> Result<Self, Error> {
        ensure(at != 0 && at.is_multiple_of(PAGE), "a saved stack is at an impossible address", at, root)?;
        let mut bytes = [0; LARGEST_CHUNK_HEADER];
        let bytes = &mut bytes[..chunk_header(width) as usize];
        program.read(at, bytes)?;
        let word = |index| width.get(bytes, field(width, index));
        let chunk =
            Self { at, previous: word(1), next: word(NEXT), size: word(3), used: word(USED), last: word(LAST) };
        let known = bytes[..4] == *CHUNK_MAGIC
            && u16_at(bytes, 4) == VERSION
            && u16_at(bytes, 6) == 0
            && word(0) == root;
        ensure(known, "memory does not hold a saved stack", at, root)?;
        let sized = chunk.size != 0
            && chunk.size.is_multiple_of(PAGE)
            && chunk.used >= chunk_header(width)
            && chunk.used <= chunk.size;
        ensure(sized, "a saved stack has an impossible size", at, chunk.used)?;
        end(at, chunk.size)?;
        Ok(chunk)
    }

    /// The chunk after this one. Each must name the one before it, so the
    /// chain cannot lead back into itself.
    fn next(&self, program: &impl Program, width: Width, root: u64) -> Result<Option<Self>, Error> {
        if self.next == 0 {
            return Ok(None);
        }
        let next = Self::read(program, width, root, self.next)?;
        ensure(next.previous == self.at, "a saved stack is not in order", next.at, next.previous)?;
        Ok(Some(next))
    }
}

/// While a stack is saved, `at` is the last node, `chunk` has room and `end` is
/// where the room begins. When it is read, `at` is the next node, in `chunk`,
/// and must end at `end`.
#[derive(Clone, Copy)]
pub struct Chain {
    /// The first chunk, or 0.
    root: u64,
    chunk: u64,
    at: u64,
    end: u64,
    /// The size of `chunk`, while a stack is saved.
    size: u64,
}

impl Chain {
    pub const EMPTY: Self = Self { root: 0, chunk: 0, at: 0, end: 0, size: 0 };

    pub const fn is_active(&self) -> bool {
        self.root != 0
    }

    /// Whether it has frames: that were saved, or that were not read yet.
    pub const fn has_frames(&self) -> bool {
        self.at != 0
    }

    /// Where the module saves its globals.
    pub const fn globals(&self, width: Width) -> u64 {
        self.root + chunk_header(width)
    }

    fn first_node(&self, width: Width, prefix: u32, chunk: u64) -> Result<u64, Error> {
        let prefix = if chunk == self.root { prefix.into() } else { 0 };
        end(chunk, round_up(chunk_header(width) + prefix, ALIGNMENT)?)
    }

    /// Start to save a stack, with room for a first node of `room` bytes.
    pub fn create(program: &mut impl Program, width: Width, prefix: u32, room: u64) -> Result<Self, Error> {
        let used = round_up(chunk_header(width) + u64::from(prefix), ALIGNMENT)?;
        let (root, size) = map(program, width, used + room)?;
        let chain = Self { root, chunk: root, at: 0, end: root + used, size };
        chain.write_header(program, width, 0)?;
        Ok(chain)
    }

    fn write_header(&self, program: &mut impl Program, width: Width, previous: u64) -> Result<(), Error> {
        let mut bytes = [0; LARGEST_CHUNK_HEADER];
        let bytes = &mut bytes[..chunk_header(width) as usize];
        bytes[..4].copy_from_slice(CHUNK_MAGIC);
        bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
        for (index, value) in [self.root, previous, 0, self.size, self.end - self.chunk].into_iter().enumerate() {
            width.put(bytes, field(width, index as u64), value);
        }
        Ok(program.write(self.chunk, bytes)?)
    }

    /// Whether a node of `node` bytes, and one of `room` after it, fit.
    pub const fn fits(&self, node: u64, room: u64) -> bool {
        let left = self.chunk + self.size - self.end;
        node <= left && room <= left - node
    }

    /// Go on in a new chunk.
    pub fn grow(&mut self, program: &mut impl Program, width: Width, node: u64, room: u64) -> Result<(), Error> {
        let (chunk, size) = map(program, width, end(chunk_header(width) + room, node)?)?;
        let previous = self.chunk;
        (self.chunk, self.size, self.end) = (chunk, size, chunk + chunk_header(width));
        self.write_header(program, width, previous)?;
        width.write(program, previous + field(width, NEXT), chunk)
    }

    /// Room for a frame of `bytes`. It is part of the chain once it is
    /// committed.
    pub fn reserve(&self, program: &mut impl Program, width: Width, bytes: u64) -> Result<u64, Error> {
        let node = node_size(width, bytes)?;
        ensure(self.fits(node, 0), "a frame does not fit its chunk", self.end, node)?;
        let mut header = [0; LARGEST_NODE_HEADER];
        header[..4].copy_from_slice(NODE_MAGIC);
        header[4..6].copy_from_slice(&VERSION.to_le_bytes());
        header[6..8].copy_from_slice(&RESERVED.to_le_bytes());
        for (index, value) in [self.at, bytes, node].into_iter().enumerate() {
            width.put(&mut header, field(width, index as u64), value);
        }
        program.write(self.end, &header[..node_header(width) as usize])?;
        Ok(self.end + node_header(width))
    }

    /// Add the node that was reserved last.
    pub fn commit(&mut self, program: &mut impl Program, width: Width, bytes: u64) -> Result<(), Error> {
        let at = self.end;
        self.end += node_size(width, bytes)?;
        program.write(at + 6, &COMMITTED.to_le_bytes())?;
        width.write(program, self.chunk + field(width, USED), self.end - self.chunk)?;
        width.write(program, self.root + field(width, LAST), at)?;
        self.at = at;
        Ok(())
    }

    /// Read a stack whose module's globals are at `globals`, from the
    /// outermost frame.
    pub fn open(program: &impl Program, width: Width, globals: u64) -> Result<Self, Error> {
        let root = globals.checked_sub(chunk_header(width)).unwrap_or(0);
        let first = Chunk::read(program, width, root, root)?;
        ensure(first.previous == 0, "a saved stack is not in order", root, first.previous)?;
        let mut last = first;
        while let Some(next) = last.next(program, width, root)? {
            last = next;
        }
        Ok(Self { root, chunk: last.at, at: first.last, end: last.at + last.used, size: 0 })
    }

    /// Take the next frame inward. Returns its address and size.
    pub fn take(&mut self, program: &impl Program, width: Width, prefix: u32) -> Result<(u64, u64), Error> {
        let (at, first) = (self.at, self.first_node(width, prefix, self.chunk)?);
        let inside = at >= first && at.is_multiple_of(ALIGNMENT) && at < self.end;
        ensure(inside, "a saved frame is outside its chunk", at, self.chunk)?;
        let mut header = [0; LARGEST_NODE_HEADER];
        let header = &mut header[..node_header(width) as usize];
        program.read(at, header)?;
        let word = |index| width.get(header, field(width, index));
        let (previous, bytes, node) = (word(0), word(1), word(2));
        let known = header[..4] == *NODE_MAGIC && u16_at(header, 4) == VERSION && u16_at(header, 6) == COMMITTED;
        ensure(known, "memory does not hold a saved frame", at, u32_at(header, 4).into())?;
        // Nodes fill a chunk without gaps, so this finds one that was skipped.
        let whole = node == node_size(width, bytes)? && end(at, node)? == self.end;
        ensure(whole, "a saved frame does not end where the next begins", at, node)?;
        if at != first {
            ensure(previous >= first && previous < at, "saved frames are not in order", at, previous)?;
            self.end = at;
        } else {
            // It is the first of its chunk.
            let mut chunk = Chunk::read(program, width, self.root, self.chunk)?;
            if chunk.at != self.root {
                chunk = Chunk::read(program, width, self.root, chunk.previous)?;
            }
            let start = self.first_node(width, prefix, chunk.at)?;
            // Only the first chunk can be empty, if the first frame did not
            // fit it.
            let done = chunk.at == self.chunk || chunk.at == self.root && chunk.at + chunk.used == start;
            ensure(done == (previous == 0), "a saved stack ends before its first frame", at, previous)?;
            (self.chunk, self.end) = (chunk.at, chunk.at + chunk.used);
        }
        self.at = previous;
        Ok((at + node_header(width), bytes))
    }

    /// The stack is not needed any more.
    pub fn release(&mut self, program: &mut impl Program, width: Width) -> Result<(), Error> {
        let root = core::mem::replace(self, Self::EMPTY).root;
        let mut chunk = Some(Chunk::read(program, width, root, root)?);
        while let Some(here) = chunk {
            chunk = here.next(program, width, root)?;
            unmap(program, here.at, here.size)?;
        }
        Ok(())
    }
}
