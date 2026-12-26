//! Every way to interrupt installing, opening and compacting a saved
//! computer. Each scenario runs once for every call it makes to its host:
//! that call fails, or the power goes there.
use runtime_core::kandelo_image_write::{Content, KandeloImageConfig, KandeloImageWriter, NoContent};
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs::{self, ByteReq};
use runtime_core::saved_computer::{DiskHost, Note, Operation, Options, Outcome, Refusal, SavedComputer};
use runtime_core::vfsi_container::{self, ContainerSections};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use wasm_posix_shared::Errno;

/// The rootfs is one per process.
static ROOTFS: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ROOTFS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

const MOUNTED: Result<Outcome, Refusal> = Ok(Outcome::Mounted { journaled: true });

type Names = BTreeMap<String, Arc<Mutex<Bytes>>>;

#[derive(Clone, Default)]
struct Bytes {
    live: Vec<u8>,
    flushed: Vec<u8>,
    last_write: Option<(usize, Vec<u8>)>,
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Fail(Errno),
    PowerLoss,
}

/// What an interrupted disk keeps of what was not flushed.
#[derive(Clone, Copy, Debug)]
enum Kept {
    All,
    Nothing,
    /// The first bytes of the last write to each file.
    Torn,
}

enum Ask {
    Open(String, bool),
    Remove(String),
    List,
    LoadImage,
}

#[derive(Default)]
struct State {
    names: Names,
    flushed_names: Names,
    /// A browser has no way to flush names, and orders them itself.
    can_flush_names: bool,
    open: BTreeMap<u32, String>,
    asked: Vec<(u32, Ask)>,
    handles: u32,
    calls: usize,
    fault: Option<(usize, Fault)>,
    failed: Option<Errno>,
    now: u64,
    image: Vec<u8>,
    done: Vec<(Operation, Result<Outcome, Refusal>)>,
}

#[derive(Clone, Default)]
struct Store(Arc<Mutex<State>>);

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
            Ask::LoadImage => unreachable!("answered by the driver"),
        }
    }
}

