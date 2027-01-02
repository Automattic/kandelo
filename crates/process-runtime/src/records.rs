//! The records in which the program's modules save their globals and tables,
//! and the host what it needs to build them again.
//!
//! They are in chunks of the program's memory, each a mapping of its own. A
//! chunk begins with this header, where P is the size of a pointer:
//!
//! | At | |
//! |---|---|
//! | 0 | `KFMC`, version (2 bytes), flags (2 bytes) |
//! | 8 | address of the first chunk |
//! | 8 + P | of the previous chunk, or 0 |
//! | 8 + 2P | of the next chunk, or 0 |
//! | 8 + 3P | size of the chunk |
//! | 8 + 4P | bytes in use, this header included |
//! | 8 + 5P | number of records (4 bytes), then 4 bytes of 0 |
//!
//! A record is a header of 24 bytes (`KFMR`, version, kind, size with header
//! and padding, size of its contents, module, owner) and its contents. It is
//! part of a chunk once it is committed, and a child reads the chunks only if
//! the first one is sealed, so it never sees half of either.

use wasm_posix_shared::abi;

use crate::{ALIGNMENT, Error, PAGE, Program, Width, end, ensure, fault, map, round_up, u16_at, u32_at, unmap};

const CHUNK_MAGIC: [u8; 4] = abi::KANDELO_FORK_MODULE_STATE_CHUNK_MAGIC;
const RECORD_MAGIC: [u8; 4] = abi::KANDELO_FORK_MODULE_STATE_RECORD_MAGIC;
const FIRST: u16 = abi::KANDELO_FORK_MODULE_STATE_CHUNK_FLAG_ROOT;
const SEALED: u16 = abi::KANDELO_FORK_MODULE_STATE_CHUNK_FLAG_SEALED;
pub(crate) const RECORD_HEADER: u64 = abi::KANDELO_FORK_MODULE_STATE_RECORD_HEADER_SIZE as u64;
const LARGEST_HEADER: usize = 56;

/// What a record holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Kind {
    Module = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_MODULE,
    References = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_REFERENCE_RECIPE,
    Global = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_MUTABLE_GLOBAL,
    Table = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_TABLE,
    TablePage = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_TABLE_PAGE,
    ElementSegments = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_ELEMENT_SEGMENTS,
    DataSegments = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_DATA_SEGMENTS,
    Order = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_REPLAY_EVENTS,
    /// Where an imported global of this module and owner comes from, if the host
    /// cannot make it by itself. The contents are the host's own.
    ImportedGlobals = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_GLOBAL_BINDINGS,
    Stacks = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_ACTIVATION_CONTINUATIONS,
    ImportedTables = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_TABLE_BINDINGS,
    ReferencesPart = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_REFERENCE_RECIPE_SEGMENT,
    OrderPart = abi::KANDELO_FORK_MODULE_STATE_RECORD_KIND_REPLAY_EVENT_SEGMENT,
}

impl Kind {
    pub fn new(number: u16) -> Option<Self> {
        use Kind::*;
        [
            Module, References, Global, Table, TablePage, ElementSegments, DataSegments, Order,
            ImportedGlobals, Stacks, ImportedTables, ReferencesPart, OrderPart,
        ]
        .into_iter()
        .find(|&kind| kind as u16 == number)
    }

