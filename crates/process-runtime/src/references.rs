//! The references a program saves: to functions and exceptions.
//!
//! A child cannot have its parent's references, which belong to the engine of
//! one thread. So the program saves how each of them is made again: a function
//! by its place in a module's list, an exception by its tag and contents. Each
//! has a number, from 1, and whatever refers to it saves the number. 0 is null.
//!
//! All of it lies in the program's memory from the start. A child finds it at
//! the same addresses, through the contents of the record
//! [`Kind::References`], which has none if the program saved no reference.
//! Most programs save a few or none, for which there is room among the
//! records. The rest is in chunks that name the chunk before them.
//!
//! An exception can hold others. [`References::next`] says, one at a time,
//! which one a module makes next, so that each is made after what it holds.
//! What is made is noted with each reference. A `vfork` child notes it in its
//! parent's memory, where nothing else reads it.
//!
//! Objects of garbage-collected languages are not saved
//! (docs/future-improvements.md, "Let programs with Wasm GC objects fork").

use wasm_posix_shared::{Errno, abi};

use crate::records::{Kind, Records};
use crate::{Error, PAGE, Program, Width, copy, end, ensure, fault, map, round_up, u32_at, u64_at, unmap};

const OWNER: u32 = abi::KANDELO_FORK_REFERENCE_TRANSACTION_OWNER;
const MAGIC: [u8; 4] = abi::KANDELO_FORK_REFERENCE_TRANSACTION_MAGIC;
/// Of what the record holds. Versions 1 and 2 were encoded by the host, and
/// version 3 had objects.
const VERSION: u32 = 4;
/// Room among the records for the first references, which is there even if the
/// program's memory is full when it saves one.
const ROOM: u64 = 16 * 1024;
/// The part of it at its start for [`Scratch`]: enough for what a C++ program
/// holds. The parent and a child with a copy of its memory make the references
/// again there, too, when there may be no memory left.
pub(crate) const ROOM_SCRATCH: u64 = 1024;

/// What a reference is made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Source {
    /// A function in a module's list of them.
    Function = 1,
    Exception = 2,
}

impl Source {
    pub fn new(number: u32) -> Option<Self> {
        [Self::Function, Self::Exception].into_iter().find(|&source| source as u32 == number)
    }
}

/// A saved reference, as far as its host has to know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference {
    pub source: Source,
    pub module: u32,
    /// The place in the module's list, or the layout of what the exception holds.
    pub detail: u32,
}

/// An exception that a module makes again, and its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Make {
    pub module: u32,
    pub id: u32,
}

// What is noted with a reference.
/// It is being saved.
const UNFINISHED: u32 = 1;
/// The rest is of a child, or of another thread, that makes it again.
const ON_PATH: u32 = 2;
const MADE: u32 = 4;

#[derive(Clone, Copy, Default)]
struct Node {
    source: u32,
    state: u32,
    module: u32,
    detail: u32,
    /// The tag of an exception.
    ty: u32,
    values: u64,
    value_bytes: u32,
    /// The list of all it holds.
    references: u32,
    /// Exceptions are counted from 1.
    index: u32,
    /// On the way through what it holds: where the way came from, and how
    /// much of the list is done.
    up: u32,
    done: u32,
}

const NODE: usize = 48;

impl Node {
    fn words(&self) -> [u32; NODE / 4] {
        let [low, high] = [self.values as u32, (self.values >> 32) as u32];
        [
            self.source, self.state, self.module, self.detail, self.ty, low, high, self.value_bytes, self.references,
            self.index, self.up, self.done,
        ]
    }

    fn from(bytes: &[u8; NODE]) -> Self {
        let word = |index: usize| u32_at(bytes, index * 4);
        Self {
            source: word(0), state: word(1), module: word(2), detail: word(3), ty: word(4), values: u64_at(bytes, 20),
            value_bytes: word(7), references: word(8), index: word(9), up: word(10), done: word(11),
        }
    }

    fn is(&self, state: u32) -> bool {
        self.state & state != 0
    }

    /// Whether a module makes it, and has not yet.
    fn is_to_make(&self) -> bool {
        self.source == Source::Exception as u32 && !self.is(MADE)
    }
}

/// Numbers of references, for a frame, a table or an exception.
#[derive(Clone, Copy, Default)]
struct List {
    at: u64,
    length: u32,
    /// How many were added. The list is complete when all are.
    filled: u32,
}

const LIST: usize = 16;

