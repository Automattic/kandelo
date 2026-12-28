//! A program and a host for the crate's tests.
#![allow(dead_code)]

use std::collections::BTreeMap;

use process_runtime::{
    Error, Export, Forks, Kind, Make, Module, Operation, OutOfBounds, Program, Reference, References, Source, Step, Width,
};
use wasm_posix_shared::Errno;

pub const PAGE: u64 = 65536;
/// Where the program's own data ends and mappings begin.
pub const MAPPINGS: u64 = 4 * PAGE;
pub const CHANNEL: u64 = 2 * PAGE;
pub const ANCHOR: u64 = CHANNEL - wasm_posix_shared::process_memory::FORK_SAVE_BUFFER_SIZE as u64;

/// The memory of a program. Mappings are never at an address that was used
/// before.
#[derive(Clone)]
pub struct Memory {
    pub bytes: Vec<u8>,
    /// Address and size.
    pub mapped: BTreeMap<u64, u64>,
    /// How many more mappings succeed.
    pub budget: usize,
}

impl Memory {
    pub fn new() -> Self {
        Self { bytes: vec![0; MAPPINGS as usize], mapped: BTreeMap::new(), budget: usize::MAX }
    }

    fn range(&self, at: u64, bytes: usize) -> Result<std::ops::Range<usize>, OutOfBounds> {
        let end = at.checked_add(bytes as u64).filter(|&end| end <= self.bytes.len() as u64);
        end.map(|end| at as usize..end as usize).ok_or(OutOfBounds(at))
    }

    pub fn word(&self, at: u64) -> u32 {
        u32::from_le_bytes(self.bytes[at as usize..][..4].try_into().unwrap())
    }

    pub fn store(&mut self, at: u64, bytes: &[u8]) {
        self.write(at, bytes).unwrap();
    }
}

impl Program for Memory {
    fn read(&self, at: u64, into: &mut [u8]) -> Result<(), OutOfBounds> {
        into.copy_from_slice(&self.bytes[self.range(at, into.len())?]);
        Ok(())
    }

    fn write(&mut self, at: u64, from: &[u8]) -> Result<(), OutOfBounds> {
        let range = self.range(at, from.len())?;
        self.bytes[range].copy_from_slice(from);
        Ok(())
    }

    fn map(&mut self, bytes: u64) -> Result<u64, Errno> {
        assert!(bytes != 0 && bytes.is_multiple_of(PAGE));
        self.budget = self.budget.checked_sub(1).ok_or(Errno::ENOMEM)?;
        let at = self.bytes.len() as u64;
        self.bytes.resize((at + bytes) as usize, 0);
        self.mapped.insert(at, bytes);
        Ok(at)
    }

    fn unmap(&mut self, at: u64, bytes: u64) -> Result<(), Errno> {
        if self.mapped.get(&at) != Some(&bytes) {
            return Err(Errno::EINVAL);
        }
        self.mapped.remove(&at);
        self.bytes[at as usize..][..bytes as usize].fill(0xee);
        Ok(())
    }
}

/// An instance of a module: what the engine has of it.
#[derive(Clone, Default)]
pub struct Instance {
    pub state: u32,
    pub globals: Vec<u64>,
    /// Changed pages of its table 1, with one number for each.
    pub table: BTreeMap<u64, u32>,
    /// The addresses it was given to save to and to restore from.
    pub begun: u64,
}

/// The host: it does what the steps say.
#[derive(Clone)]
pub struct Host {
    pub memory: Memory,
    pub width: Width,
    pub instances: BTreeMap<u32, Instance>,
    pub references: Vec<References>,
    pub calls: Vec<(u32, Export)>,
    /// Make this call leave the module's state as it was.
    pub broken: Option<Export>,
    /// What it did to make references again.
    pub made: Vec<Make>,
    /// Save this reference with every table, and what was read back.
    pub references_in_tables: Option<(Source, u32, u32)>,
    pub found: Vec<Reference>,
}

pub fn module(id: u32) -> Module {
    Module { id, prefix: 40, largest_frame: Some(64) }
}

pub fn replaying(id: u32) -> Module {
    Module { largest_frame: None, ..module(id) }
}

pub fn identity(id: u32) -> [u8; 32] {
    [(id as u8).wrapping_add(1); 32]
}

impl Host {
    pub fn new(width: Width) -> Self {
        Self {
            memory: Memory::new(), width, instances: BTreeMap::new(), references: Vec::new(),
            calls: Vec::new(), broken: None, made: Vec::new(), references_in_tables: None, found: Vec::new(),
        }
    }

    pub fn thread(&mut self, modules: &[Module]) -> Box<Forks> {
        let mut forks = Box::new(Forks::new(self.width, CHANNEL));
        for &module in modules {
            forks.add_module(module).unwrap();
            self.instances.entry(module.id).or_default();
        }
        forks
    }

    pub fn run(&mut self, forks: &mut Forks, operation: Operation) -> Result<(), Error> {
        forks.begin(operation)?;
        self.finish(forks)
    }

    pub fn finish(&mut self, forks: &mut Forks) -> Result<(), Error> {
        let mut answer = 0;
        loop {
            let step = forks.step(&mut self.memory, answer)?;
            if step == Step::Done {
                return Ok(());
            }
            answer = self.perform(forks, step)?;
        }
    }

