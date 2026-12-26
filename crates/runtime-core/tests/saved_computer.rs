//! Every way to interrupt installing, opening and compacting a saved
//! computer. Each scenario runs once for every call it makes to its host:
//! that call fails, or the power goes there.
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs;
use runtime_core::saved_computer::{Mounted, Options, Refusal, SavedComputer};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard};

#[path = "support/disk_store.rs"]
mod disk_store;
use disk_store::{Bytes, Fault, Kept, Store, Told};
use wasm_posix_shared::Errno;

/// The rootfs is one per process.
static ROOTFS: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ROOTFS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

const MOUNTED: Result<Mounted, Refusal> = Ok(Mounted { journaled: true });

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

/// An image with `/file`.
fn image() -> Vec<u8> {
    rootfs::reset();
    let mut source = |_, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/file", 0, b"original", 0o644, true, &mut source).unwrap();
    let volume = Memory::default();
    rootfs::export_volume(volume.clone(), None, source).unwrap();
    rootfs::reset();
    let image = volume.0.lock().unwrap().clone();
    image
}

fn contents() -> Vec<u8> {
    let mut bytes = vec![0; 64];
    let count = rootfs::read_file_at(b"/file", 0, &mut bytes, |_, _| Err(Errno::EIO)).unwrap();
    bytes.truncate(count);
    while bytes.last() == Some(&b'.') { bytes.pop(); }
    bytes
}

/// Write over all eight bytes.
fn save(text: &[u8]) {
    let mut bytes = [b'.'; 8];
    bytes[..text.len()].copy_from_slice(text);
    let mut source = |_, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/file", 0, &bytes, 0o644, false, &mut source).unwrap();
    rootfs::sync_persistence().unwrap();
}

/// A computer that starts from an image it still has.
const FROM_IMAGE: Options = Options {
    install: false,
    without_image: false,
    require_existing: false,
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
    let image = image();
    for (fault, kept, can_flush_names) in faults() {
        for call in 0.. {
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
                Ok(_) => assert_eq!(contents(), b"original", "{context}"),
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

/// Programs run while the host opens and removes files.
#[test]
fn what_programs_save_during_a_compaction_is_kept() {
    let _alone = alone();
    let disk = image();
    for kept in [Kept::All, Kept::Nothing] {
        for stop in 0.. {
            let (store, mut computer) = installed(&disk, true);
            computer.compact().unwrap();
            let mut round = 0;
            loop {
                save(format!("round {round}").as_bytes());
                if round == stop || !store.answer_next(|request, told| match told {
                    Told::Name(name) => computer.name(request, name).unwrap(),
                    Told::Answer(answer) => computer.reply(request, answer).unwrap(),
                }) { break; }
                round += 1;
            }
            let ended = !store.state().done.is_empty();
            drop(computer);
            let (_computer, result) = store.restart(kept).open(FROM_DISK);
            assert!(result.is_ok(), "{kept:?}, {stop}: {result:?}");
            assert_eq!(contents(), format!("round {round}").as_bytes(), "{kept:?}, {stop}");
            rootfs::reset();
            if ended && round < stop {
                assert!(round > 5, "{round}");
                break;
            }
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

/// The record that names an image, or a generation of an older journal. An
/// install begins with the first kind too.
fn older_record(slot: Option<u64>) -> Vec<u8> {
    let mut record = b"KOGA\x01\0\0\0".to_vec();
    let generation = slot.map_or(0, |_| 1);
    for number in [1, generation, slot.map_or(0, |slot| slot + 1)] {
        record.extend_from_slice(&u64::to_le_bytes(number));
    }
    record.extend_from_slice(&[7; 32]);
    record.extend_from_slice(&[if slot.is_some() { 9 } else { 0 }; 32]);
    let digest = Sha256::digest(&record);
    record.extend_from_slice(&digest);
    record
}

/// A computer from before KIFS v3 holds somebody's work. Nothing may take it
/// for an install that stopped and begin again over it.
#[test]
fn a_computer_from_before_kifs_v3_is_refused_and_left_alone() {
    let _alone = alone();
    let image = image();
    let install = Options { install: true, base: Some([7; 32]), ..FROM_IMAGE };
    let existing = Options { require_existing: true, ..FROM_IMAGE };
    let generation = ["g0.journal", "g0.index", "g0.seal"];
    let computers: [(Option<Vec<u8>>, &[&str]); 7] = [
        (None, &["journal"]),
        (Some(older_record(None)), &["journal"]),
        (Some(older_record(Some(0))), &generation),
        (None, &generation[..1]),
        // Records that nobody can read.
        (Some(Vec::new()), &["journal"]),
        (Some(vec![9; 128]), &["journal"]),
        // An upgrade to v3 that stopped.
        (Some(older_record(None)), &["journal", "g0.volume", "g0.volume-redo"]),
    ];
    for (record, files) in computers {
        let store = Store::new(&image, true);
        let mut put = |name: &str, bytes: &[u8]| {
            let file = Bytes { live: bytes.to_vec(), flushed: bytes.to_vec(), last_write: None };
            store.state().names.insert(name.into(), Arc::new(Mutex::new(file)));
        };
        for name in files { put(name, b"somebody's work"); }
        if let Some(record) = &record {
            for name in ["activation0", "activation1"] { put(name, record); }
        }
        let contents = || -> Vec<_> {
            store.file_names().iter().map(|name| (name.clone(), store.contents(name))).collect()
        };
        let before = contents();
        for options in [FROM_IMAGE, FROM_DISK, install, existing] {
            let result = store.open(options).1;
            assert_eq!(result, Err(Refusal::OlderFormat), "{files:?}, {record:?}, {options:?}");
            assert_eq!(contents(), before);
        }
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
