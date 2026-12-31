//! Every way to interrupt installing, opening and compacting a saved
//! computer. Each scenario runs once for every call it makes to its host:
//! that call fails, or the power goes there.
use runtime_core::computer_start::Image;
use runtime_core::rootfs;
use runtime_core::saved_computer::{Mounted, Options, Refusal, SavedComputer, Storage};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

#[path = "support/built_image.rs"]
mod built_image;
use built_image::Memory;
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

/// An image with `/file`.
fn image() -> Vec<u8> {
    rootfs::reset();
    let mut source = |_, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/file", 0, b"original", 0o644, true, &mut source).unwrap();
    let volume = Memory::default();
    rootfs::export_volume(volume.clone(), None).unwrap();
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
    image: None,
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

/// The digest that was checked names the image, so it is read only to be copied.
#[test]
fn a_first_start_with_a_digest_reads_the_image_once() {
    let _alone = alone();
    let image = image();
    let digest: [u8; 32] = Sha256::digest(&image).into();
    for (digest, reads) in [(Some(digest), 1), (None, 2)] {
        let store = Store::new(&image, true);
        let image = Image { length: image.len() as u64, digest };
        let (computer, result) = store.open(Options { image: Some(image), ..FROM_IMAGE });
        assert_eq!(result, MOUNTED);
        let read = store.state().image_bytes_read;
        assert_eq!(read, reads * image.length as usize);
        drop(computer);
        rootfs::reset();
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

/// What the files of a computer held after each edit.
struct History {
    trees: Vec<BTreeMap<String, Vec<u8>>>,
    /// The last tree that a sync acknowledged.
    synced: usize,
    round: usize,
}

impl History {
    fn edit(
        &mut self,
        change: impl FnOnce(&mut BTreeMap<String, Vec<u8>>),
        result: Result<(), Errno>,
    ) -> Result<(), Errno> {
        result?;
        let mut tree = self.trees.last().unwrap().clone();
        change(&mut tree);
        self.trees.push(tree);
        Ok(())
    }

    fn write(&mut self, name: String, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let source = |_, _: &mut [u8]| Err(Errno::EIO);
        if !self.trees.last().unwrap().contains_key(&name) {
            let created = rootfs::write_file_at(name.as_bytes(), 0, b"", 0o644, false, source);
            self.edit(|tree| drop(tree.insert(name.clone(), Vec::new())), created.map(drop))?;
        }
        let result = rootfs::write_file_at(name.as_bytes(), offset as i64, bytes, 0o644, false, source);
        self.edit(|tree| {
            let file = tree.entry(name).or_default();
            file.resize(file.len().max(offset + bytes.len()), 0);
            file[offset..][..bytes.len()].copy_from_slice(bytes);
        }, result.map(|count| assert_eq!(count, bytes.len())))
    }

    /// Edits of every kind, then a sync. The small ones stay buffered outside
    /// the tree.
    fn step(&mut self) -> Result<(), Errno> {
        let round = self.round;
        let byte = round as u8;
        self.write(format!("/small{}", round % 40), round % 90, &[byte; 10])?;
        self.write(format!("/big{}", round % 3), round * 1000 % 7000, &vec![byte; 150_000])?;
        self.write(format!("/small{}", (round + 7) % 40), 5000, &[byte; 3])?;
        let (from, to) = (format!("/small{}", (round + 3) % 40), format!("/moved{}", round % 5));
        if self.trees.last().unwrap().contains_key(&from) {
            self.edit(|tree| {
                let file = tree.remove(&from).unwrap();
                tree.insert(to.clone(), file);
            }, rootfs::rename(from.as_bytes(), to.as_bytes()))?;
        }
        if round % 4 == 3 {
            let name = format!("/big{}", round % 3);
            self.edit(|tree| drop(tree.remove(&name)), rootfs::unlink(name.as_bytes()))?;
        }
        rootfs::sync_persistence()?;
        self.synced = self.trees.len() - 1;
        self.round += 1;
        Ok(())
    }

    /// Whether the mounted files are those after the last sync, or after one
    /// of the edits that followed it.
    fn check(&self, context: &str) {
        let source = |_, _: &mut [u8]| Err(Errno::EIO);
        let names: BTreeSet<_> = self.trees.iter().flat_map(|tree| tree.keys()).collect();
        let mut found = BTreeMap::new();
        for name in names {
            let Ok(stat) = rootfs::lstat(name.as_bytes()) else { continue };
            let mut bytes = vec![0; stat.st_size as usize];
            assert_eq!(rootfs::read_file_at(name.as_bytes(), 0, &mut bytes, source), Ok(bytes.len()), "{context}");
            found.insert(name.clone(), bytes);
        }
        assert!(self.trees[self.synced..].contains(&found), "{context}: {:?}", found.keys());
    }
}

/// A full journal goes into the volume while a program waits for its write.
#[test]
fn an_interrupted_checkpoint_keeps_everything_that_was_saved() {
    let _alone = alone();
    let image = image();
    let (store, computer) = installed(&image, true);
    let tree = BTreeMap::from([("/file".to_string(), b"original".to_vec())]);
    let mut history = History { trees: vec![tree], synced: 0, round: 0 };
    let written = |store: &Store| store.contents("g0.volume");
    // The disk before the step that writes the volume. The second time, the
    // older root is in the other slot, and the journal starts with a note.
    let mut full = Vec::new();
    let mut before = written(&store);
    while full.len() < 2 {
        let disk = store.copy();
        let (round, trees) = (history.round, history.trees.last().unwrap().clone());
        history.step().unwrap();
        history.trees.drain(..history.synced);
        history.synced = 0;
        if written(&store) != before {
            before = written(&store);
            full.push((disk, round, trees));
        }
        assert!(history.round < 100);
    }
    history.check("without a fault");
    check_volume("without a fault");
    assert_eq!(store.file_names().len(), 5, "no other generation was made");
    drop(computer);
    drop(store);

    let start = |disk: &Store, round, tree: &BTreeMap<_, _>| {
        let store = disk.restart(Kept::All);
        let (computer, result) = store.open(FROM_DISK);
        assert_eq!(result, MOUNTED);
        (store, computer, History { trees: vec![tree.clone()], synced: 0, round })
    };
    let faults = [Kept::All, Kept::Nothing, Kept::Torn, Kept::Last].map(|kept| (Fault::PowerLoss, kept));
    let faults = [faults.as_slice(), &[(Fault::Fail(Errno::ENOSPC), Kept::All)]].concat();
    for (second, (disk, round, tree)) in full.iter().enumerate() {
        let (store, computer, mut history) = start(disk, *round, tree);
        let before = store.state().calls;
        history.step().unwrap();
        let calls = store.state().calls - before;
        drop(computer);
        // Most of them move blocks that nothing refers to yet.
        let calls = (0..calls).filter(|call| call + 14 >= calls || second == 0 && call % 40 == 0);
        for call in calls {
            for &(fault, kept) in &faults {
                let (store, computer, mut history) = start(disk, *round, tree);
                store.fail_at(call, fault);
                let result = history.step();
                assert!(store.hit());
                let context = format!("{fault:?} at call {call}, then {kept:?}; {result:?}");
                if matches!(fault, Fault::Fail(_)) {
                    history.check(&context);
                    // Unless it is open which root the disk has, programs go
                    // on, and the next edit that needs the room makes it.
                    if rootfs::sync_persistence().is_ok() {
                        history.step().unwrap();
                        history.check(&context);
                        check_volume(&context);
                    }
                }
                drop(computer);
                let store = store.restart(kept);
                let (_computer, result) = store.open(FROM_DISK);
                assert_eq!(result, MOUNTED, "{context}");
                history.check(&context);
                check_volume(&context);
                rootfs::reset();
            }
        }
    }
}

/// A copy checks each block and what the volume counts.
fn check_volume(context: &str) {
    rootfs::export_volume(Memory::default(), None)
        .unwrap_or_else(|error| panic!("{context}: {error:?}"));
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

const MIB: usize = 1 << 20;

/// Write the disk's changes back and let the computer look after its disk.
/// Returns whether it compacted.
fn maintain(store: &Store, computer: &mut SavedComputer<Store>) -> bool {
    rootfs::write_back_volume().unwrap();
    computer.maintain();
    while store.answer_next(|request, told| match told {
        Told::Name(name) => computer.name(request, name).unwrap(),
        Told::Answer(answer) => computer.reply(request, answer).unwrap(),
    }) {}
    let done = store.state().done.pop();
    done.inspect(|(_, result)| assert_eq!(*result, MOUNTED)).is_some()
}

/// Write `size` bytes to `/fill`, and with `old`, that many before them which
/// the disk then has no use for.
fn fill(size: usize, old: usize) {
    let source = |_, _: &mut [u8]| Err(Errno::EIO);
    for (length, byte) in [(old, 1), (size, 2)] {
        let _ = rootfs::unlink(b"/fill");
        for offset in (0..length).step_by(MIB) {
            rootfs::write_file_at(b"/fill", offset as i64, &vec![byte; MIB], 0o644, false, source).unwrap();
        }
    }
    rootfs::sync_persistence().unwrap();
}

#[test]
fn a_disk_asks_for_room_when_it_starts_and_when_it_has_grown() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    assert!(!maintain(&store, &mut computer));
    assert_eq!(store.state().asked_room.len(), 1);
    fill(4 * MIB, 0);
    assert!(!maintain(&store, &mut computer));
    assert_eq!(store.state().asked_room.len(), 1);
    fill(24 * MIB, 0);
    assert!(!maintain(&store, &mut computer));
    assert_eq!(store.state().asked_room.len(), 2);
    assert!(store.state().told.is_empty(), "there is enough");
}

/// Let the computer look after its disk when it says that it is time.
fn tend_after(store: &Store, computer: &mut SavedComputer<Store>, ms: u64) {
    store.state().now += ms;
    computer.tend();
    while store.answer_next(|request, told| match told {
        Told::Name(name) => computer.name(request, name).unwrap(),
        Told::Answer(answer) => computer.reply(request, answer).unwrap(),
    }) {}
}

#[test]
fn changes_are_written_back_soon_and_an_idle_computer_does_nothing() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    // It looks once how much room there is.
    assert_eq!(computer.due_in(), Some(1_000));
    tend_after(&store, &mut computer, 1_000);
    assert_eq!(store.state().asked_room.len(), 1);
    tend_after(&store, &mut computer, 1_000);
    assert_eq!(computer.due_in(), None);

    let write = |byte| {
        let source = |_, _: &mut [u8]| Err(Errno::EIO);
        rootfs::write_file_at(b"/file", 0, &[byte; 8], 0o644, false, source).unwrap();
    };
    // The time counts from the first change, so that constant writing does not
    // put it off.
    write(b'1');
    assert_eq!(computer.due_in(), Some(1_000));
    tend_after(&store, &mut computer, 700);
    write(b'2');
    assert_eq!(computer.due_in(), Some(300));
    assert!(rootfs::has_unwritten_changes());
    tend_after(&store, &mut computer, 300);
    assert!(!rootfs::has_unwritten_changes());
    assert_eq!(computer.due_in(), None);
    let restarted = store.restart(Kept::Nothing);
    // What a program writes itself needs no more work.
    write(b'3');
    rootfs::sync_persistence().unwrap();
    assert_eq!(computer.due_in(), None);
    drop(computer);
    let (_computer, opened) = restarted.open(FROM_DISK);
    assert_eq!(opened, MOUNTED);
    assert_eq!(contents(), b"22222222");
}

#[test]
fn a_failed_write_is_tried_again_and_reported_once() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    tend_after(&store, &mut computer, 1_000);
    let source = |_, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/file", 0, b"changed", 0o644, false, source).unwrap();
    store.state().full = true;
    for _ in 0..3 {
        assert_eq!(computer.due_in().map(|ms| ms <= 1_000), Some(true));
        tend_after(&store, &mut computer, 1_000);
        assert!(rootfs::has_unwritten_changes());
    }
    let notes = |store: &Store| store.state().notes.iter().filter(|note| note.contains("writeback")).count();
    assert_eq!(notes(&store), 1);
    store.state().full = false;
    tend_after(&store, &mut computer, 1_000);
    assert!(!rootfs::has_unwritten_changes());
    assert_eq!(notes(&store), 1);
}

#[test]
fn a_disk_with_little_room_is_compacted_earlier() {
    let _alone = alone();
    for (room, compacts) in [(None, false), (Some(120 * MIB as u64), true)] {
        let (store, mut computer) = installed(&image(), true);
        fill(8 * MIB, 20 * MIB);
        store.state().room = room;
        assert_eq!(maintain(&store, &mut computer), compacts);
        assert!(store.state().told.is_empty());
        let left = rootfs::disk_size().unwrap();
        assert_eq!(left.file < left.live + MIB as u64, compacts, "{left:?}");
        drop(computer);
        rootfs::reset();
    }
}

#[test]
fn a_person_hears_that_storage_runs_out_and_that_there_is_room_again() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    fill(8 * MIB, 20 * MIB);
    // A copy of the disk does not fit any more, so there is none.
    store.state().room = Some(50 * MIB as u64);
    for _ in 0..3 {
        assert!(!maintain(&store, &mut computer));
        assert_eq!(store.state().told, [Storage::Low]);
    }
    assert_eq!(store.state().asked_room.len(), 2, "it does not ask all the time");
    // Somebody deleted another computer.
    store.state().room = None;
    store.state().now += 30_000;
    assert!(!maintain(&store, &mut computer));
    assert_eq!(store.state().told, [Storage::Low, Storage::Enough]);
}

