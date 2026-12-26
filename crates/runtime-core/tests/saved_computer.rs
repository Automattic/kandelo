//! Every way to interrupt installing, opening and compacting a saved
//! computer. Each scenario runs once for every call it makes to its host:
//! that call fails, or the power goes there.
use runtime_core::kandelo_image_write::{Content, KandeloImageConfig, KandeloImageWriter, NoContent};
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs::{self, ByteReq};
use runtime_core::saved_computer::{BaseCheck, Options, Outcome, Refusal, SavedComputer, Upgrade};
use runtime_core::vfsi_container::{self, ContainerSections};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard};

#[path = "support/disk_store.rs"]
mod disk_store;
use disk_store::{Bytes, Fault, Kept, Store, Told, reader};
use wasm_posix_shared::Errno;

/// The rootfs is one per process.
static ROOTFS: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ROOTFS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

const MOUNTED: Result<Outcome, Refusal> = Ok(Outcome::Mounted { journaled: true });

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
    let mut writer = KandeloImageWriter::mkfs(KandeloImageConfig::fixed(1 << 16)).unwrap();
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
    contents_with(|_, _| Err(Errno::EIO))
}

/// `source` reads the image, for what no journal holds yet.
fn contents_with(source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    let count = rootfs::read_file_at(b"/file", 0, &mut bytes, source).unwrap();
    bytes.truncate(count);
    while bytes.last() == Some(&b'.') { bytes.pop(); }
    bytes
}

/// Write over all eight bytes, which also a journal of fixed size allows.
fn save(text: &[u8]) {
    try_save(text).unwrap();
}

fn try_save(text: &[u8]) -> Result<(), Errno> {
    let mut bytes = [b'.'; 8];
    bytes[..text.len()].copy_from_slice(text);
    let image = older_image();
    let mut source = reader(&image);
    rootfs::write_file_at(b"/file", 0, &bytes, 0o644, false, &mut source)?;
    rootfs::sync_persistence()
}