impl List {
    fn bytes(&self) -> [u8; LIST] {
        let mut bytes = [0; LIST];
        bytes[..8].copy_from_slice(&self.at.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.length.to_le_bytes());
        bytes[12..].copy_from_slice(&self.filled.to_le_bytes());
        bytes
    }

    fn from(bytes: &[u8; LIST]) -> Self {
        Self { at: u64_at(bytes, 0), length: u32_at(bytes, 8), filled: u32_at(bytes, 12) }
    }
}

/// `MAGIC`, 4 bytes of 0, the address of the chunk before or 0, and the size.
const CHUNK: u64 = 24;
/// Less than this may not be enough for the references of one frame, with new
/// blocks for them and for their lists.
const LOW: u64 = 5 * 1024;

/// Memory of the program that is given back all at once.
#[derive(Clone, Copy)]
struct Chunks {
    last: u64,
    count: u32,
    /// What is free in the last one.
    free: u64,
    left: u64,
    /// A chunk of one page that is mapped for later, or 0.
    spare: u64,
    /// Why there is no spare one.
    short: Option<Errno>,
}

impl Chunks {
    const EMPTY: Self = Self { last: 0, count: 0, free: 0, left: 0, spare: 0, short: None };

    fn add(&mut self, program: &mut impl Program, (at, size): (u64, u64)) -> Result<(), Error> {
        let mut header = [0; CHUNK as usize];
        header[..4].copy_from_slice(&MAGIC);
        header[8..16].copy_from_slice(&self.last.to_le_bytes());
        header[16..].copy_from_slice(&size.to_le_bytes());
        program.write(at, &header)?;
        self.last = at;
        self.count += 1;
        Ok(())
    }