    /// Whether several records of one module and owner are of this kind.
    const fn repeats(self) -> bool {
        matches!(self, Self::TablePage | Self::ReferencesPart | Self::OrderPart)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    pub module: u32,
    pub owner: u32,
    /// Its contents.
    pub at: u64,
    pub bytes: u32,
}

impl Record {
    fn is(&self, kind: Kind, module: u32, owner: u32) -> bool {
        (self.kind, self.module, self.owner) == (kind, module, owner)
    }
}

const fn header(width: Width) -> u64 {
    match abi::kandelo_fork_module_state_chunk_header_size(width.bytes() as u8) {
        Some(size) => size as u64,
        None => panic!("no such pointer"),
    }
}

const fn field(width: Width, index: u64) -> u64 {
    8 + index * width.bytes()
}
const NEXT: u64 = 2;
const USED: u64 = 4;
const COUNT: u64 = 5;

/// A chunk as its header describes it.
#[derive(Clone, Copy)]
struct Chunk {
    at: u64,
    flags: u16,
    previous: u64,
    next: u64,
    size: u64,
    used: u64,
}

impl Chunk {
    fn read(program: &impl Program, width: Width, root: u64, at: u64) -> Result<Self, Error> {
        ensure(at != 0 && at.is_multiple_of(PAGE), "records of a fork are at an impossible address", at, root)?;
        let mut bytes = [0; LARGEST_HEADER];
        let bytes = &mut bytes[..header(width) as usize];
        program.read(at, bytes)?;
        let word = |index| width.get(bytes, field(width, index));
        let chunk = Self {
            at,
            flags: u16_at(bytes, 6),
            previous: word(1),
            next: word(NEXT),
            size: word(3),
            used: word(USED),
        };
        let known = bytes[..4] == CHUNK_MAGIC
            && u16_at(bytes, 4) == abi::KANDELO_FORK_MODULE_STATE_ARENA_VERSION
            && word(0) == root
            && (chunk.flags & FIRST != 0) == (at == root)
            && chunk.flags & !(FIRST | SEALED) == 0;
        ensure(known, "memory does not hold the records of a fork", at, root)?;
        let sized = chunk.size != 0
            && chunk.size.is_multiple_of(PAGE)
            && chunk.used >= header(width)
            && chunk.used <= chunk.size
            && chunk.used.is_multiple_of(ALIGNMENT);
        ensure(sized, "records of a fork have an impossible size", at, chunk.used)?;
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
        ensure(next.previous == self.at, "records of a fork are not in order", next.at, next.previous)?;
        Ok(Some(next))
    }
}

/// Goes through the records from the first chunk at `root`. It holds no
/// memory, so any number of them can go through one or several lists.
#[derive(Clone, Copy)]
pub struct RecordCursor {
    width: Width,
    root: u64,
    chunk: u64,
    /// The next record, or 0 before the first.
    at: u64,
}

impl RecordCursor {
    pub const fn new(width: Width, root: u64) -> Self {
        Self { width, root, chunk: root, at: 0 }
    }