/// A computer that starts from an image it still has.
const FROM_IMAGE: Options = Options {
    install: false,
    without_image: false,
    require_existing: false,
    convert_image: true,
    upgrade: None,
    fixed: false,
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

/// Programs run while the host opens and removes files.
#[test]
fn what_programs_save_during_a_compaction_is_kept() {
    let _alone = alone();
    let disk = image();
    for journal in [false, true] {
        for kept in [Kept::All, Kept::Nothing] {
            for stop in 0.. {
                let (store, mut computer) =
                    if journal { with_journal(true, 1, false) } else { installed(&disk, true) };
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
                let options = if journal { EXISTING } else { FROM_DISK };
                let (_computer, result) = store.restart(kept).open(options);
                assert!(result.is_ok(), "{journal}, {kept:?}, {stop}: {result:?}");
                assert_eq!(contents(), format!("round {round}").as_bytes(), "{journal}, {kept:?}, {stop}");
                rootfs::reset();
                if ended && round < stop {
                    assert!(round > 5, "{round}");
                    break;
                }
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

/// A computer that keeps its changes in an older journal.
const JOURNAL: Options = Options { convert_image: false, ..FROM_IMAGE };
const EXISTING: Options = Options { require_existing: true, ..JOURNAL };

fn with_journal(can_flush_names: bool, compactions: usize, fixed: bool) -> (Store, SavedComputer<Store>) {
    let store = Store::new(&older_image(), can_flush_names);
    let (mut computer, result) = store.open(Options { fixed, ..JOURNAL });
    assert_eq!(result, Ok(Outcome::Journal));
    for round in 0..compactions {
        save(format!("round {round}").as_bytes());
        computer.compact().unwrap();
        assert_eq!(store.run(&mut computer), Ok(Outcome::Journal));
    }
    save(b"saved");
    (store, computer)
}

#[test]
fn the_first_journal_is_there_after_somebody_saved() {
    let _alone = alone();
    let image = older_image();
    for fixed in [false, true] {
        let options = Options { fixed, ..JOURNAL };
        for (fault, kept, can_flush_names) in faults() {
            for call in 0.. {
                let store = Store::new(&image, can_flush_names);
                store.fail_at(call, fault);
                let (computer, result) = store.open(options);
                let hit = store.hit();
                let context = format!("{fault:?} at call {call}, then {kept:?}; {result:?}");
                let saved = result.is_ok() && !matches!((hit, fault), (true, Fault::PowerLoss));
                if saved { save(b"saved"); }
                drop(computer);
                let (_computer, result) = store.restart(kept).open(options);
                if !saved && matches!(kept, Kept::Torn) && result == Err(Refusal::NoGeneration) {
                    // A torn first record. Nobody can tell it from a damaged one.
                    continue;
                }
                assert_eq!(result, Ok(Outcome::Journal), "{context}");
                assert_eq!(contents_with(reader(&image)), if saved { &b"saved"[..] } else { b"original" }, "{context}");
                rootfs::reset();
                if !hit { break; }
            }
        }
    }
}

#[test]
fn an_interrupted_journal_keeps_everything_that_was_saved() {
    let _alone = alone();
    // The first journal, one made of it, and one that takes the first slot again.
    for (compactions, fixed) in [(0, false), (1, false), (3, false), (1, true)] {
        let existing = Options { fixed, ..EXISTING };
        let first = with_journal(true, compactions, fixed).0;
        for (fault, kept, can_flush_names) in faults() {
            for call in (0..).step_by(if compactions == 1 { 1 } else { 5 }) {
                let store = first.restart(Kept::All);
                store.state().can_flush_names = can_flush_names;
                let (mut computer, result) = store.open(existing);
                assert_eq!(result, Ok(Outcome::Journal));
                save(b"later");
                store.fail_at(call, fault);
                computer.compact().unwrap();
                let result = store.run(&mut computer);
                let hit = store.hit();
                let context = format!("{compactions}, {fault:?} at call {call}, then {kept:?}; {result:?}");
                if !hit {
                    assert_eq!(result, Ok(Outcome::Journal));
                    assert!(call > 30, "{call} calls");
                }
                if matches!(result, Err(Refusal::Unconfirmed(_))) {
                    assert!(try_save(b"lost").is_err(), "{context}");
                }
                let mut expected = &b"later"[..];
                if matches!(fault, Fault::Fail(_)) && !matches!(result, Err(Refusal::Unconfirmed(_))) {
                    save(b"again");
                    expected = b"again";
                    computer.compact().unwrap();
                    assert_eq!(store.run(&mut computer), Ok(Outcome::Journal), "{context}");
                }
                drop(computer);
                let (_computer, result) = store.restart(kept).open(existing);
                assert_eq!(result, Ok(Outcome::Journal), "{context}");
                assert_eq!(contents(), expected, "{context}");
                rootfs::reset();
                if !hit { break; }
            }
        }
    }
}

#[test]
fn an_interrupted_upgrade_keeps_everything_that_was_saved() {
    let _alone = alone();
    for (compactions, journaled) in [(0, false), (1, false), (1, true)] {
        let first = with_journal(true, compactions, false).0;
        let upgrade = Options {
            upgrade: Some(Upgrade { development: true, journaled }),
            require_existing: !journaled,
            ..JOURNAL
        };
        for (fault, kept, can_flush_names) in faults() {
            for call in (0..).step_by(3) {
                let store = first.restart(Kept::All);
                store.state().can_flush_names = can_flush_names;
                store.fail_at(call, fault);
                let (computer, result) = store.open(upgrade);
                let hit = store.hit();
                let context = format!("{compactions}, {fault:?} at call {call}, then {kept:?}; {result:?}");
                if !hit {
                    assert_eq!(result, Ok(Outcome::Mounted { journaled }), "{context}");
                }
                if result.is_ok() {
                    assert_eq!(contents(), b"saved", "{context}");
                    save(b"later");
                }
                let expected = if result.is_ok() { &b"later"[..] } else { b"saved" };
                drop(computer);
                let store = store.restart(kept);
                let (computer, result) = store.open(EXISTING);
                assert!(result.is_ok(), "{context}; then {result:?}");
                assert_eq!(contents(), expected, "{context}; then {result:?}");
                drop(computer);
                let store = store.restart(Kept::All);
                let (_computer, result) = store.open(upgrade);
                assert!(matches!(result, Ok(Outcome::Mounted { .. })), "{context}; then {result:?}");
                assert_eq!(contents(), expected, "{context}");
                let left = store.file_names();
                let older = |name: &String| name.ends_with(".journal") || name.ends_with(".seal") || !hit && name == "journal";
                assert!(!left.iter().any(older), "{context}: {left:?}");
                rootfs::reset();
                if !hit { break; }
            }
        }
    }
}

/// What the page's check says of the files in `store`.
fn check(store: &Store, image: &[u8]) -> Result<bool, Refusal> {
    let (mut check, mut result) = BaseCheck::start(store.clone(), Sha256::digest(image).into());
    while store.answer_next(|request, told| match told {
        Told::Name(name) => check.name(request, name).unwrap(),
        Told::Answer(answer) => result = check.reply(request, answer).unwrap(),
    }) {}
    result.expect("a check that asks nothing has ended")
}

#[test]
fn the_page_accepts_only_a_computer_that_started_from_its_image() {
    let _alone = alone();
    let volume = image();
    let journal = older_image();
    let compacted = |journaled: bool| {
        if journaled { return with_journal(true, 1, false).0; }
        let (store, mut computer) = installed(&volume, true);
        computer.compact().unwrap();
        assert_eq!(store.run(&mut computer), MOUNTED);
        store
    };
    let computers = [
        (installed(&volume, true).0, &volume, "g0.volume"),
        (compacted(false), &volume, "g1.volume-redo"),
        (with_journal(true, 0, false).0, &journal, "journal"),
        (compacted(true), &journal, "g0.seal"),
    ];
    for (store, image, needed) in computers {
        let store = store.restart(Kept::All);
        let before: Vec<_> = store.file_names().iter().map(|name| (name.clone(), store.contents(name))).collect();
        assert_eq!(check(&store, image), Ok(true), "{before:?}", before = store.file_names());
        // Its records are of another image, which is not the same as having none.
        assert_eq!(check(&store, b"another image"), Err(Refusal::NoGeneration));
        for error in [Errno::EIO, Errno::ENOMEM] {
            for call in 0.. {
                store.fail_at(call, Fault::Fail(error));
                let result = check(&store, image);
                if !store.hit() { break; }
                // Never that it belongs to another image: the page would remove it.
                assert!(!matches!(result, Err(Refusal::NoGeneration)), "{error:?} at call {call}: {result:?}");
            }
        }
        assert!(store.state().open.is_empty());
        for (name, bytes) in before {
            assert_eq!(store.contents(&name), bytes, "the check only reads");
        }
        store.state().names.remove(needed);
        assert_eq!(check(&store, image), Err(Refusal::NoGeneration), "without {needed}");
    }
    let store = Store::new(&[], true);
    assert_eq!(check(&store, &volume), Ok(false));
}

/// An older journal beside records that nobody can read. Its owner may have
/// moved on to a disk that is gone.
#[test]
fn damaged_records_refuse_an_older_journal() {
    let _alone = alone();
    for damaged in [false, true] {
        let store = with_journal(true, 0, false).0.restart(Kept::All);
        for name in ["activation0", "activation1"] {
            store.state().names[name].lock().unwrap().live = vec![9; if damaged { 128 } else { 0 }];
        }
        let expected = if damaged { Err(Refusal::NoGeneration) } else { Ok(Outcome::Journal) };
        assert_eq!(store.open(FROM_IMAGE).1, expected);
        assert_eq!(store.file_names(), ["activation0", "activation1", "journal"]);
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