impl Store {
    fn new(image: &[u8], can_flush_names: bool) -> Self {
        Self(Arc::new(Mutex::new(State { image: image.to_vec(), can_flush_names, ..State::default() })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// The same disk on the next start.
    fn restart(&self, kept: Kept) -> Self {
        rootfs::reset();
        let state = self.state();
        let names = if matches!(kept, Kept::All) { &state.names } else { &state.flushed_names };
        let names: Names = names.iter().map(|(name, bytes)| {
            let bytes = bytes.lock().unwrap();
            let mut live = if matches!(kept, Kept::All) { bytes.live.clone() } else { bytes.flushed.clone() };
            if let (Kept::Torn, Some((offset, write))) = (kept, &bytes.last_write) {
                let torn = &write[..write.len().min(73)];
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

    fn file_names(&self) -> Vec<String> {
        self.state().names.keys().cloned().collect()
    }

    fn fail_at(&self, call: usize, fault: Fault) {
        let mut state = self.state();
        let start = state.calls;
        state.fault = Some((start + call, fault));
    }

    /// Whether the fault was reached. It does not come back.
    fn hit(&self) -> bool {
        let mut state = self.state();
        let calls = state.calls;
        state.fault.take().is_some_and(|(at, _)| at < calls)
    }

    /// Answer the computer until it asks nothing more; how the operation ended.
    fn run(&self, computer: &mut SavedComputer<Self>) -> Result<Outcome, Refusal> {
        loop {
            let next = self.state().asked.pop();
            let Some((request, ask)) = next else { break };
            let answer = if matches!(ask, Ask::LoadImage) {
                let image = self.state().image.clone();
                rootfs::load_image(image.len() as u64, reader(&image)).map(|_| 0)
            } else {
                if matches!(ask, Ask::List) {
                    for name in self.file_names() {
                        computer.name(request, name.as_bytes()).unwrap();
                    }
                }
                self.state().answer(ask)
            };
            computer.reply(request, answer).unwrap();
        }
        self.state().done.pop().expect("an operation that asks nothing has ended").1
    }

    fn open(&self, options: Options) -> (SavedComputer<Self>, Result<Outcome, Refusal>) {
        let mut computer = SavedComputer::new(self.clone());
        computer.open(options).unwrap();
        let result = self.run(&mut computer);
        (computer, result)
    }
}

impl DiskHost for Store {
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
    fn load_image(&self, request: u32) {
        self.state().asked.push((request, Ask::LoadImage));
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
    fn image_read(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno> {
        reader(&self.state().image)(ByteReq::Image { offset }, bytes)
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
    fn note(&self, _note: Note, text: &str) {
        println!("{text}");
    }
    fn done(&self, operation: Operation, result: Result<Outcome, Refusal>) {
        self.state().done.push((operation, result));
    }
}

fn reader(image: &[u8]) -> impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno> + '_ {
    |request, bytes| {
        let ByteReq::Image { offset } = request else { return Err(Errno::EIO) };
        let rest = image.get(offset as usize..).unwrap_or_default();
        let count = rest.len().min(bytes.len());
        bytes[..count].copy_from_slice(&rest[..count]);
        Ok(count)
    }
}

#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Vec<u8>>>);

impl PositionedStorage for Memory {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.lock().unwrap().len() as u64)
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        bytes.copy_from_slice(&self.0.lock().unwrap()[offset as usize..][..bytes.len()]);
        Ok(())
    }
    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let mut file = self.0.lock().unwrap();
        let end = offset as usize + bytes.len();
        let length = file.len().max(end);
        file.resize(length, 0);
        file[offset as usize..end].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }
    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.lock().unwrap().resize(length as usize, 0);
        Ok(())
    }
}

/// An image in the format before KIFS v3, with `/file`.
fn older_image() -> Vec<u8> {
    let mut writer = KandeloImageWriter::mkfs(KandeloImageConfig::fixed(1 << 20)).unwrap();
    writer.create_file(writer.root(), b"file", 0o644, Content::Bytes(b"original")).unwrap();
    writer.declare_deferred_section().unwrap();
    let image = writer.finish().unwrap().to_vec(&NoContent).unwrap();
    let sections = ContainerSections { lazy_json: b"", archive_json: None, metadata_json: None, kernel_lazy: None };
    vfsi_container::wrap(&image, &sections).unwrap()
}

/// The same as a KIFS v3 volume.
fn image() -> Vec<u8> {
    let older = older_image();
    rootfs::load_image(older.len() as u64, reader(&older)).unwrap();
    let volume = Memory::default();
    rootfs::export_volume(volume.clone(), None, reader(&older)).unwrap();
    rootfs::reset();
    let image = volume.0.lock().unwrap().clone();
    image
}

fn contents() -> Vec<u8> {
    let mut bytes = vec![0; 64];
    let count = rootfs::read_file_at(b"/file", 0, &mut bytes, |_, _| Err(Errno::EIO)).unwrap();
    bytes.truncate(count);
    bytes
}

fn save(text: &[u8]) {
    let mut source = |_: ByteReq, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/file", 0, text, 0o644, true, &mut source).unwrap();
    rootfs::sync_persistence().unwrap();
}

/// A computer that starts from an image it still has.
const FROM_IMAGE: Options = Options {
    install: false,
    without_image: false,
    require_existing: false,
    convert_image: true,
    base: None,
    nosuid: false,
};
const FROM_DISK: Options = Options { without_image: true, ..FROM_IMAGE };

fn faults() -> impl Iterator<Item = (Fault, Kept, bool)> {
    let losses = [Kept::All, Kept::Nothing, Kept::Torn]
        .into_iter()
        .flat_map(|kept| [(Fault::PowerLoss, kept, true), (Fault::PowerLoss, kept, false)]);
    let failures = [Errno::EIO, Errno::ENOSPC].map(|error| (Fault::Fail(error), Kept::All, true));
    losses.chain(failures)
}

#[test]
fn an_interrupted_install_begins_again() {
    let _alone = alone();
    // Converting an older image makes a thousand calls, all of them before the
    // steps that both images share.
    for (image, step) in [(image(), 1), (older_image(), 17)] {
        for (fault, kept, can_flush_names) in faults() {
            for call in (0..).step_by(step) {
                let store = Store::new(&image, can_flush_names);
                store.fail_at(call, fault);
                let (computer, result) = store.open(FROM_IMAGE);
                if !store.hit() {
                    assert_eq!(result, MOUNTED);
                    assert!(call > 20, "{call} calls");
                    break;
                }
                drop(computer);
                let context = format!("{fault:?} at call {call}, then {kept:?}; {result:?}");
                let store = store.restart(kept);
                let (_computer, result) = store.open(FROM_IMAGE);
                assert_eq!(result, MOUNTED, "{context}");
                assert_eq!(contents(), b"original", "{context}");
                rootfs::reset();
            }
        }
    }
}

/// The page moved the image into the first volume and keeps no other copy.
#[test]
fn an_interrupted_install_in_place_is_a_disk_or_says_it_is_unfinished() {
    let _alone = alone();
    let image = image();
    let base = Sha256::digest(&image).into();
    let install = Options { install: true, base: Some(base), ..FROM_IMAGE };
    for (fault, kept, can_flush_names) in faults() {
        for call in 0.. {
            let store = Store::new(&image, can_flush_names);
            let volume = Bytes { live: image.clone(), flushed: image.clone(), last_write: None };
            let volume = Arc::new(Mutex::new(volume));
            {
                let mut state = store.state();
                state.names.insert("g0.volume".into(), volume.clone());
                state.flushed_names.insert("g0.volume".into(), volume);
            }
            store.fail_at(call, fault);
            let (computer, result) = store.open(install);
            if !store.hit() {
                assert_eq!(result, MOUNTED);
                break;
            }
            drop(computer);
            let context = format!("{fault:?} at call {call}, then {kept:?}; {result:?}");
            let store = store.restart(kept);
            let (_computer, result) = store.open(FROM_DISK);
            match result {
                Ok(Outcome::Mounted { .. }) => assert_eq!(contents(), b"original", "{context}"),
                result => assert_eq!(result, Err(Refusal::Unfinished), "{context}"),
            }
            rootfs::reset();
        }
    }
}

fn installed(image: &[u8], can_flush_names: bool) -> (Store, SavedComputer<Store>) {
    let store = Store::new(image, can_flush_names);
    let (computer, result) = store.open(FROM_IMAGE);
    assert_eq!(result, MOUNTED);
    (store, computer)
}

#[test]
fn a_computer_opens_with_what_was_saved_and_a_failed_open_changes_nothing() {
    let _alone = alone();
    let image = image();
    let (store, _computer) = installed(&image, true);
    save(b"saved");
    for error in [Errno::EIO, Errno::ENOSPC, Errno::ENOMEM] {
        for call in 0.. {
            let store = store.restart(Kept::Nothing);
            store.fail_at(call, Fault::Fail(error));
            let (_computer, result) = store.open(FROM_DISK);
            let hit = store.hit();
            if result == MOUNTED {
                assert_eq!(contents(), b"saved");
                if !hit { break; }
                continue;
            }
            // Never that there is no disk: the page would remove it.
            assert!(!matches!(result, Ok(_) | Err(Refusal::Unfinished | Refusal::NoGeneration)),
                "{error:?} at call {call}: {result:?}");
            let (_computer, result) = store.restart(Kept::All).open(FROM_DISK);
            assert_eq!(result, MOUNTED);
            assert_eq!(contents(), b"saved");
        }
    }
}

#[test]
fn an_interrupted_compaction_keeps_everything_that_was_saved() {
    let _alone = alone();
    let image = image();
    for (fault, kept, can_flush_names) in faults() {
        for call in 0.. {
            let (store, mut computer) = installed(&image, can_flush_names);
            save(b"saved");
            store.fail_at(call, fault);
            computer.compact().unwrap();
            let result = store.run(&mut computer);
            if !store.hit() {
                assert_eq!(result, MOUNTED);
                assert!(call > 20, "{call} calls");
                break;
            }
            let context = format!("{fault:?} at call {call}, then {kept:?}; {result:?}");
            let mut expected = &b"saved"[..];
            if matches!(fault, Fault::Fail(_)) && !matches!(result, Err(Refusal::Unconfirmed(_))) {
                // Nothing names the copy that failed, so it takes no space.
                for file in ["g1.volume", "g1.volume-redo", "g1.volume-seal"] {
                    let length = store.state().names.get(file).map_or(0, |file| file.lock().unwrap().live.len());
                    assert!(length == 0 || result.is_ok(), "{context}: {file} has {length} bytes");
                }
                // The computer goes on, and compacts when it is asked again.
                save(b"later");
                expected = b"later";
                computer.compact().unwrap();
                assert_eq!(store.run(&mut computer), MOUNTED, "{context}");
                assert_eq!(contents(), expected, "{context}");
            }
            drop(computer);
            let store = store.restart(kept);
            let (_computer, result) = store.open(FROM_DISK);
            assert_eq!(result, MOUNTED, "{context}");
            assert_eq!(contents(), expected, "{context}");
            rootfs::reset();
        }
    }
}

#[test]
fn compactions_take_turns_in_two_slots_and_leave_no_files() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    for (round, slot) in ["g1", "g0", "g1", "g0"].into_iter().enumerate() {
        let text = format!("round {round}");
        save(text.as_bytes());
        computer.compact().unwrap();
        assert_eq!(store.run(&mut computer), MOUNTED);
        assert_eq!(contents(), text.as_bytes());
        assert_eq!(store.file_names(), [
            "activation0".to_string(), "activation1".into(),
            format!("{slot}.volume"), format!("{slot}.volume-redo"), format!("{slot}.volume-seal"),
        ]);
    }
}

#[test]
fn a_stopped_computer_finishes_what_it_began_and_begins_nothing() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    computer.compact().unwrap();
    assert_eq!(computer.compact(), Ok(()), "a second request joins the first");
    assert!(computer.stop());
    assert_eq!(store.run(&mut computer), Err(Refusal::Stopped));
    assert!(store.state().done.is_empty(), "one operation ends once");
    assert!(!computer.stop());
    assert_eq!(computer.compact(), Err(Errno::ESHUTDOWN));
    assert_eq!(contents(), b"original");
}

#[test]
fn a_damaged_disk_is_refused_and_not_replaced() {
    let _alone = alone();
    let image = image();
    let (store, _computer) = installed(&image, true);
    save(b"saved");
    for name in ["activation", "g0.volume-seal", "g0.volume", "g0.volume-redo"] {
        for missing in [false, true] {
            let store = store.restart(Kept::All);
            let names: Vec<_> = store.file_names().into_iter()
                .filter(|file| file == name || name == "activation" && file.starts_with(name)).collect();
            assert!(!names.is_empty());
            for file in names {
                let mut state = store.state();
                if missing {
                    state.names.remove(&file);
                } else {
                    let file = state.names[&file].clone();
                    file.lock().unwrap().live.truncate(100);
                }
            }
            for options in [FROM_IMAGE, FROM_DISK] {
                let before = store.file_names();
                let (_computer, result) = store.open(options);
                assert!(matches!(result, Err(Refusal::NoGeneration | Refusal::Mount(_))),
                    "{name}, missing: {missing}, {options:?}: {result:?}");
                assert_eq!(store.file_names(), before);
            }
        }
    }
}

/// An older journal beside records that nobody can read. Its owner may have
/// moved on to a disk that is gone.
#[test]
fn damaged_records_refuse_an_older_journal() {
    let _alone = alone();
    for damaged in [false, true] {
        let store = Store::new(&older_image(), true);
        for (name, length) in [("journal", 100), ("activation0", if damaged { 128 } else { 0 })] {
            let bytes = Bytes { live: vec![9; length], flushed: vec![9; length], last_write: None };
            store.state().names.insert(name.into(), Arc::new(Mutex::new(bytes)));
        }
        let expected = if damaged { Err(Refusal::NoGeneration) } else { Ok(Outcome::Journal) };
        assert_eq!(store.open(FROM_IMAGE).1, expected);
        assert_eq!(store.file_names(), ["activation0", "journal"]);
    }
}

#[test]
fn a_reply_must_answer_the_question_that_was_asked() {
    let _alone = alone();
    let store = Store::new(&[], true);
    let mut computer = SavedComputer::new(store.clone());
    computer.open(FROM_DISK).unwrap();
    assert_eq!(computer.open(FROM_DISK), Err(Errno::EBUSY));
    let request = store.state().asked[0].0;
    assert_eq!(computer.reply(request + 1, Err(Errno::ENOENT)), Err(Errno::EINVAL));
    computer.reply(request, Err(Errno::ENOENT)).unwrap();
    assert_eq!(computer.reply(request, Err(Errno::ENOENT)), Err(Errno::EINVAL));
}
