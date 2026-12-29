//! A host's files for a saved computer, in memory. Any call can fail, or be the
//! last before the power goes.
#![allow(dead_code)]
use runtime_core::computer_start::Image;
use runtime_core::rootfs::{self, ByteReq};
use runtime_core::saved_computer::{DiskHost, FileHost, Mounted, Operation, Options, Refusal, SavedComputer, Storage};
use std::collections::BTreeMap;
use std::println;
use std::string::String;
use std::sync::{Arc, Mutex, MutexGuard};
use std::vec::Vec;
use wasm_posix_shared::Errno;

pub type Names = BTreeMap<String, Arc<Mutex<Bytes>>>;

#[derive(Clone, Default)]
pub struct Bytes {
    pub live: Vec<u8>,
    pub flushed: Vec<u8>,
    pub last_write: Option<(usize, Vec<u8>)>,
}

#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Fail(Errno),
    PowerLoss,
}

/// What an interrupted disk keeps of what was not flushed.
#[derive(Clone, Copy, Debug)]
pub enum Kept {
    All,
    Nothing,
    /// The first bytes of the last write to each file.
    Torn,
    /// The last write to each file, and none before it.
    Last,
}

pub enum Ask {
    Open(String, bool),
    Remove(String),
    List,
    Room(u64),
}

#[derive(Default)]
pub struct State {
    pub names: Names,
    pub flushed_names: Names,
    /// A browser has no way to flush names, and orders them itself.
    pub can_flush_names: bool,
    pub open: BTreeMap<u32, String>,
    pub asked: Vec<(u32, Ask)>,
    pub handles: u32,
    pub calls: usize,
    pub fault: Option<(usize, Fault)>,
    pub now: u64,
    pub image: Vec<u8>,
    /// How much of the image was read after it was checked.
    pub image_bytes_read: usize,
    pub done: Vec<(Operation, Result<Mounted, Refusal>)>,
    /// How much longer a file can get. Without it, there is no limit.
    pub room: Option<u64>,
    /// The questions about room, and what the page was told.
    pub asked_room: Vec<u64>,
    pub told: Vec<Storage>,
    /// Storage refuses to write.
    pub full: bool,
    /// What a person is told.
    pub notes: Vec<String>,
}

/// What a host tells the kernel.
pub enum Told<'a> {
    Name(&'a [u8]),
    Answer(Result<u32, Errno>),
}

#[derive(Clone, Default)]
pub struct Store(pub Arc<Mutex<State>>);

impl State {
    fn call(&mut self) -> Result<(), Errno> {
        let at = self.calls;
        self.calls += 1;
        match self.fault {
            Some((fault, Fault::Fail(error))) if fault == at => Err(error),
            Some((fault, Fault::PowerLoss)) if fault <= at => Err(Errno::EIO),
            _ => Ok(()),
        }
    }

    fn file(&mut self, handle: u32) -> Result<Arc<Mutex<Bytes>>, Errno> {
        self.call()?;
        let name = &self.open[&handle];
        Ok(self.names[name].clone())
    }

    fn name_changed(&mut self) {
        if !self.can_flush_names {
            self.flushed_names = self.names.clone();
        }
    }

    fn answer(&mut self, ask: Ask) -> Result<u32, Errno> {
        self.call()?;
        match ask {
            Ask::Open(name, create) => {
                assert!(!self.open.values().any(|open| *open == name), "{name} is open already");
                if !self.names.contains_key(&name) {
                    if !create {
                        return Err(Errno::ENOENT);
                    }
                    self.names.insert(name.clone(), Arc::default());
                    self.name_changed();
                }
                self.handles += 1;
                self.open.insert(self.handles, name);
                Ok(self.handles)
            }
            Ask::Remove(name) => {
                assert!(!self.open.values().any(|open| *open == name), "{name} is still open");
                self.names.remove(&name);
                self.name_changed();
                Ok(0)
            }
            Ask::List => Ok(0),
            Ask::Room(bytes) => {
                self.asked_room.push(bytes);
                if self.room.is_none_or(|room| bytes <= room) { Ok(0) } else { Err(Errno::ENOSPC) }
            }
        }
    }
}

