//! The references a program saves: to functions, exceptions and objects.
//!
//! A child cannot have its parent's references, which belong to the engine of
//! one thread. So the program saves how each of them is made again: a function
//! by its place in a module's list, an object by its type and contents. Each
//! has a number, from 1, and whatever refers to it saves the number. 0 is null.
//!
//! All of it lies in the program's memory from the start. A child finds it at
//! the same addresses, through the contents of the record
//! [`Kind::References`], which has none if the program saved no reference.
//! Most programs save a few or none, for which there is room among the
//! records. The rest is in chunks that name the chunk before them.
//!
//! Objects can refer to each other in circles, and some can only be made from
//! what they refer to. [`References::next`] says, one at a time, what the host
//! does so that each is made after what it needs. How far that is, is noted
//! with each reference. A `vfork` child notes it in its parent's memory, where
//! nothing else reads it.

use wasm_posix_shared::{Errno, abi};

use crate::records::{Kind, Records};
use crate::{Error, PAGE, Program, Width, copy, end, ensure, fault, map, round_up, u16_at, u32_at, u64_at, unmap};

const OWNER: u32 = abi::WPK_FORK_REFERENCE_TRANSACTION_OWNER;
const MAGIC: [u8; 4] = abi::WPK_FORK_REFERENCE_TRANSACTION_MAGIC;
/// Of what the record holds. Versions 1 and 2 were encoded by the host.
const VERSION: u32 = 3;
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
    /// An object in a module's list of those that its instance begins with.
    Root = 2,
    /// The number of an `i31ref`.
    Number = 3,
    Struct = 4,
    Array = 5,
    Exception = 6,
}

impl Source {
    pub fn new(number: u32) -> Option<Self> {
        use Source::*;
        [Function, Root, Number, Struct, Array, Exception].into_iter().find(|&source| source as u32 == number)
    }

    const fn is_object(self) -> bool {
        matches!(self, Self::Struct | Self::Array)
    }
}

/// A saved reference, as far as its host has to know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference {
    pub source: Source,
    pub module: u32,
    /// The place in the module's list, the number, or the layout of what the
    /// object or exception holds.
    pub detail: u32,
}

/// What the host does next to make the saved references again. `id` is the
/// number of the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Make {
    /// Put an object that the module's instance began with where the modules
    /// look for reference `id`.
    Publish { module: u32, ordinal: u32, id: u32 },
    /// Have the module make an object, or an `i31ref`.
    Allocate { module: u32, id: u32 },
    /// Have the module store into an object what may refer to others.
    Fill { module: u32, id: u32 },
    Exception { module: u32, id: u32 },
}

/// An object as a module saves it.
#[derive(Clone, Copy, Debug)]
pub struct Object {
    pub module: u32,
    /// The number of its type and of its layout (`WPK_FORK_GC_CODEC_SECTION`).
    pub ty: u32,
    pub layout: u32,
    pub array: bool,
    /// Address and size of its fields that are not references.
    pub values: (u64, u32),
    /// The list of those that are.
    pub references: u32,
    /// For an object that must be made by the instruction that made it: the
    /// layout of what that took, the numbers and the list of references.
    pub made: Option<(u32, [u64; 2], u32)>,
}

// What is noted with a reference.
/// It is being saved.
const UNFINISHED: u32 = 1;
/// It can be made empty and filled later.
const SHELL: u32 = 2;
/// The rest is of a child, or of another thread, that makes it again.
const REACHED: u32 = 4;
const ON_PATH: u32 = 8;
const MADE: u32 = 16;
const FILLED: u32 = 32;

#[derive(Clone, Copy, Default)]
struct Node {
    source: u32,
    state: u32,
    module: u32,
    detail: u32,
    /// The type of an object or the tag of an exception.
    ty: u32,
    values: u64,
    value_bytes: u32,
    /// The list of all it refers to, and of what must be made before it.
    references: u32,
    needs: u32,
    /// Exceptions are counted from 1.
    index: u32,
    /// On the way through what it refers to: where the way came from, and how
    /// much of the list is done.
    up: u32,
    done: u32,
}

const NODE: usize = 56;