    pub fn perform(&mut self, forks: &mut Forks, step: Step) -> Result<u32, Error> {
        match step {
            Step::Done => unreachable!(),
            Step::WriteIdentity { module, at } => self.memory.store(at, &identity(module)),
            Step::CheckIdentity { module, at } => {
                let mut found = [0; 32];
                self.memory.read(at, &mut found)?;
                return Ok((found == identity(module)).into());
            }
            Step::References(phase) => {
                self.references.push(phase);
                while phase == References::Make
                    && let Some(make) = forks.make_reference(&mut self.memory, 0)?
                {
                    self.made.push(make);
                }
            }
            Step::AddRecords => {
                let at = forks.reserve_record(&mut self.memory, Kind::ImportedGlobals, 0, 2, 5)?;
                self.memory.store(at, b"hello");
                forks.commit_record(&mut self.memory, at)?;
            }
            Step::Call { module, export, argument } => {
                self.calls.push((module, export));
                return self.call(forks, module, export, argument);
            }
        }
        Ok(0)
    }

    fn call(&mut self, forks: &mut Forks, id: u32, export: Export, argument: u64) -> Result<u32, Error> {
        let mut instance = self.instances[&id].clone();
        match export {
            Export::SaveState | Export::SaveTables => {
                assert_eq!(argument, id.into());
                if export == Export::SaveState {
                    for (index, value) in instance.globals.iter().enumerate() {
                        let owner = index as u32 + 1;
                        let at = forks.reserve_record(&mut self.memory, Kind::Global, id, owner, 16)?;
                        self.memory.store(at + 8, &value.to_le_bytes());
                        forks.commit_record(&mut self.memory, at)?;
                    }
                }
                let at = forks.reserve_record(&mut self.memory, Kind::Table, id, 1, 56)?;
                self.memory.store(at + 4, &forks.changed_pages(id, 1).to_le_bytes());
                if let Some((source, module, detail)) = self.references_in_tables {
                    let id = forks.add_reference(&mut self.memory, source, module, detail)?;
                    self.memory.store(at + 8, &id.to_le_bytes());
                }
                forks.commit_record(&mut self.memory, at)?;
                for ordinal in 0..forks.changed_pages(id, 1) {
                    let page = forks.changed_page(id, 1, ordinal)?;
                    let at = forks.reserve_record(&mut self.memory, Kind::TablePage, id, 1, 28)?;
                    self.memory.store(at, &page.to_le_bytes());
                    let value = instance.table.get(&page).copied().unwrap_or(0);
                    self.memory.store(at + 24, &value.to_le_bytes());
                    forks.commit_record(&mut self.memory, at)?;
                }
            }
            Export::RestoreState | Export::RestoreTables => {
                assert_eq!(argument, id.into());
                if export == Export::RestoreState {
                    for (index, value) in instance.globals.iter_mut().enumerate() {
                        let owner = index as u32 + 1;
                        let at = forks.find_record(&self.memory, Kind::Global, id, owner, 0)?;
                        let mut bytes = [0; 8];
                        self.memory.read(at + 8, &mut bytes)?;
                        *value = u64::from_le_bytes(bytes);
                    }
                }
                let at = forks.find_record(&self.memory, Kind::Table, id, 1, 0)?;
                let mut count = [0; 4];
                self.memory.read(at + 4, &mut count)?;
                if self.references_in_tables.is_some() {
                    let id = self.memory.word(at + 8);
                    self.found.push(forks.reference(&self.memory, id)?);
                }
                for ordinal in 0..u32::from_le_bytes(count) {
                    let at = forks.find_record(&self.memory, Kind::TablePage, id, 1, ordinal)?;
                    let (mut page, mut value) = ([0; 8], [0; 4]);
                    self.memory.read(at, &mut page)?;
                    self.memory.read(at + 24, &mut value)?;
                    let page = u64::from_le_bytes(page);
                    instance.table.insert(page, u32::from_le_bytes(value));
                    forks.mark_table(id, 1, page, 1)?;
                }
            }
            Export::FinishRestore => {}
            Export::UnwindBegin | Export::RewindBegin | Export::AbortBegin => instance.begun = argument,
            Export::UnwindEnd | Export::RewindEnd | Export::AbortEnd => {}
        }
        if self.broken != Some(export) {
            instance.state = match export {
                Export::UnwindBegin => 1,
                Export::RewindBegin => 2,
                Export::AbortBegin => 3,
                Export::UnwindEnd | Export::RewindEnd | Export::AbortEnd => 0,
                _ => instance.state,
            };
        }
        let state = instance.state;
        self.instances.insert(id, instance);
        Ok(state)
    }

    /// Save a frame as an instrumented function does. Returns whether it was
    /// the last one there is room for, or `None` if there was none for it.
    pub fn save(&mut self, forks: &mut Forks, id: u32, function: u32, bytes: u64) -> Option<bool> {
        let reserved = forks.reserve_frame(&mut self.memory, id, bytes).unwrap();
        if reserved == 0 {
            return None;
        }
        let at = reserved & !1;
        self.memory.store(at, &function.to_le_bytes());
        self.memory.store(at + 4, &(function * 10).to_le_bytes());
        self.memory.store(at + 8, &vec![function as u8; bytes as usize - 8]);
        forks.commit_frame(&mut self.memory, id, at).unwrap();
        Some(reserved & 1 != 0)
    }

    pub fn frames(&mut self, forks: &mut Forks) -> Result<Vec<(u32, u32)>, Error> {
        let (mut all, mut some) = (Vec::new(), [Default::default(); 7]);
        loop {
            let count = forks.read_frames(&self.memory, &mut some)?;
            if count == 0 {
                return Ok(all);
            }
            all.extend(some[..count].iter().map(|frame| {
                assert_eq!(frame.call, frame.function.wrapping_mul(10));
                (frame.module, frame.function)
            }));
        }
    }
}

/// Numbers that are the same in each run (SplitMix64).
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ value >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ value >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ value >> 31
    }

    pub fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}