impl Store {
    pub fn new(image: &[u8], can_flush_names: bool) -> Self {
        Self(Arc::new(Mutex::new(State { image: image.to_vec(), can_flush_names, ..State::default() })))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// The same disk on the next start.
    pub fn restart(&self, kept: Kept) -> Self {
        rootfs::reset();
        let state = self.state();
        let names = if matches!(kept, Kept::All) { &state.names } else { &state.flushed_names };
        let names: Names = names.iter().map(|(name, bytes)| {
            let bytes = bytes.lock().unwrap();
            let mut live = if matches!(kept, Kept::All) { bytes.live.clone() } else { bytes.flushed.clone() };
            if let (Kept::Torn | Kept::Last, Some((offset, write))) = (kept, &bytes.last_write) {
                let torn = &write[..if matches!(kept, Kept::Torn) { write.len().min(73) } else { write.len() }];
                live.resize(live.len().max(offset + torn.len()), 0);
                live[*offset..][..torn.len()].copy_from_slice(torn);
            }
            (name.clone(), Arc::new(Mutex::new(Bytes { flushed: live.clone(), live, last_write: None })))
        }).collect();
        Self(Arc::new(Mutex::new(State {
            flushed_names: names.clone(),
            names,
            can_flush_names: state.can_flush_names,
            image: state.image.clone(),
            ..State::default()
        })))
    }

    /// The files as they are now, for a disk of its own.
    pub fn copy(&self) -> Self {
        let state = self.state();
        let names: Names = state.names.iter().map(|(name, bytes)| {
            let live = bytes.lock().unwrap().live.clone();
            (name.clone(), Arc::new(Mutex::new(Bytes { flushed: live.clone(), live, last_write: None })))
        }).collect();
        Self(Arc::new(Mutex::new(State {
            flushed_names: names.clone(),
            names,
            can_flush_names: state.can_flush_names,
            image: state.image.clone(),
            ..State::default()
        })))
    }

    pub fn file_names(&self) -> Vec<String> {
        self.state().names.keys().cloned().collect()
    }

    pub fn fail_at(&self, call: usize, fault: Fault) {
        let mut state = self.state();
        let start = state.calls;
        state.fault = Some((start + call, fault));
    }

    /// Whether the fault was reached. It does not come back.
    pub fn hit(&self) -> bool {
        let mut state = self.state();
        let calls = state.calls;
        state.fault.take().is_some_and(|(at, _)| at < calls)
    }

    /// Answer the next question; a list has a name for each file. False when
    /// nothing was asked.
    pub fn answer_next(&self, mut tell: impl FnMut(u32, Told<'_>)) -> bool {
        let next = self.state().asked.pop();
        let Some((request, ask)) = next else { return false };
        if matches!(ask, Ask::List) {
            for name in self.file_names() {
                tell(request, Told::Name(name.as_bytes()));
            }
        }
        let answer = self.state().answer(ask);
        tell(request, Told::Answer(answer));
        true
    }

    /// Answer the computer until it asks nothing more; how the operation ended.
    pub fn run(&self, computer: &mut SavedComputer<Self>) -> Result<Mounted, Refusal> {
        while self.answer_next(|request, told| match told {
            Told::Name(name) => computer.name(request, name).unwrap(),
            Told::Answer(answer) => computer.reply(request, answer).unwrap(),
        }) {}
        self.state().done.pop().expect("an operation that asks nothing has ended").1
    }

    /// The live contents of a file; empty when there is none.
    pub fn contents(&self, name: &str) -> Vec<u8> {
        self.state().names.get(name).map(|file| file.lock().unwrap().live.clone()).unwrap_or_default()
    }

    pub fn put(&self, name: &str, bytes: &[u8]) {
        let bytes = Bytes { live: bytes.to_vec(), flushed: bytes.to_vec(), last_write: None };
        let file = Arc::new(Mutex::new(bytes));
        let mut state = self.state();
        state.names.insert(name.into(), file.clone());
        state.flushed_names.insert(name.into(), file);
    }

    /// Open the computer, with this store's image unless `options` has none.
    pub fn open(&self, options: Options) -> (SavedComputer<Self>, Result<Mounted, Refusal>) {
        let image = options.image.unwrap_or(Image { length: self.state().image.len() as u64, digest: None });
        let options = Options { image: (!options.without_image).then_some(image), ..options };
        let mut computer = SavedComputer::new(self.clone());
        computer.open(options).unwrap();
        let result = self.run(&mut computer);
        (computer, result)
    }
}

impl FileHost for Store {
    fn open(&self, request: u32, name: &[u8], create: bool) {
        let name = String::from_utf8(name.to_vec()).unwrap();
        self.state().asked.push((request, Ask::Open(name, create)));
    }
    fn remove(&self, request: u32, name: &[u8]) {
        self.state().asked.push((request, Ask::Remove(String::from_utf8(name.to_vec()).unwrap())));
    }
    fn list(&self, request: u32) {
        self.state().asked.push((request, Ask::List));
    }
    fn len(&self, handle: u32) -> Result<u64, Errno> {
        Ok(self.state().file(handle)?.lock().unwrap().live.len() as u64)
    }
    fn read(&self, handle: u32, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let file = self.state().file(handle)?;
        let file = file.lock().unwrap();
        bytes.copy_from_slice(file.live.get(offset as usize..offset as usize + bytes.len()).ok_or(Errno::EIO)?);
        Ok(())
    }
    fn write(&self, handle: u32, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        if self.state().full { return Err(Errno::ENOSPC); }
        let file = self.state().file(handle)?;
        let mut file = file.lock().unwrap();
        let end = offset as usize + bytes.len();
        let length = file.live.len().max(end);
        file.live.resize(length, 0);
        file.live[offset as usize..end].copy_from_slice(bytes);
        file.last_write = Some((offset as usize, bytes.to_vec()));
        Ok(())
    }
    fn flush(&self, handle: u32) -> Result<(), Errno> {
        let file = self.state().file(handle)?;
        let mut file = file.lock().unwrap();
        file.flushed = file.live.clone();
        file.last_write = None;
        Ok(())
    }
    fn truncate(&self, handle: u32, length: u64) -> Result<(), Errno> {
        self.state().file(handle)?.lock().unwrap().live.resize(length as usize, 0);
        Ok(())
    }
    fn close(&self, handle: u32) {
        self.state().open.remove(&handle).expect("closed once");
    }
    fn flush_names(&self) -> Result<(), Errno> {
        let mut state = self.state();
        state.call()?;
        state.flushed_names = state.names.clone();
        Ok(())
    }
    fn note(&self, text: &str) {
        println!("{text}");
        self.state().notes.push(text.to_string());
    }
}

impl DiskHost for Store {
    fn check_image(&self, _: &Image) -> Result<(), Errno> {
        let image = self.state().image.clone();
        rootfs::check_image(image.len() as u64, reader(&image)).map(drop)
    }
    fn image_read(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno> {
        let mut state = self.state();
        let count = reader(&state.image)(ByteReq::Image { offset }, bytes)?;
        state.image_bytes_read += count;
        Ok(count)
    }
    fn room(&self, request: u32, handle: u32, bytes: u64) {
        assert!(self.state().open.contains_key(&handle));
        self.state().asked.push((request, Ask::Room(bytes)));
    }
    fn storage(&self, left: Storage) {
        self.state().told.push(left);
    }
    fn now_ms(&self) -> u64 {
        self.state().now
    }
    fn random(&self, bytes: &mut [u8]) -> Result<(), Errno> {
        bytes.fill(self.state().calls as u8 | 1);
        Ok(())
    }
    fn fence_mappings(&self) -> Result<(), Errno> {
        Ok(())
    }
    fn done(&self, operation: Operation, result: Result<Mounted, Refusal>) {
        self.state().done.push((operation, result));
    }
}

pub fn reader(image: &[u8]) -> impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno> + '_ {
    |request, bytes| {
        let ByteReq::Image { offset } = request else { return Err(Errno::EIO) };
        let rest = image.get(offset as usize..).unwrap_or_default();
        let count = rest.len().min(bytes.len());
        bytes[..count].copy_from_slice(&rest[..count]);
        Ok(count)
    }
}