    pub fn next(&mut self, program: &impl Program) -> Result<Option<Record>, Error> {
        let mut chunk = Chunk::read(program, self.width, self.root, self.chunk)?;
        if self.at == 0 {
            self.at = chunk.at + header(self.width);
        }
        while self.at >= chunk.at + chunk.used {
            let Some(next) = chunk.next(program, self.width, self.root)? else { return Ok(None) };
            chunk = next;
            self.chunk = chunk.at;
            self.at = chunk.at + header(self.width);
        }
        let at = self.at;
        let mut bytes = [0; RECORD_HEADER as usize];
        program.read(at, &mut bytes)?;
        let kind = Kind::new(u16_at(&bytes, 6)).filter(|_| {
            bytes[..4] == RECORD_MAGIC && u16_at(&bytes, 4) == abi::KANDELO_FORK_MODULE_STATE_RECORD_VERSION
        });
        let kind = kind.ok_or(fault("memory does not hold a record of a fork", at, 0))?;
        let (size, contents) = (u32_at(&bytes, 8), u32_at(&bytes, 12));
        let sized = u64::from(size) == size_of(contents.into())?
            && at + u64::from(size) <= chunk.at + chunk.used;
        ensure(sized, "a record of a fork has an impossible size", at, size.into())?;
        self.at += u64::from(size);
        Ok(Some(Record {
            kind,
            module: u32_at(&bytes, 16),
            owner: u32_at(&bytes, 20),
            at: at + RECORD_HEADER,
            bytes: contents,
        }))
    }
}

/// How much of a chunk a record with `contents` takes.
fn size_of(contents: u64) -> Result<u64, Error> {
    let size = round_up(end(contents, RECORD_HEADER)?, ALIGNMENT)?;
    ensure(size <= u32::MAX.into(), "a record of a fork is too large", 0, contents)?;
    Ok(size)
}

/// Unmap the records that begin at `root`, and the references they name.
pub fn release_records(program: &mut impl Program, width: Width, root: u64) -> Result<(), Error> {
    let mut cursor = RecordCursor::new(width, root);
    while let Some(record) = cursor.next(program)? {
        if record.kind == Kind::References {
            crate::references::release(program, width, (record.at, record.bytes))?;
        }
    }
    release_chunks(program, width, root)
}

fn release_chunks(program: &mut impl Program, width: Width, root: u64) -> Result<(), Error> {
    let mut chunk = Some(Chunk::read(program, width, root, root)?);
    while let Some(here) = chunk {
        chunk = here.next(program, width, root)?;
        unmap(program, here.at, here.size)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Found {
    record: Record,
    ordinal: u32,
    /// Goes on after it.
    cursor: RecordCursor,
}

/// The records of the fork that is under way.
pub struct Records {
    width: Width,
    /// The first chunk, or 0.
    root: u64,
    /// Whether they are unmapped when the fork is over.
    owned: bool,
    sealed: bool,
    /// While records are added: the last chunk, and what its header says.
    chunk: u64,
    size: u64,
    used: u64,
    count: u32,
    /// Its contents are being written; 0 if there is none.
    pending: u64,
    pending_bytes: u64,
    /// A chunk that is mapped for a later record: its address and size.
    spare: (u64, u64),
    found: Option<Found>,
}

impl Records {
    pub const fn new(width: Width) -> Self {
        Self {
            width, root: 0, owned: false, sealed: false, chunk: 0, size: 0, used: 0, count: 0,
            pending: 0, pending_bytes: 0, spare: (0, 0), found: None,
        }
    }

    pub const fn root(&self) -> u64 {
        self.root
    }

    pub const fn is_active(&self) -> bool {
        self.root != 0
    }

    /// Start a new list.
    pub fn create(&mut self, program: &mut impl Program) -> Result<(), Error> {
        *self = Self { owned: true, ..Self::new(self.width) };
        let chunk = map(program, self.width, PAGE)?;
        self.add_chunk(program, chunk)
    }

    /// Read a list that is complete.
    pub fn open(&mut self, program: &impl Program, root: u64, owned: bool) -> Result<(), Error> {
        *self = Self::new(self.width);
        let mut chunk = Some(Chunk::read(program, self.width, root, root)?);
        while let Some(here) = chunk {
            ensure(here.flags & SEALED != 0, "the records of a fork are not complete", here.at, root)?;
            chunk = here.next(program, self.width, root)?;
        }
        let mut cursor = RecordCursor::new(self.width, root);
        while cursor.next(program)?.is_some() {}
        (self.root, self.owned, self.sealed) = (root, owned, true);
        Ok(())
    }

    fn add_chunk(&mut self, program: &mut impl Program, (at, size): (u64, u64)) -> Result<(), Error> {
        let (width, previous) = (self.width, self.chunk);
        let root = if self.root == 0 { at } else { self.root };
        let mut bytes = [0; LARGEST_HEADER];
        let bytes = &mut bytes[..header(width) as usize];
        bytes[..4].copy_from_slice(&CHUNK_MAGIC);
        bytes[4..6].copy_from_slice(&abi::KANDELO_FORK_MODULE_STATE_ARENA_VERSION.to_le_bytes());
        let flags = if root == at { FIRST } else { 0 };
        bytes[6..8].copy_from_slice(&flags.to_le_bytes());
        for (index, value) in [root, previous, 0, size, header(width)].into_iter().enumerate() {
            width.put(bytes, field(width, index as u64), value);
        }
        program.write(at, bytes)?;
        if previous != 0 {
            width.write(program, previous + field(width, NEXT), at)?;
        }
        (self.root, self.chunk, self.size, self.used, self.count) = (root, at, size, header(width), 0);
        Ok(())
    }

    fn writable(&self) -> Result<(), Error> {
        ensure(self.root != 0 && !self.sealed, "no records are being saved", self.root, 0)?;
        ensure(self.pending == 0, "a record is saved within another", self.pending, 0)
    }

    /// Map what a record with `contents` needs after the pending one, so that
    /// its `reserve` cannot fail for want of memory.
    pub fn prepare(&mut self, program: &mut impl Program, contents: u64) -> Result<(), Error> {
        let size = size_of(contents)?;
        let used = end(self.used, if self.pending == 0 { 0 } else { size_of(self.pending_bytes)? })?;
        let chunk = header(self.width) + size;
        if size > self.size.saturating_sub(used) && self.spare.1 < chunk {
            self.release_spare(program)?;
            self.spare = map(program, self.width, chunk)?;
        }
        Ok(())
    }

    /// Room for the contents of a record. It is part of the list once it is
    /// committed.
    pub fn reserve(
        &mut self, program: &mut impl Program, kind: Kind, module: u32, owner: u32, contents: u64,
    ) -> Result<u64, Error> {
        self.writable()?;
        let size = size_of(contents)?;
        if size > self.size - self.used {
            self.prepare(program, contents)?;
            let spare = core::mem::take(&mut self.spare);
            self.add_chunk(program, spare)?;
        }
        let at = self.chunk + self.used;
        let mut bytes = [0; RECORD_HEADER as usize];
        bytes[..4].copy_from_slice(&RECORD_MAGIC);
        bytes[4..6].copy_from_slice(&abi::KANDELO_FORK_MODULE_STATE_RECORD_VERSION.to_le_bytes());
        bytes[6..8].copy_from_slice(&(kind as u16).to_le_bytes());
        for (index, value) in [size as u32, contents as u32, module, owner].into_iter().enumerate() {
            bytes[8 + index * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        program.write(at, &bytes)?;
        (self.pending, self.pending_bytes) = (at + RECORD_HEADER, contents);
        Ok(self.pending)
    }

    /// Add the record whose contents are at `at` to the list.
    pub fn commit(&mut self, program: &mut impl Program, at: u64) -> Result<(), Error> {
        self.commit_with(program, at, self.pending_bytes)
    }

    /// The same for a record that turned out shorter than what it reserved.
    pub fn commit_with(&mut self, program: &mut impl Program, at: u64, contents: u64) -> Result<(), Error> {
        ensure(self.pending != 0 && at == self.pending, "no such record is being saved", at, self.pending)?;
        ensure(contents <= self.pending_bytes, "a record outgrew its room", contents, self.pending_bytes)?;
        let (size, width) = (size_of(contents)?, self.width);
        if contents != self.pending_bytes {
            let mut sizes = [0; 8];
            sizes[..4].copy_from_slice(&(size as u32).to_le_bytes());
            sizes[4..].copy_from_slice(&(contents as u32).to_le_bytes());
            program.write(at - RECORD_HEADER + 8, &sizes)?;
        }
        let padding = size - RECORD_HEADER - contents;
        program.write(at + contents, &[0; ALIGNMENT as usize][..padding as usize])?;
        self.used += size;
        self.count += 1;
        width.write(program, self.chunk + field(width, USED), self.used)?;
        program.write(self.chunk + field(width, COUNT), &self.count.to_le_bytes())?;
        self.pending = 0;
        Ok(())
    }

    /// Give up the record that is being saved.
    pub fn withdraw(&mut self) {
        self.pending = 0;
    }

    /// A whole record.
    pub fn append(
        &mut self, program: &mut impl Program, kind: Kind, owner: u32, contents: &[u8],
    ) -> Result<(), Error> {
        let at = self.reserve(program, kind, 0, owner, contents.len() as u64)?;
        program.write(at, contents)?;
        self.commit(program, at)
    }

    /// The list is complete. The first chunk is marked last, so a child that
    /// finds the mark finds everything.
    pub fn seal(&mut self, program: &mut impl Program) -> Result<(), Error> {
        self.writable()?;
        let mut at = self.chunk;
        loop {
            let chunk = Chunk::read(program, self.width, self.root, at)?;
            program.write(at + 6, &(chunk.flags | SEALED).to_le_bytes())?;
            if at == self.root {
                break;
            }
            at = chunk.previous;
        }
        self.sealed = true;
        self.release_spare(program)
    }

    /// The record of that kind, module and owner at `ordinal`, in the order in
    /// which they were saved.
    pub fn find(
        &mut self, program: &impl Program, kind: Kind, module: u32, owner: u32, ordinal: u32,
    ) -> Result<Record, Error> {
        ensure(self.sealed, "records are read before they are complete", kind as u64, self.root)?;
        let start = RecordCursor::new(self.width, self.root);
        // A program reads its records in the order it saved them, so the next
        // one is mostly right after the last. Where several have one name,
        // they must be counted from the first. A table's pages follow it.
        let (mut cursor, mut skip) = match self.found {
            Some(Found { record, ordinal: last, cursor })
                if record.is(kind, module, owner) && last.checked_add(1) == Some(ordinal) => (cursor, 0),
            Some(Found { record, cursor, .. })
                if ordinal == 0
                    && (!kind.repeats() || kind == Kind::TablePage && record.is(Kind::Table, module, owner)) =>
            {
                (cursor, 0)
            }
            _ => (start, ordinal),
        };
        let mut wrapped = cursor.at == 0;
        loop {
            match cursor.next(program)? {
                Some(record) if record.is(kind, module, owner) => {
                    if skip == 0 {
                        self.found = Some(Found { record, ordinal, cursor });
                        return Ok(record);
                    }
                    skip -= 1;
                }
                Some(_) => {}
                None if !wrapped && ordinal == 0 => (cursor, wrapped) = (start, true),
                None => {
                    let name = u64::from(module) << 32 | u64::from(owner);
                    return Err(fault("a fork did not save this record", kind as u64, name));
                }
            }
        }
    }

    fn release_spare(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let (at, size) = core::mem::take(&mut self.spare);
        if size == 0 { Ok(()) } else { unmap(program, at, size) }
    }

    /// The fork is over.
    pub fn close(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let spare = self.release_spare(program);
        let old = core::mem::replace(self, Self::new(self.width));
        if old.root != 0 && old.owned {
            release_chunks(program, old.width, old.root)?;
        }
        spare
    }

    /// Forget the records without unmapping them. Returns the first chunk.
    pub fn take(&mut self) -> u64 {
        core::mem::replace(self, Self::new(self.width)).root
    }
}