    /// Keep a page ready, so that what a frame refers to can still be saved
    /// when there is no more memory. That frame is then the last one.
    fn prepare(&mut self, program: &mut impl Program, width: Width) -> Result<(), Error> {
        let is_low = self.left < LOW || self.count != 0;
        if is_low && self.spare == 0 && self.short.is_none() {
            match map(program, width, PAGE) {
                Ok((at, _)) => self.spare = at,
                Err(Error::Errno(errno)) => self.short = Some(errno),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn allocate(&mut self, program: &mut impl Program, width: Width, bytes: u64) -> Result<u64, Error> {
        let bytes = round_up(bytes, 8)?;
        if bytes > PAGE - CHUNK {
            let chunk = map(program, width, end(bytes, CHUNK)?)?;
            self.add(program, chunk)?;
            return Ok(chunk.0 + CHUNK);
        }
        if bytes > self.left {
            let chunk = match core::mem::take(&mut self.spare) {
                0 => map(program, width, PAGE)?,
                spare => (spare, PAGE),
            };
            self.add(program, chunk)?;
            (self.free, self.left) = (chunk.0 + CHUNK, PAGE - CHUNK);
        }
        let at = self.free;
        (self.free, self.left) = (at + bytes, self.left - bytes);
        self.prepare(program, width)?;
        Ok(at)
    }

    /// Take back `bytes` at `at`, if nothing was allocated after them.
    fn undo(&mut self, at: u64, bytes: u64) {
        if self.free == at + bytes.next_multiple_of(8) {
            self.left += self.free - at;
            self.free = at;
        }
    }

    fn release(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let Self { last: mut at, count, spare, .. } = core::mem::replace(self, Self::EMPTY);
        let mut result = if spare == 0 { Ok(()) } else { unmap(program, spare, PAGE) };
        for _ in 0..count {
            let mut header = [0; CHUNK as usize];
            program.read(at, &mut header)?;
            let size = u64_at(&header, 16);
            ensure(header[..4] == MAGIC && size != 0, "memory does not hold the references of a fork", at, size)?;
            result = result.and(unmap(program, at, size));
            at = u64_at(&header, 8);
        }
        result
    }
}

/// Records of one size by their number. Each of the pages that `top` names has
/// the addresses of 256 blocks. Those of the first page have 64 records, the
/// others 1,024, so nothing here needs a chunk of more than 64 KiB.
#[derive(Clone, Copy)]
struct Directory {
    size: u64,
    count: u32,
    top: [u64; TOPS],
    /// The block that was used last: its page, its place there and address.
    near: (u32, u32, u64),
}

const TOPS: usize = 32;
const BLOCKS: u32 = 256;
const SMALL_BLOCK: u32 = 64;
const LARGE_BLOCK: u32 = 1024;
const FIRST_PAGE: u32 = BLOCKS * SMALL_BLOCK;

/// The page, the block on it, the record in that, and how many it has.
fn place(number: u32) -> (u32, u32, u32, u32) {
    match number.checked_sub(FIRST_PAGE) {
        None => (0, number / SMALL_BLOCK, number % SMALL_BLOCK, SMALL_BLOCK),
        Some(rest) => {
            let block = rest / LARGE_BLOCK;
            (1 + block / BLOCKS, block % BLOCKS, rest % LARGE_BLOCK, LARGE_BLOCK)
        }
    }
}

impl Directory {
    const fn new(size: usize) -> Self {
        Self { size: size as u64, count: 0, top: [0; TOPS], near: (0, 0, 0) }
    }

    fn at(&mut self, program: &impl Program, number: u32) -> Result<u64, Error> {
        ensure(number < self.count, "a fork did not save this reference", number.into(), self.count.into())?;
        let (page, block, record, _) = place(number);
        if self.near.2 == 0 || (self.near.0, self.near.1) != (page, block) {
            let top = self.top.get(page as usize).copied().unwrap_or(0);
            let mut bytes = [0; 8];
            program.read(end(top, u64::from(block) * 8)?, &mut bytes)?;
            self.near = (page, block, u64::from_le_bytes(bytes));
        }
        let at = self.near.2;
        ensure(at != 0, "memory does not hold the references of a fork", number.into(), at)?;
        end(at, u64::from(record) * self.size)
    }

    /// The number and address of a new record.
    fn push(&mut self, program: &mut impl Program, width: Width, chunks: &mut Chunks) -> Result<(u32, u64), Error> {
        let number = self.count;
        let (page, block, record, records) = place(number);
        if record == 0 {
            let top = self.top.get_mut(page as usize).ok_or(Error::Errno(Errno::ENOMEM))?;
            if block == 0 {
                *top = chunks.allocate(program, width, u64::from(BLOCKS) * 8)?;
            }
            let at = chunks.allocate(program, width, u64::from(records) * self.size)?;
            program.write(*top + u64::from(block) * 8, &at.to_le_bytes())?;
            self.near = (page, block, at);
        }
        self.count += 1;
        Ok((number, self.at(program, number)?))
    }

    /// Take the last record back. Its block stays.
    fn pop(&mut self) {
        if !matches!(place(self.count - 1), (_, _, 0, _)) {
            self.count -= 1;
        }
    }
}

/// Memory that the code of a module takes for a moment, in reverse order of
/// giving it back. A chunk begins with the address, size and use of the one
/// before it; what is taken begins with the address of what was taken before
/// it, and its size.
#[derive(Clone, Copy)]
struct Scratch {
    chunk: u64,
    size: u64,
    used: u64,
    /// What was taken last, or 0.
    last: u64,
    /// The size of all chunks.
    bytes: u64,
    /// How much is taken now, and the size of one chunk that would always have
    /// been enough.
    taken: u64,
    most: u64,
    /// The first chunk, if it is not a mapping of its own: part of the room
    /// among the records, or what a `vfork` child has.
    own: u64,
}

const LINK: u64 = 32;
const TAKEN: u64 = 16;

impl Scratch {
    const EMPTY: Self = Self { chunk: 0, size: 0, used: 0, last: 0, bytes: 0, taken: 0, most: 0, own: 0 };

    fn add(&mut self, program: &mut impl Program, (at, size): (u64, u64)) -> Result<(), Error> {
        let mut link = [0; LINK as usize];
        for (index, value) in [self.chunk, self.size, self.used].into_iter().enumerate() {
            link[index * 8..][..8].copy_from_slice(&value.to_le_bytes());
        }
        program.write(at, &link)?;
        self.bytes += size;
        (self.chunk, self.size, self.used) = (at, size, LINK);
        Ok(())
    }

    /// Begin with `size` bytes at `at`.
    fn with_own(&mut self, program: &mut impl Program, at: u64, size: u64) -> Result<(), Error> {
        let start = round_up(at, 16)?;
        match size.checked_sub(start - at) {
            Some(size) if size > LINK => {
                self.own = start;
                self.add(program, (start, size))
            }
            _ => Ok(()),
        }
    }

    fn take(&mut self, program: &mut impl Program, width: Width, bytes: u64) -> Result<u64, Error> {
        ensure(bytes != 0 && bytes <= u32::MAX.into(), "scratch memory has an impossible size", bytes, 0)?;
        let whole = TAKEN + round_up(bytes, 16)?;
        if whole > self.size - self.used {
            let chunk = map(program, width, LINK + whole)?;
            self.add(program, chunk)?;
        }
        let at = self.chunk + self.used;
        let mut header = [0; TAKEN as usize];
        header[..8].copy_from_slice(&self.last.to_le_bytes());
        header[8..].copy_from_slice(&bytes.to_le_bytes());
        program.write(at, &header)?;
        self.used += whole;
        self.last = at + TAKEN;
        self.taken += whole;
        // Its start may have to be aligned.
        self.most = self.most.max(16 + LINK + self.taken);
        let mut left = whole - TAKEN;
        while left != 0 {
            let part = left.min(256);
            left -= part;
            program.write(self.last + left, &[0; 256][..part as usize])?;
        }
        Ok(self.last)
    }

    fn give_back(&mut self, program: &mut impl Program, at: u64, bytes: u64) -> Result<(), Error> {
        ensure(at != 0 && at == self.last, "scratch memory was not given back in order", at, self.last)?;
        let mut header = [0; TAKEN as usize];
        program.read(at - TAKEN, &mut header)?;
        ensure(u64_at(&header, 8) == bytes, "scratch memory was not given back in order", at, bytes)?;
        self.last = u64_at(&header, 0);
        self.taken = self.taken.saturating_sub(TAKEN + round_up(bytes, 16)?);
        self.used = at - TAKEN - self.chunk;
        if self.used == LINK { self.drop_chunk(program, false) } else { Ok(()) }
    }

    /// Go back to the chunk before. The first one stays until the fork is
    /// over, unless `all` go.
    fn drop_chunk(&mut self, program: &mut impl Program, all: bool) -> Result<(), Error> {
        let mut link = [0; LINK as usize];
        program.read(self.chunk, &mut link)?;
        if !all && u64_at(&link, 0) == 0 {
            return Ok(());
        }
        let (at, size) = (self.chunk, self.size);
        self.bytes -= size.min(self.bytes);
        (self.chunk, self.size, self.used) = (u64_at(&link, 0), u64_at(&link, 8), u64_at(&link, 16));
        ensure(self.used <= self.size, "memory does not hold scratch memory", at, self.used)?;
        if at == self.own { Ok(()) } else { unmap(program, at, size) }
    }

    /// A `vfork` child has made all it had to. What it takes after that is not
    /// from the memory it was given, which is as large as its parent needed.
    fn leave_own(&mut self, program: &mut impl Program) -> Result<(), Error> {
        ensure(self.last == 0, "scratch memory was not given back", self.last, 0)?;
        if self.own == 0 { Ok(()) } else { self.release(program) }
    }

    fn release(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let mut result = Ok(());
        // A damaged link must not lead around in a circle.
        for _ in 0..self.bytes / PAGE + 1 {
            if self.chunk == 0 {
                break;
            }
            result = result.and(self.drop_chunk(program, true));
        }
        *self = Self { most: self.most, ..Self::EMPTY };
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Closed,
    Saving,
    /// They are complete.
    Saved,
}

/// The references of one fork, or of a copy of tables for other threads.
pub struct References {
    width: Width,
    mode: Mode,
    /// Whether the chunks are unmapped when the fork is over.
    owned: bool,
    chunks: Chunks,
    nodes: Directory,
    lists: Directory,
    exceptions: u32,
    /// References and lists that are being saved.
    unfinished: u32,
    /// The functions and lists that were saved last, so that a deep
    /// recursion does not save the same ones for each frame.
    recent: [([u32; 3], u32); RECENT],
    recent_lists: [(u32, u32); RECENT],
    scratch: Scratch,
    /// Whether [`References::next`] has begun, and what it makes: only what
    /// this reference needs, or all for 0.
    making: bool,
    root: u32,
    /// The first one that it has not looked at, and the one that its way from
    /// there has come to, or 0.
    first: u32,
    at: u32,
}

const RECENT: usize = 16;

/// The contents of the record: `MAGIC`, version, the numbers of references,
/// lists, exceptions and chunks, the last chunk, and the two directories.
const CONTENTS: usize = 32 + 2 * TOPS * 8;

fn mix(hash: u32, word: u32) -> u32 {
    (hash.rotate_left(5) ^ word).wrapping_mul(0x9e37_79b1)
}

impl References {
    pub const fn new(width: Width) -> Self {
        Self {
            width, mode: Mode::Closed, owned: false, chunks: Chunks::EMPTY,
            nodes: Directory::new(NODE), lists: Directory::new(LIST),
            exceptions: 0, unfinished: 0, recent: [([0; 3], 0); RECENT], recent_lists: [(0, 0); RECENT],
            scratch: Scratch::EMPTY, making: false, root: 0, first: 0, at: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.mode != Mode::Closed
    }

    /// Why no more frames can be saved, if the memory for references is short.
    pub const fn exhausted(&self) -> Option<Errno> {
        self.chunks.short
    }

    fn require(&self, saving: bool) -> Result<(), Error> {
        let holds = if saving { self.mode == Mode::Saving } else { self.is_open() };
        ensure(holds, "a program saves or makes a reference outside a fork", self.mode as u64, 0)
    }

    // Reading and writing what is in the program's memory.

    fn node(&mut self, program: &impl Program, id: u32) -> Result<Node, Error> {
        ensure(id != 0, "null is not a saved reference", 0, 0)?;
        let mut bytes = [0; NODE];
        program.read(self.nodes.at(program, id)?, &mut bytes)?;
        Ok(Node::from(&bytes))
    }

    fn put(&mut self, program: &mut impl Program, id: u32, node: &Node) -> Result<(), Error> {
        let mut bytes = [0; NODE];
        for (index, word) in node.words().into_iter().enumerate() {
            bytes[index * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        Ok(program.write(self.nodes.at(program, id)?, &bytes)?)
    }

    fn list(&mut self, program: &impl Program, id: u32) -> Result<List, Error> {
        if id == 0 {
            return Ok(List::default());
        }
        let mut bytes = [0; LIST];
        program.read(self.lists.at(program, id)?, &mut bytes)?;
        let list = List::from(&bytes);
        ensure(list.filled == list.length, "a list of references is not complete", id.into(), list.filled.into())?;
        Ok(list)
    }

    fn entry(&self, program: &impl Program, list: List, index: u32) -> Result<u32, Error> {
        ensure(index < list.length, "a list of references is shorter", index.into(), list.length.into())?;
        let mut bytes = [0; 4];
        program.read(end(list.at, u64::from(index) * 4)?, &mut bytes)?;
        let id = u32::from_le_bytes(bytes);
        ensure(id == 0 || id < self.nodes.count, "a fork did not save this reference", id.into(), self.nodes.count.into())?;
        Ok(id)
    }

    // Saving.

    pub fn begin(&mut self, program: &mut impl Program, records: &mut Records) -> Result<(), Error> {
        ensure(!self.is_open(), "references are saved while others are made", 0, 0)?;
        *self = Self::new(self.width);
        let room = records.reserve(program, Kind::ReferencesPart, 0, OWNER, ROOM)?;
        records.commit(program, room)?;
        self.scratch.with_own(program, room, ROOM_SCRATCH)?;
        (self.chunks.free, self.chunks.left) = (room + ROOM_SCRATCH, ROOM - ROOM_SCRATCH);
        (self.mode, self.owned) = (Mode::Saving, true);
        Ok(())
    }

    /// Numbers begin at 1: null and the empty list are 0.
    fn first(&mut self, program: &mut impl Program) -> Result<(), Error> {
        if self.nodes.count == 0 {
            self.nodes.push(program, self.width, &mut self.chunks)?;
        }
        if self.lists.count == 0 {
            self.lists.push(program, self.width, &mut self.chunks)?;
        }
        Ok(())
    }

    /// Save a reference. An exception is not complete until it is defined.
    pub fn add(
        &mut self, program: &mut impl Program, source: Source, module: u32, detail: u32,
    ) -> Result<u32, Error> {
        self.require(true)?;
        ensure(module < 1 << 28, "a module has an impossible number", module.into(), detail.into())?;
        self.first(program)?;
        let mut node = Node { source: source as u32, module, detail, ..Node::default() };
        let is_whole = source == Source::Function;
        let slot = mix(mix(source as u32, module), detail) as usize % RECENT;
        if is_whole {
            let (recent, id) = self.recent[slot];
            if id != 0 && recent == [node.source, module, detail] {
                return Ok(id);
            }
        } else {
            node.state = UNFINISHED;
        }
        let (id, _) = self.nodes.push(program, self.width, &mut self.chunks)?;
        if source == Source::Exception {
            self.exceptions += 1;
            node.index = self.exceptions;
        }
        self.put(program, id, &node)?;
        if is_whole {
            self.recent[slot] = ([node.source, module, detail], id);
        } else {
            self.unfinished += 1;
        }
        Ok(id)
    }

    /// Start a list of `length` references. Others may be started before it is
    /// complete.
    pub fn begin_list(&mut self, program: &mut impl Program, length: u32) -> Result<u32, Error> {
        self.require(true)?;
        ensure(length != 0, "a list of references is empty", 0, 0)?;
        self.first(program)?;
        let at = self.chunks.allocate(program, self.width, u64::from(length) * 4)?;
        let (id, record) = self.lists.push(program, self.width, &mut self.chunks)?;
        program.write(record, &List { at, length, filled: 0 }.bytes())?;
        self.unfinished += 1;
        Ok(id)
    }

    pub fn append(&mut self, program: &mut impl Program, list: u32, id: u32) -> Result<(), Error> {
        self.require(true)?;
        ensure(id < self.nodes.count, "a fork did not save this reference", id.into(), self.nodes.count.into())?;
        let record = self.lists.at(program, list)?;
        let mut bytes = [0; LIST];
        program.read(record, &mut bytes)?;
        let List { at, length, filled } = List::from(&bytes);
        ensure(filled < length, "a list of references is longer than it was to be", list.into(), length.into())?;
        program.write(end(at, u64::from(filled) * 4)?, &id.to_le_bytes())?;
        Ok(program.write(record + 12, &(filled + 1).to_le_bytes())?)
    }

    /// The list is complete. Returns the number to save, which is that of an
    /// earlier list if one of the last ones was the same.
    pub fn finish_list(&mut self, program: &mut impl Program, id: u32) -> Result<u32, Error> {
        self.require(true)?;
        ensure(id != 0 && self.unfinished != 0, "no such list of references is being saved", id.into(), 0)?;
        let list = self.list(program, id)?;
        self.unfinished -= 1;
        let mut hash = list.length;
        let (mut words, mut done) = ([0; 256], 0);
        let bytes = u64::from(list.length) * 4;
        while done < bytes {
            let part = &mut words[..(bytes - done).min(256) as usize];
            program.read(list.at + done, part)?;
            hash = part.chunks_exact(4).fold(hash, |hash, word| mix(hash, u32_at(word, 0)));
            done += part.len() as u64;
        }
        let slot = hash as usize % RECENT;
        let (known, other) = self.recent_lists[slot];
        if other != 0 && known == hash && self.is_same(program, list, other)? {
            if id + 1 == self.lists.count {
                self.lists.pop();
                self.chunks.undo(list.at, bytes);
            }
            return Ok(other);
        }
        self.recent_lists[slot] = (hash, id);
        Ok(id)
    }

    fn is_same(&mut self, program: &impl Program, list: List, other: u32) -> Result<bool, Error> {
        let other = self.list(program, other)?;
        let bytes = u64::from(list.length) * 4;
        let (mut one, mut two, mut done) = ([0; 128], [0; 128], 0);
        if other.length != list.length {
            return Ok(false);
        }
        while done < bytes {
            let part = (bytes - done).min(128) as usize;
            program.read(list.at + done, &mut one[..part])?;
            program.read(end(other.at, done)?, &mut two[..part])?;
            if one[..part] != two[..part] {
                return Ok(false);
            }
            done += part as u64;
        }
        Ok(true)
    }

    fn unfinished(&mut self, program: &impl Program, id: u32) -> Result<Node, Error> {
        self.require(true)?;
        let node = self.node(program, id)?;
        ensure(node.is(UNFINISHED), "no such reference is being saved", id.into(), node.source.into())?;
        Ok(Node { state: 0, ..node })
    }

    /// Copy the values of an exception out of the program's scratch memory.
    fn keep(&mut self, program: &mut impl Program, (from, bytes): (u64, u32)) -> Result<(u64, u32), Error> {
        if bytes == 0 {
            return Ok((0, 0));
        }
        let at = self.chunks.allocate(program, self.width, bytes.into())?;
        copy(program, from, at, bytes.into())?;
        Ok((at, bytes))
    }

    /// What an exception holds: values, and `count` numbers of references.
    pub fn define_exception(
        &mut self, program: &mut impl Program, id: u32, (module, tag, layout): (u32, u32, u32), values: (u64, u32),
        (ids, count): (u64, u32),
    ) -> Result<(), Error> {
        let node = self.unfinished(program, id)?;
        ensure(module < 1 << 28 && layout <= i32::MAX as u32, "an exception has an impossible layout", module.into(), layout.into())?;
        let mut references = 0;
        if count != 0 {
            let list = self.begin_list(program, count)?;
            for index in 0..u64::from(count) {
                let mut bytes = [0; 4];
                program.read(end(ids, index * 4)?, &mut bytes)?;
                self.append(program, list, u32::from_le_bytes(bytes))?;
            }
            references = self.finish_list(program, list)?;
        }
        let (values, value_bytes) = self.keep(program, values)?;
        let node = Node { module, detail: layout, ty: tag, values, value_bytes, references, ..node };
        self.put(program, id, &node)?;
        self.unfinished -= 1;
        Ok(())
    }

    /// Everything is saved: write the record that names it.
    pub fn save(&mut self, program: &mut impl Program, records: &mut Records) -> Result<(), Error> {
        self.complete(program)?;
        let mut contents = [0; CONTENTS];
        contents[..4].copy_from_slice(&MAGIC);
        let words = [VERSION, self.nodes.count, self.lists.count, self.exceptions, self.chunks.count];
        for (index, word) in words.into_iter().enumerate() {
            contents[4 + index * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        contents[24..32].copy_from_slice(&self.chunks.last.to_le_bytes());
        for (index, top) in self.nodes.top.iter().chain(&self.lists.top).enumerate() {
            contents[32 + index * 8..][..8].copy_from_slice(&top.to_le_bytes());
        }
        let contents = if self.nodes.count == 0 { &[][..] } else { &contents };
        records.append(program, Kind::References, OWNER, contents)
    }

    /// The thread that saved them reads them.
    pub fn complete(&mut self, program: &mut impl Program) -> Result<(), Error> {
        self.require(true)?;
        let whole = self.unfinished == 0 && self.scratch.last == 0;
        ensure(whole, "a program did not complete its references", self.unfinished.into(), self.scratch.last)?;
        self.mode = Mode::Saved;
        // A child would not know of it.
        match core::mem::take(&mut self.chunks.spare) {
            0 => Ok(()),
            spare => unmap(program, spare, PAGE),
        }
    }

    // Reading.

    /// Read what another thread saved. `own` is memory for the program's code,
    /// if there is some. `owned` says that no other thread reads them.
    pub fn open(
        &mut self, program: &mut impl Program, record: (u64, u32), owned: bool, own: (u64, u64),
    ) -> Result<(), Error> {
        ensure(!self.is_open(), "references are read twice", record.0, 0)?;
        let mut opened = Self { mode: Mode::Saved, owned, ..Self::new(self.width) };
        if record.1 != 0 {
            let mut contents = [0; CONTENTS];
            ensure(record.1 as usize == CONTENTS, "memory does not hold the references of a fork", record.0, record.1.into())?;
            program.read(record.0, &mut contents)?;
            let word = |index: usize| u32_at(&contents, index * 4);
            let known = contents[..4] == MAGIC && word(1) == VERSION;
            ensure(known, "memory does not hold the references of a fork", record.0, word(1).into())?;
            (opened.nodes.count, opened.lists.count) = (word(2), word(3));
            (opened.exceptions, opened.chunks.count) = (word(4), word(5));
            opened.chunks.last = u64_at(&contents, 24);
            let tops = opened.nodes.top.iter_mut().chain(&mut opened.lists.top);
            for (index, top) in tops.enumerate() {
                *top = u64_at(&contents, 32 + index * 8);
            }
        }
        // Another thread may have made them again from the same memory.
        for id in 1..opened.nodes.count {
            let node = opened.node(program, id)?;
            let known = Source::new(node.source).is_some() && !node.is(UNFINISHED);
            ensure(known, "memory does not hold a reference of a fork", id.into(), node.source.into())?;
            opened.put(program, id, &Node { state: 0, up: 0, done: 0, ..node })?;
        }
        opened.scratch.with_own(program, own.0, own.1)?;
        *self = opened;
        Ok(())
    }

    pub fn get(&mut self, program: &impl Program, id: u32) -> Result<Reference, Error> {
        self.require(false)?;
        let node = self.node(program, id)?;
        let source = Source::new(node.source);
        let source = source.ok_or(fault("memory does not hold a reference of a fork", id.into(), node.source.into()))?;
        ensure(node.module < 1 << 28, "a module has an impossible number", id.into(), node.module.into())?;
        Ok(Reference { source, module: node.module, detail: node.detail })
    }

    pub fn in_list(&mut self, program: &impl Program, list: u32, index: u32) -> Result<u32, Error> {
        self.require(false)?;
        let list = self.list(program, list)?;
        self.entry(program, list, index)
    }

    /// The place of an exception among all of them, from 1.
    pub fn exception_index(&mut self, program: &impl Program, id: u32) -> Result<u32, Error> {
        self.require(false)?;
        let node = self.node(program, id)?;
        ensure(node.source == Source::Exception as u32, "a reference is no exception", id.into(), node.source.into())?;
        Ok(node.index)
    }

    /// Give the module's code what an exception holds.
    pub fn load_exception(
        &mut self, program: &mut impl Program, id: u32, (module, tag, layout): (u32, u32, u32), values: (u64, u32),
        (ids, count): (u64, u32),
    ) -> Result<(), Error> {
        self.require(false)?;
        let node = self.node(program, id)?;
        let list = self.list(program, node.references)?;
        let same = node.source == Source::Exception as u32
            && (node.module, node.ty, node.detail) == (module, tag, layout)
            && (node.value_bytes, list.length) == (values.1, count);
        ensure(same, "a reference is another exception", id.into(), u64::from(module) << 32 | u64::from(tag))?;
        copy(program, node.values, values.0, values.1.into())?;
        copy(program, list.at, ids, u64::from(count) * 4)
    }

    /// The next exception to make for reference `root`, or for all of them if
    /// that is 0. The host has made the one before. `None` if there is nothing
    /// left.
    pub fn next(&mut self, program: &mut impl Program, root: u32) -> Result<Option<Make>, Error> {
        ensure(self.mode == Mode::Saved, "references are not complete", self.mode as u64, 0)?;
        if !self.making || self.root != root {
            (self.making, self.root, self.first, self.at) = (true, root, root.max(1), 0);
        }
        while self.at == 0 {
            if self.first >= self.nodes.count {
                self.making = false;
                return Ok(None);
            }
            let id = self.first;
            let node = self.node(program, id)?;
            self.first = if root == 0 { id + 1 } else { self.nodes.count };
            if node.is_to_make() {
                self.put(program, id, &Node { state: ON_PATH, up: 0, done: 0, ..node })?;
                self.at = id;
            }
        }
        // Go from one exception to all it holds, down to those that hold none.
        loop {
            let id = self.at;
            let mut node = self.node(program, id)?;
            let holds = self.list(program, node.references)?;
            let mut below = 0;
            while below == 0 && node.done < holds.length {
                let held = self.entry(program, holds, node.done)?;
                node.done += 1;
                let other = if held == 0 { continue } else { self.node(program, held)? };
                if other.is_to_make() {
                    ensure(!other.is(ON_PATH), "exceptions hold each other", held.into(), id.into())?;
                    self.put(program, held, &Node { state: ON_PATH, up: id, done: 0, ..other })?;
                    below = held;
                }
            }
            if below != 0 {
                self.put(program, id, &node)?;
                self.at = below;
                continue;
            }
            ensure(node.is(ON_PATH), "memory does not hold a reference of a fork", id.into(), node.state.into())?;
            self.put(program, id, &Node { state: MADE, ..node })?;
            self.at = node.up;
            return Ok(Some(Make { module: node.module, id }));
        }
    }

    // Scratch memory.

    pub fn take_scratch(&mut self, program: &mut impl Program, bytes: u64) -> Result<u64, Error> {
        self.require(false)?;
        self.scratch.take(program, self.width, bytes)
    }

    pub fn give_back_scratch(&mut self, program: &mut impl Program, at: u64, bytes: u64) -> Result<(), Error> {
        self.require(false)?;
        self.scratch.give_back(program, at, bytes)
    }

    /// How large a chunk had to be for all scratch memory that was taken at one
    /// time.
    pub const fn most_scratch(&self) -> u64 {
        self.scratch.most
    }

    pub fn leave_own_scratch(&mut self, program: &mut impl Program) -> Result<(), Error> {
        self.scratch.leave_own(program)
    }

    /// Leave the references to whoever has the record that names them.
    pub fn leave(&mut self) {
        self.owned = false;
    }

    /// The fork is over.
    pub fn close(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let scratch = self.scratch.release(program);
        if !self.owned {
            // Only what no record names.
            self.chunks.count = 0;
        }
        let chunks = self.chunks.release(program);
        *self = Self::new(self.width);
        chunks.and(scratch)
    }
}

/// Unmap the references that a record names, of `bytes` at `at`.
pub(crate) fn release(program: &mut impl Program, width: Width, record: (u64, u32)) -> Result<(), Error> {
    if record.1 == 0 {
        return Ok(());
    }
    let mut contents = [0; 32];
    program.read(record.0, &mut contents)?;
    let known = contents[..4] == MAGIC && u32_at(&contents, 4) == VERSION;
    ensure(known, "memory does not hold the references of a fork", record.0, 0)?;
    let mut references = References::new(width);
    references.chunks = Chunks { count: u32_at(&contents, 20), last: u64_at(&contents, 24), ..Chunks::EMPTY };
    references.chunks.release(program)
}