impl Node {
    fn words(&self) -> [u32; NODE / 4] {
        let [low, high] = [self.values as u32, (self.values >> 32) as u32];
        [
            self.source, self.state, self.module, self.detail, self.ty, low, high, self.value_bytes, self.references,
            self.needs, self.index, self.up, self.done, 0,
        ]
    }

    fn from(bytes: &[u8; NODE]) -> Self {
        let word = |index: usize| u32_at(bytes, index * 4);
        Self {
            source: word(0), state: word(1), module: word(2), detail: word(3), ty: word(4), values: u64_at(bytes, 20),
            value_bytes: word(7), references: word(8), needs: word(9), index: word(10), up: word(11), done: word(12),
        }
    }

    fn is(&self, state: u32) -> bool {
        self.state & state != 0
    }

    fn is_object(&self) -> bool {
        Source::new(self.source).is_some_and(Source::is_object)
    }

    /// Whether a module makes it, and has not yet.
    fn is_to_make(&self) -> bool {
        self.source >= Source::Number as u32 && !self.is(MADE)
    }
}

/// Numbers of references, for a frame, a table or an object.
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

/// Where [`References::next`] is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Start,
    Roots,
    Shells,
    /// What can only be made from others, on the way through them.
    Rest,
    Fill,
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
    /// The layouts of modules' objects that the host brought: a chain of the
    /// next one's address, the module, the size and the contents.
    layouts: u64,
    /// The functions, numbers and lists that were saved last, so that a deep
    /// recursion does not save the same ones for each frame.
    recent: [([u32; 3], u32); RECENT],
    recent_lists: [(u32, u32); RECENT],
    scratch: Scratch,
    pass: Pass,
    /// Only what this one needs is made; 0 for all.
    root: u32,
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
            exceptions: 0, unfinished: 0, layouts: 0, recent: [([0; 3], 0); RECENT], recent_lists: [(0, 0); RECENT],
            scratch: Scratch::EMPTY, pass: Pass::Start, root: 0, at: 0,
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

    /// Save a reference. An object or an exception is not complete until it is
    /// defined; until then what refers back to it can already name it.
    pub fn add(
        &mut self, program: &mut impl Program, source: Source, module: u32, detail: u32,
    ) -> Result<u32, Error> {
        self.require(true)?;
        ensure(module < 1 << 28, "a module has an impossible number", module.into(), detail.into())?;
        self.first(program)?;
        let mut node = Node { source: source as u32, module, detail, ..Node::default() };
        let is_whole = matches!(source, Source::Function | Source::Root | Source::Number);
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

    fn unfinished(&mut self, program: &impl Program, id: u32, source: Source) -> Result<Node, Error> {
        self.require(true)?;
        let node = self.node(program, id)?;
        let is_it = node.is(UNFINISHED) && (node.source == Source::Exception as u32) == (source == Source::Exception);
        ensure(is_it, "no such reference is being saved", id.into(), node.source.into())?;
        Ok(Node { source: source as u32, state: node.state & !UNFINISHED, ..node })
    }

    /// Copy `first` and `bytes` at `from`, one after the other, to where a child
    /// finds them.
    fn keep(
        &mut self, program: &mut impl Program, first: &[u8], (from, bytes): (u64, u32),
    ) -> Result<(u64, u32), Error> {
        let whole = first.len() as u64 + u64::from(bytes);
        let size = u32::try_from(whole).map_err(|_| fault("an object is too large", from, whole))?;
        if size == 0 {
            return Ok((0, 0));
        }
        let at = self.chunks.allocate(program, self.width, whole)?;
        program.write(at, first)?;
        copy(program, from, at + first.len() as u64, bytes.into())?;
        Ok((at, size))
    }

    /// What an exception holds: values, and `count` numbers of references.
    pub fn define_exception(
        &mut self, program: &mut impl Program, id: u32, (module, tag, layout): (u32, u32, u32), values: (u64, u32),
        (ids, count): (u64, u32),
    ) -> Result<(), Error> {
        let node = self.unfinished(program, id, Source::Exception)?;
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
        let (values, value_bytes) = self.keep(program, &[], values)?;
        let node = Node { module, detail: layout, ty: tag, values, value_bytes, references, needs: references, ..node };
        self.put(program, id, &node)?;
        self.unfinished -= 1;
        Ok(())
    }

    /// Whether the host brought the layouts of a module's objects.
    pub fn has_layouts(&self, program: &impl Program, module: u32) -> Result<bool, Error> {
        Ok(self.layouts_of(program, module)?.is_some())
    }

    fn layouts_of(&self, program: &impl Program, module: u32) -> Result<Option<(u64, u32)>, Error> {
        let mut at = self.layouts;
        // A damaged chain must not lead around in a circle.
        for _ in 0..=crate::MODULES {
            if at == 0 {
                return Ok(None);
            }
            let mut header = [0; 16];
            program.read(at, &mut header)?;
            if u32_at(&header, 8) == module {
                return Ok(Some((at + 16, u32_at(&header, 12))));
            }
            at = u64_at(&header, 0);
        }
        Err(fault("memory does not hold the layouts of objects", at, module.into()))
    }

    /// Room for the section `WPK_FORK_GC_CODEC_SECTION` of a module, which the
    /// host writes there before the module's first object is defined.
    pub fn add_layouts(&mut self, program: &mut impl Program, module: u32, bytes: u32) -> Result<u64, Error> {
        self.require(true)?;
        let at = self.chunks.allocate(program, self.width, 16 + u64::from(bytes))?;
        let mut header = [0; 16];
        header[..8].copy_from_slice(&self.layouts.to_le_bytes());
        header[8..12].copy_from_slice(&module.to_le_bytes());
        header[12..].copy_from_slice(&bytes.to_le_bytes());
        program.write(at, &header)?;
        self.layouts = at;
        Ok(at + 16)
    }

    fn layout(&self, program: &impl Program, module: u32, id: u32) -> Result<Layout, Error> {
        let section = self.layouts_of(program, module)?;
        let (at, bytes) = section.ok_or(fault("the layouts of a module's objects are missing", module.into(), id.into()))?;
        Layout::read(program, at, bytes, id)
    }

    /// What the object `id` holds.
    pub fn define_object(&mut self, program: &mut impl Program, id: u32, object: &Object) -> Result<(), Error> {
        let source = if object.array { Source::Array } else { Source::Struct };
        let node = self.unfinished(program, id, source)?;
        let layout = self.layout(program, object.module, object.layout)?;
        let same = layout.ty == object.ty && layout.array == object.array;
        ensure(same, "an object has another layout", id.into(), object.layout.into())?;
        let list = self.list(program, object.references)?;
        layout.check(program, object.values, list.length)?;
        let (kind, numbers, made) = object.made.unwrap_or((object.layout, [0; 2], 0));
        let given = object.made.is_some() == layout.needs_made && kind == object.layout;
        ensure(given, "an object does not say how it was made", id.into(), object.layout.into())?;
        let made_list = self.list(program, made)?;
        ensure(made_list.length == layout.made_references, "an object was made from other references", id.into(), made_list.length.into())?;

        let mut words = [0; 16];
        words[..8].copy_from_slice(&numbers[0].to_le_bytes());
        words[8..].copy_from_slice(&numbers[1].to_le_bytes());
        let words = words.get(..layout.made_bytes as usize);
        let words = words.ok_or(fault("an object was made from other numbers", id.into(), layout.made_bytes.into()))?;
        let (values, value_bytes) = self.keep(program, words, object.values)?;
        let references = self.join(program, made_list, list, made, object.references)?;
        let shell = layout.shell;
        let needs = if shell { 0 } else { self.needs(program, &layout, made_list, list, made, object.references)? };
        let state = node.state | if shell { SHELL } else { 0 };
        let node = Node {
            state, module: object.module, detail: object.layout, ty: object.ty, values, value_bytes, references, needs,
            ..node
        };
        self.put(program, id, &node)?;
        self.unfinished -= 1;
        Ok(())
    }

    /// Both lists in one, which may be one of them.
    fn join(
        &mut self, program: &mut impl Program, first: List, second: List, first_id: u32, second_id: u32,
    ) -> Result<u32, Error> {
        if first.length == 0 {
            return Ok(second_id);
        }
        if second.length == 0 {
            return Ok(first_id);
        }
        let length = first.length.checked_add(second.length).ok_or(Error::Errno(Errno::ENOMEM))?;
        let joined = self.begin_list(program, length)?;
        for list in [first, second] {
            for index in 0..list.length {
                let id = self.entry(program, list, index)?;
                self.append(program, joined, id)?;
            }
        }
        self.finish_list(program, joined)
    }

    /// What must be made before the object: all that the instruction takes
    /// that makes it.
    fn needs(
        &mut self, program: &mut impl Program, layout: &Layout, made: List, fields: List, made_id: u32, fields_id: u32,
    ) -> Result<u32, Error> {
        if layout.array {
            // The array has all its elements from the start, or one of them in
            // all its places. The others are made without any.
            let first = match layout.constructor {
                ARRAY_FIXED if made.length == 0 => return Ok(fields_id),
                ARRAY_NEW if made.length == 0 && fields.length != 0 => self.entry(program, fields, 0)?,
                _ => return Ok(made_id),
            };
            let list = self.begin_list(program, 1)?;
            self.append(program, list, first)?;
            return self.finish_list(program, list);
        }
        let mut count = 0;
        for field in 0..layout.fields {
            count += u32::from(layout.field(program, field)?.is_some());
        }
        if count == 0 {
            return Ok(made_id);
        }
        let list = self.begin_list(program, made.length + count)?;
        for index in 0..made.length {
            let id = self.entry(program, made, index)?;
            self.append(program, list, id)?;
        }
        for field in 0..layout.fields {
            if let Some(ordinal) = layout.field(program, field)? {
                let id = self.entry(program, fields, ordinal)?;
                self.append(program, list, id)?;
            }
        }
        self.finish_list(program, list)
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
            opened.put(program, id, &Node { state: node.state & SHELL, up: 0, done: 0, ..node })?;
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

    /// How many bytes of values an object has.
    pub fn value_bytes(&mut self, program: &impl Program, id: u32, module: u32, layout: u32) -> Result<u32, Error> {
        self.require(false)?;
        let node = self.node(program, id)?;
        if node.source == Source::Number as u32 && layout == 0 {
            return Ok(4);
        }
        let same = node.is_object() && (node.module, node.detail) == (module, layout);
        ensure(same, "a reference is another object", id.into(), u64::from(module) << 32 | u64::from(layout))?;
        Ok(node.value_bytes)
    }

    /// Give the module's code the values of an object, at `to`. Returns the
    /// list of its references.
    pub fn load_object(
        &mut self, program: &mut impl Program, id: u32, module: u32, (ty, layout): (u32, u32), array: bool,
        (to, bytes): (u64, u32),
    ) -> Result<u32, Error> {
        let size = self.value_bytes(program, id, module, layout)?;
        ensure(size == bytes, "an object has another size", id.into(), bytes.into())?;
        let node = self.node(program, id)?;
        if node.source == Source::Number as u32 {
            program.write(to, &node.detail.to_le_bytes())?;
            return Ok(0);
        }
        let same = node.ty == ty && (node.source == Source::Array as u32) == array;
        ensure(same, "a reference is another object", id.into(), ty.into())?;
        copy(program, node.values, to, bytes.into())?;
        Ok(node.references)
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

    /// The next step to make reference `root`, or all of them if that is 0.
    /// The host has done the one before. `None` if there is nothing left.
    pub fn next(&mut self, program: &mut impl Program, root: u32) -> Result<Option<Make>, Error> {
        ensure(self.mode == Mode::Saved, "references are not complete", self.mode as u64, 0)?;
        if self.pass == Pass::Start || self.root != root {
            self.root = root;
            if root != 0 {
                self.reach(program, root)?;
            }
            (self.pass, self.at) = (Pass::Roots, 1);
        }
        while self.pass != Pass::Rest && self.at < self.nodes.count {
            let id = self.at;
            let node = self.node(program, id)?;
            self.at += 1;
            if root != 0 && !node.is(REACHED) {
                continue;
            }
            let (is_next, state) = match self.pass {
                Pass::Roots => (node.source == Source::Root as u32 && !node.is(MADE), MADE),
                Pass::Shells => {
                    (node.is_to_make() && (node.source == Source::Number as u32 || node.is(SHELL)), MADE)
                }
                _ => (node.is_object() && !node.is(FILLED), FILLED),
            };
            if is_next {
                self.put(program, id, &Node { state: node.state | state, ..node })?;
                let module = node.module;
                return Ok(Some(match self.pass {
                    Pass::Roots => Make::Publish { module, ordinal: node.detail, id },
                    Pass::Shells => Make::Allocate { module, id },
                    _ => Make::Fill { module, id },
                }));
            }
        }
        match self.pass {
            Pass::Roots => (self.pass, self.at) = (Pass::Shells, 1),
            Pass::Shells => (self.pass, self.at) = (Pass::Rest, 0),
            Pass::Rest => {
                if let Some(make) = self.next_on_path(program)? {
                    return Ok(Some(make));
                }
                (self.pass, self.at) = (Pass::Fill, 1);
            }
            Pass::Start | Pass::Fill => {
                self.pass = Pass::Start;
                return Ok(None);
            }
        }
        self.next(program, root)
    }

    /// Go from one reference to all it needs, down to those that need nothing.
    /// `self.at` is the one the way has come to, or 0.
    fn next_on_path(&mut self, program: &mut impl Program) -> Result<Option<Make>, Error> {
        if self.at == 0 {
            for id in 1..self.nodes.count {
                let node = self.node(program, id)?;
                if node.is_to_make() && (self.root == 0 || node.is(REACHED)) {
                    self.put(program, id, &Node { state: node.state | ON_PATH, up: 0, done: 0, ..node })?;
                    self.at = id;
                    break;
                }
            }
        }
        while self.at != 0 {
            let id = self.at;
            let mut node = self.node(program, id)?;
            let needs = self.list(program, node.needs)?;
            let mut below = 0;
            while below == 0 && node.done < needs.length {
                let need = self.entry(program, needs, node.done)?;
                node.done += 1;
                if need == 0 {
                    continue;
                }
                let other = self.node(program, need)?;
                if other.is_to_make() {
                    ensure(!other.is(ON_PATH), "objects need each other to be made", need.into(), id.into())?;
                    self.put(program, need, &Node { state: other.state | ON_PATH, up: id, done: 0, ..other })?;
                    below = need;
                }
            }
            if below != 0 {
                self.put(program, id, &node)?;
                self.at = below;
                continue;
            }
            ensure(node.is(ON_PATH), "memory does not hold a reference of a fork", id.into(), node.state.into())?;
            node.state = node.state & !ON_PATH | MADE;
            self.put(program, id, &node)?;
            self.at = node.up;
            let module = node.module;
            return Ok(Some(match node.source == Source::Exception as u32 {
                true => Make::Exception { module, id },
                false => Make::Allocate { module, id },
            }));
        }
        Ok(None)
    }

    /// Note what can be reached from `root`.
    fn reach(&mut self, program: &mut impl Program, root: u32) -> Result<(), Error> {
        let node = self.node(program, root)?;
        self.put(program, root, &Node { state: node.state | REACHED, up: 0, done: 0, ..node })?;
        let mut at = root;
        while at != 0 {
            let mut node = self.node(program, at)?;
            let references = self.list(program, node.references)?;
            let mut below = 0;
            while below == 0 && node.done < references.length {
                let id = self.entry(program, references, node.done)?;
                node.done += 1;
                if id == at {
                    continue;
                }
                let other = if id == 0 { continue } else { self.node(program, id)? };
                if !other.is(REACHED) {
                    self.put(program, id, &Node { state: other.state | REACHED, up: at, done: 0, ..other })?;
                    below = id;
                }
            }
            self.put(program, at, &node)?;
            at = if below == 0 { node.up } else { below };
        }
        Ok(())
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

/// One layout of a module's objects, as `crates/fork-instrument` writes it
/// (`module_gc_codec.rs`).
#[derive(Clone, Copy)]
struct Layout {
    ty: u32,
    array: bool,
    constructor: u8,
    /// It cannot be made from its contents alone.
    needs_made: bool,
    shell: bool,
    /// Of a struct's values, or of one element.
    bytes: u32,
    /// Where its fields are, and how many.
    at: u64,
    fields: u32,
    /// For `array.new_fixed`, its length.
    length: u32,
    made_bytes: u32,
    made_references: u32,
}

const ARRAY_NEW: u8 = 2;
const ARRAY_FIXED: u8 = 4;
const ARRAY: u8 = 2;
const NEEDS_MADE: u16 = 1;
const IS_SHELL: u16 = 2;
const IS_REFERENCE: u8 = 4;
const IS_NEEDED: u8 = 8;

const LAYOUT: usize = abi::WPK_FORK_GC_CODEC_LAYOUT_RECORD_SIZE as usize;
const FIELD: usize = abi::WPK_FORK_GC_CODEC_FIELD_RECORD_SIZE as usize;
const LAYOUTS: usize = abi::WPK_FORK_GC_CODEC_HEADER_SIZE as usize;

impl Layout {
    fn read(program: &impl Program, at: u64, bytes: u32, id: u32) -> Result<Self, Error> {
        let mut header = [0; LAYOUTS];
        program.read(at, &mut header)?;
        let (layouts, fields) = (u32_at(&header, 8), u32_at(&header, 12));
        let size = LAYOUTS as u64 + u64::from(layouts) * LAYOUT as u64 + u64::from(fields) * FIELD as u64;
        let known = header[..4] == abi::WPK_FORK_GC_CODEC_MAGIC
            && u16_at(&header, 4) == abi::WPK_FORK_GC_CODEC_VERSION
            && u64::from(bytes) == size;
        ensure(known, "memory does not hold the layouts of objects", at, size)?;
        ensure(id != 0 && id <= layouts, "there is no such layout of an object", id.into(), layouts.into())?;
        let mut record = [0; LAYOUT];
        program.read(at + (LAYOUTS + (id - 1) as usize * LAYOUT) as u64, &mut record)?;
        let word = |at: usize| u32_at(&record, at);
        let (first, count, flags) = (word(16), word(20), u16_at(&record, 10));
        let within = first.checked_add(count).is_some_and(|end| end <= fields);
        ensure(word(0) == id && within, "the layout of an object is damaged", id.into(), first.into())?;
        Ok(Self {
            ty: word(4),
            array: record[8] == ARRAY,
            constructor: record[9],
            needs_made: flags & NEEDS_MADE != 0,
            shell: flags & IS_SHELL != 0,
            bytes: word(12),
            at: at + LAYOUTS as u64 + u64::from(layouts) * LAYOUT as u64 + u64::from(first) * FIELD as u64,
            fields: count,
            length: word(32),
            made_bytes: word(36),
            made_references: word(40),
        })
    }

    fn raw_field(&self, program: &impl Program, index: u32) -> Result<[u8; FIELD], Error> {
        let mut record = [0; FIELD];
        program.read(self.at + u64::from(index) * FIELD as u64, &mut record)?;
        Ok(record)
    }

    /// The place among a struct's references of a field that it can only be
    /// made with.
    fn field(&self, program: &impl Program, index: u32) -> Result<Option<u32>, Error> {
        let record = self.raw_field(program, index)?;
        Ok((record[1] & IS_NEEDED != 0).then(|| u32_at(&record, 8)))
    }

    /// Whether an object of this layout has these values and as many
    /// references.
    fn check(&self, program: &impl Program, values: (u64, u32), references: u32) -> Result<(), Error> {
        let mut count = 0;
        for index in 0..self.fields {
            count += u64::from(self.raw_field(program, index)?[1] & IS_REFERENCE != 0);
        }
        let mut bytes = self.bytes.into();
        if self.array {
            let mut length = [0; 4];
            ensure(values.1 >= 4, "an array has no length", values.0, values.1.into())?;
            program.read(values.0, &mut length)?;
            let length = u32::from_le_bytes(length);
            let fixed = self.constructor == ARRAY_FIXED;
            ensure(!fixed || length == self.length, "an array has another length", length.into(), self.length.into())?;
            bytes = 4 + if count == 0 { u64::from(length) * u64::from(self.bytes) } else { 0 };
            count *= u64::from(length);
        }
        let same = (bytes, count) == (values.1.into(), references.into());
        ensure(same, "an object does not fit its layout", values.1.into(), references.into())
    }
}