#[test]
fn a_person_hears_that_storage_refused_a_write() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    assert!(!maintain(&store, &mut computer));
    let source = |_, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/more", 0, b"more", 0o644, false, source).unwrap();
    store.state().full = true;
    store.state().room = Some(0);
    assert_eq!(rootfs::sync_persistence(), Err(Errno::ENOSPC));
    computer.maintain();
    while store.answer_next(|request, told| if let Told::Answer(answer) = told {
        computer.reply(request, answer).unwrap()
    }) {}
    assert_eq!(store.state().told, [Storage::Full]);
    // It stays full, though nothing is refused while nothing is written.
    store.state().full = false;
    store.state().now += 30_000;
    assert!(!maintain(&store, &mut computer));
    assert_eq!(store.state().told, [Storage::Full]);
    store.state().room = None;
    store.state().now += 30_000;
    assert!(!maintain(&store, &mut computer));
    assert_eq!(store.state().told, [Storage::Full, Storage::Enough]);
}

#[test]
fn a_request_to_compact_joins_a_look_at_the_disk() {
    let _alone = alone();
    let (store, mut computer) = installed(&image(), true);
    computer.maintain();
    assert_eq!(computer.compact(), Ok(()));
    assert_eq!(store.run(&mut computer), MOUNTED);
    assert_eq!(store.file_names().iter().filter(|name| name.starts_with("g1.")).count(), 3);
    // And a computer that stops waits for the look to end.
    let (store, mut computer) = { drop(computer); rootfs::reset(); installed(&image(), true) };
    computer.maintain();
    assert!(computer.stop());
    assert_eq!(store.run(&mut computer), Err(Refusal::Stopped));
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
