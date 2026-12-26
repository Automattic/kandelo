//! Which generation a start takes, against a model of the kernel. What real
//! journals hold after an interruption is in `tests/saved_computer.rs`.
use super::*;
use super::super::files::FileHost;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, Waker};
use sha2::{Digest, Sha256};
use std::string::{String, ToString};
use std::sync::Mutex;
use std::{format, vec};

#[path = "../../../tests/support/disk_store.rs"]
mod disk_store;
use disk_store::{Fault as HostFault, Kept, Store, Told};

const BASE: [u8; 32] = [7; 32];
const LIMITS: Limits = Limits { convert: 200, tail: 1000 };
const MODERN: u32 = 4;
const OUTDATED: u32 = 1;

struct World {
    store: Store,
    files: Files<Store>,
    /// The files the kernel took, by name.
    enabled: Mutex<Vec<String>>,
    /// What it says to a file.
    refuse: Mutex<Vec<(&'static str, Fault)>>,
    fail: Mutex<Option<(&'static str, Errno)>>,
    cancelled: Mutex<usize>,
    pressure: bool,
}

impl World {
    fn new() -> Self {
        Self::on(Store::new(&[], true))
    }

    fn on(store: Store) -> Self {
        Self {
            files: Files::new(store.clone()),
            store,
            enabled: Mutex::default(),
            refuse: Mutex::default(),
            fail: Mutex::default(),
            cancelled: Mutex::default(),
            pressure: false,
        }
    }

    fn block<T>(&self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                return value;
            }
            assert!(self.store.answer_next(|request, told| match told {
                Told::Name(name) => self.files.question.lock().name(request, name).unwrap(),
                Told::Answer(answer) => self.files.question.lock().reply(request, answer).unwrap(),
            }));
        }
    }

    fn open(&self) -> Result<Journal<Store>, Refusal> {
        self.block(open(&self.files, self, LIMITS, false))
    }

    /// Open with nothing of an earlier start left but the files.
    fn reopen(&self) -> (Self, Result<Journal<Store>, Refusal>) {
        let world = Self::on(self.store.restart(Kept::All));
        let result = world.open();
        (world, result)
    }

    fn compact(&self, journal: &mut Journal<Store>) -> Result<bool, Refusal> {
        self.block(compact(&self.files, self, journal, &AtomicBool::new(false)))
    }

    /// A journal of `length` bytes that begin with a header for `BASE`.
    fn journal(&self, name: &str, length: usize, fill: u8) {
        self.store.put(name, &journal(length, fill));
    }

    /// Seal what is in a slot.
    fn seal(&self, slot: u64, number: u64, source: Option<Source>) {
        self.block(async {
            let mut journal = self.files.create(&volume_name(slot, "journal")).await.unwrap();
            let mut index = self.files.open(&volume_name(slot, "index")).await.unwrap();
            let mut seal = self.files.create(&volume_name(slot, "seal")).await.unwrap();
            Seal::write(number, BASE, source, &mut journal, index.as_mut(), &mut seal).unwrap();
            self.store.flush_names().unwrap();
        });
    }

    fn generation(&self, slot: u64, number: u64, index: Option<u32>, source: Option<Source>) {
        self.journal(&volume_name(slot, "journal"), 80, number as u8);
        if let Some(version) = index {
            self.store.put(&volume_name(slot, "index"), &index_header(version));
        }
        self.seal(slot, number, source);
    }

    /// Have the records name a sealed generation.
    fn activate(&self, slot: u64, number: u64) {
        self.block(async {
            let seal = self.files.open(&volume_name(slot, "seal")).await.unwrap().unwrap();
            let mut controls = Controls::open(&self.files).await.unwrap();
            controls.prepare().await.unwrap();
            let place = Generation { slot: Some(slot), number };
            let next = controls.next(named(place, BASE, seal.digest().unwrap())).unwrap();
            controls.publish(next).unwrap();
        });
    }

    fn active(&self) -> Option<Generation> {
        let controls = self.block(Controls::open(&self.files)).unwrap();
        controls.current().map(|record| Generation { slot: record.slot, number: record.generation })
    }

    fn refuse(&self, file: &'static str, fault: Fault) {
        self.refuse.lock().unwrap().push((file, fault));
    }

    fn enabled(&self) -> Vec<String> {
        core::mem::take(&mut self.enabled.lock().unwrap())
    }

    fn call(&self, step: &str) -> Result<(), Errno> {
        match *self.fail.lock().unwrap() {
            Some((at, error)) if at == step => Err(error),
            _ => Ok(()),
        }
    }

    fn name(&self, file: &File<Store>) -> String {
        self.store.state().open[&file.handle()].clone()
    }

    fn assert_closed(&self) {
        assert!(self.store.state().open.is_empty(), "{:?}", self.store.state().open);
    }
}

impl Tree<Store> for World {
    fn enable(&self, journal: &File<Store>, _index: Option<(&File<Store>, u64)>) -> Result<(), Fault> {
        let name = self.name(journal);
        let mut refuse = self.refuse.lock().unwrap();
        if let Some(at) = refuse.iter().position(|(file, _)| *file == name) {
            return Err(refuse.remove(at).1);
        }
        self.enabled.lock().unwrap().push(name);
        let mut journal = journal.clone();
        if journal.len().map_err(Fault::Storage)? == 0 {
            journal.save(&self::journal(72, 0)).map_err(Fault::Storage)?;
        }
        Ok(())
    }

    fn convert(&self, source: &File<Store>, target: &File<Store>, index: &File<Store>) -> Result<(), Fault> {
        let fill = *self.store.contents(&self.name(source)).last().unwrap();
        self.files.attempt(|| {
            self.call("convert")?;
            target.clone().save(&journal(80, fill))?;
            index.clone().save(&index_header(MODERN))
        })
    }

    fn prepare(&self, target: &File<Store>) -> Result<(), Errno> {
        self.call("prepare")?;
        target.clone().save(&journal(80, 1))
    }

    fn checkpoint(&self, index: &File<Store>) -> Result<(), Errno> {
        self.call("checkpoint")?;
        index.clone().save(&index_header(MODERN))
    }

    fn activate(&self) -> Result<(), Errno> {
        self.call("activate")
    }

    fn cancel(&self) {
        *self.cancelled.lock().unwrap() += 1;
    }

    fn refuse_writes(&self, _error: Errno) {}

    fn under_pressure(&self) -> bool {
        self.pressure
    }
}

fn journal(length: usize, fill: u8) -> Vec<u8> {
    let mut bytes = vec![fill; length];
    bytes[..4].copy_from_slice(b"KOVL");
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    bytes[8..40].copy_from_slice(&BASE);
    let digest = Sha256::digest(&bytes[..40]);
    bytes[40..72].copy_from_slice(&digest);
    bytes
}

fn index_header(version: u32) -> Vec<u8> {
    let mut bytes = vec![0; CheckpointHeader::BYTES];
    bytes[..4].copy_from_slice(b"KIDX");
    bytes[4..8].copy_from_slice(&version.to_le_bytes());
    bytes[72..80].copy_from_slice(&72u64.to_le_bytes());
    bytes[88..96].copy_from_slice(&1u64.to_le_bytes());
    let empty = Sha256::digest([]);
    let content = if matches!(version, 3 | 4) {
        Sha256::new().chain_update(empty).chain_update(empty).finalize()
    } else {
        empty
    };
    bytes[96..128].copy_from_slice(&content);
    let digest = Sha256::digest(&bytes[..128]);
    bytes[128..].copy_from_slice(&digest);
    bytes
}

fn made_from(slot: u64, length: u64) -> Option<Source> {
    Some(Source { slot: Some(slot), length, digest: None })
}

fn made_from_first(bytes: &[u8]) -> Option<Source> {
    Some(Source { slot: None, length: bytes.len() as u64, digest: Some(Sha256::digest(bytes).into()) })
}

fn place(slot: u64, number: u64) -> Generation {
    Generation { slot: Some(slot), number }
}

#[test]
fn a_new_computer_gets_a_first_journal() {
    let world = World::new();
    let journal = world.open().unwrap();
    assert_eq!(world.enabled(), ["journal"]);
    assert_eq!(journal.place, Generation { slot: None, number: 0 });
    drop(journal);
    assert_eq!(world.active(), Some(Generation { slot: None, number: 0 }));
    world.assert_closed();

    let missing = World::new();
    let result = missing.block(open(&missing.files, &missing, LIMITS, true));
    assert_eq!(result.err(), Some(Refusal::NoGeneration));
    assert!(!missing.store.file_names().contains(&"journal".to_string()));
}

/// Computers from before there were records.
#[test]
fn without_records_the_newest_sealed_generation_is_taken() {
    for numbers in [[2, 3, 1], [1, 2, 3], [3, 1, 2]] {
        let world = World::new();
        world.journal("journal", 90, 9);
        for (slot, number) in numbers.into_iter().enumerate() {
            world.generation(slot as u64, number, None, None);
        }
        let newest = numbers.iter().position(|number| *number == 3).unwrap() as u64;
        // A journal grows after it is sealed.
        world.journal_grows(newest);
        let journal = world.open().unwrap();
        assert_eq!(journal.place, place(newest, 3));
        assert_eq!(world.enabled(), [volume_name(newest, "journal")]);
        drop(journal);
        assert_eq!(world.active(), Some(place(newest, 3)));
        world.assert_closed();
    }
}

#[test]
fn two_generations_with_one_number_are_refused() {
    let world = World::new();
    world.generation(0, 4, None, None);
    world.generation(1, 4, None, None);
    assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
    assert!(world.enabled().is_empty());
    assert_eq!(world.active(), None);
    world.assert_closed();
}

#[test]
fn damaged_files_are_never_an_empty_computer() {
    for files in [&["g0.journal"][..], &["g0.seal"], &["g1.index"], &["g0.journal", "g0.seal", "journal"]] {
        let world = World::new();
        for file in files {
            world.store.put(file, if *file == "journal" { b"" } else { b"torn" });
        }
        let before = world.store.file_names();
        assert_eq!(world.open().err(), Some(Refusal::NoGeneration), "{files:?}");
        assert!(world.enabled().is_empty());
        assert_eq!(world.store.file_names(), before);
        world.assert_closed();
    }
    // The first journal is as good as its header.
    for damage in [0, 5, 20, 60] {
        let world = World::new();
        let mut bytes = journal(90, 3);
        bytes[damage] ^= 1;
        world.store.put("journal", &bytes);
        assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
        assert_eq!(world.active(), None);
    }
}

#[test]
fn the_records_decide_and_nothing_older_replaces_what_they_name() {
    let world = World::new();
    world.journal("journal", 90, 9);
    world.generation(0, 1, None, None);
    world.generation(1, 2, None, None);
    world.store.put("g1.seal", b"torn");
    // Without records the torn seal may have been the latest generation.
    assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
    world.activate(0, 1);
    assert_eq!(world.open().unwrap().place, place(0, 1));

    // A whole newer one was never named, so its compaction did not end.
    world.generation(1, 2, None, None);
    let journal = world.open().unwrap();
    assert_eq!(journal.place, place(0, 1));
    assert_eq!(journal.reusable(), Some(1));
    drop(journal);
    world.enabled();

    // The kernel finds that the named one is damaged.
    world.refuse("g0.journal", Fault::Refused(Errno::EIO));
    assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
    assert!(world.enabled().is_empty());
    // A failure of the host says nothing about the disk.
    world.refuse("g0.journal", Fault::Storage(Errno::EIO));
    assert_eq!(world.open().err(), Some(Refusal::Failed(Errno::EIO)));
    // Its files are gone.
    world.store.state().names.remove("g0.seal");
    assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
    world.assert_closed();
}

#[test]
fn a_source_that_grew_is_newer_than_what_was_made_of_it() {
    // (the source's length now, whether its seal is whole, what is taken)
    for (length, sealed, taken) in [
        (80, true, Some(place(1, 2))),
        (90, true, Some(place(0, 1))),
        (90, false, None),
        (80, false, None),
    ] {
        let world = World::new();
        world.generation(0, 1, None, None);
        world.generation(1, 2, Some(MODERN), made_from(0, 80));
        if length == 90 { world.journal_grows(0); }
        if !sealed { world.store.put("g0.seal", b"torn"); }
        let result = world.open().map(|journal| journal.place);
        assert_eq!(result.ok(), taken, "{length}, {sealed}");
    }
    // What was made of an overtaken generation is overtaken too, and the
    // kernel does not get to choose.
    let world = World::new();
    world.generation(0, 1, None, None);
    world.generation(1, 2, Some(MODERN), made_from(0, 80));
    world.generation(2, 3, Some(MODERN), made_from(1, 80));
    world.journal_grows(0);
    let journal = world.open().unwrap();
    assert_eq!(journal.place, place(0, 1));
    assert_eq!(world.enabled(), ["g0.journal"]);
    // Compacting again takes the slot of the generation it would repeat.
    assert_eq!(journal.reusable(), Some(1));
}

#[test]
fn a_reused_source_slot_is_not_a_source_that_grew() {
    let world = World::new();
    world.generation(1, 5, Some(MODERN), made_from(0, 80));
    world.generation(0, 3, None, None);
    world.journal_grows(0);
    assert_eq!(world.open().unwrap().place, place(1, 5));
}

#[test]
fn a_first_journal_that_changed_is_newer_than_its_copy() {
    let bytes = journal(90, 9);
    for (first, taken) in [
        (Some(&bytes[..]), place(0, 1)),
        (Some(&journal(90, 8)[..]), Generation { slot: None, number: 0 }),
        (Some(&journal(95, 9)[..]), Generation { slot: None, number: 0 }),
        (None, place(0, 1)),
    ] {
        let world = World::new();
        world.generation(0, 1, Some(MODERN), made_from_first(&bytes));
        if let Some(first) = first { world.store.put("journal", first); }
        assert_eq!(world.open().unwrap().place, taken);
        // The record holds from now on.
        world.store.put("journal", &journal(99, 7));
        let (_, result) = world.reopen();
        if taken.slot.is_some() { assert_eq!(result.unwrap().place, taken); }
    }
}

#[test]
fn a_long_first_journal_is_converted_before_the_kernel_takes_it() {
    let world = World::new();
    world.journal("journal", 300, 9);
    let source = world.store.contents("journal");
    let journal = world.open().unwrap();
    assert_eq!(journal.place, place(0, 1));
    assert_eq!(world.enabled(), ["g0.journal"]);
    drop(journal);
    assert_eq!(world.store.contents("journal"), source);
    assert_eq!(world.active(), Some(place(0, 1)));
    world.assert_closed();
}

#[test]
fn a_failed_conversion_leaves_its_source_in_use() {
    for sealed in [false, true] {
        let build = || {
            let world = World::new();
            if sealed {
                world.journal("g0.journal", 300, 5);
                world.store.put("g0.index", &index_header(OUTDATED));
                world.seal(0, 1, None);
            } else {
                world.journal("journal", 300, 5);
            }
            world
        };
        let (source, target) = if sealed { ("g0.journal", "g1.journal") } else { ("journal", "g0.journal") };
        let number = u64::from(sealed);

        // The kernel does not take the copy, or there is no space for one.
        let world = build();
        world.refuse(target, Fault::Refused(Errno::EIO));
        assert_eq!(world.open().unwrap().place.number, number);
        assert_eq!(world.enabled(), [source]);
        assert!(world.store.contents(target).is_empty());
        let world = build();
        *world.fail.lock().unwrap() = Some(("convert", Errno::ENOSPC));
        assert_eq!(world.open().unwrap().place.number, number);

        // The next start converts it.
        *world.fail.lock().unwrap() = None;
        world.enabled();
        assert_eq!(world.open().unwrap().place.number, number + 1);
        assert_eq!(world.enabled(), [target]);

        // Anything else stops the start, and the source stays as it was.
        let world = build();
        let before = world.store.contents(source);
        *world.fail.lock().unwrap() = Some(("convert", Errno::EIO));
        assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
        world.refuse(target, Fault::TooLarge);
        *world.fail.lock().unwrap() = None;
        assert_eq!(world.open().err(), Some(Refusal::Failed(Errno::ENOMEM)));
        assert_eq!(world.store.contents(source), before);
        assert!(world.store.contents(target).is_empty());
        assert_eq!(world.open().unwrap().place.number, number + 1);
        world.assert_closed();
    }
}

#[test]
fn a_journal_that_needs_too_much_memory_is_converted() {
    for sealed in [false, true] {
        let world = World::new();
        let source = if sealed {
            world.generation(0, 1, Some(MODERN), None);
            "g0.journal"
        } else {
            world.journal("journal", 90, 5);
            "journal"
        };
        let number = u64::from(sealed);
        world.refuse(source, Fault::TooLarge);
        assert_eq!(world.open().unwrap().place.number, number + 1);
        world.assert_closed();
        // The copy itself is refused: that does not make the source damaged.
        let target = if sealed { "g2.journal" } else { "g1.journal" };
        let active = if sealed { "g1.journal" } else { "g0.journal" };
        world.refuse(active, Fault::TooLarge);
        world.refuse(target, Fault::Refused(Errno::EIO));
        assert_eq!(world.open().err(), Some(Refusal::Failed(Errno::EIO)));
        assert_eq!(world.active(), Some(place(number, number + 1)));
        world.refuse(active, Fault::TooLarge);
        assert_eq!(world.open().unwrap().place.number, number + 2);
    }
    // An empty journal has nothing to convert.
    let world = World::new();
    world.refuse("journal", Fault::TooLarge);
    assert_eq!(world.open().err(), Some(Refusal::Failed(Errno::ENOMEM)));
}

#[test]
fn a_damaged_index_header_is_refused_before_anything_is_recorded() {
    for damage in [0, 4] {
        let world = World::new();
        world.journal("g0.journal", 300, 5);
        let mut header = index_header(OUTDATED);
        header[damage] ^= 8;
        world.store.put("g0.index", &header);
        world.seal(0, 1, None);
        assert_eq!(world.open().err(), Some(Refusal::NoGeneration));
        assert_eq!(world.active(), None);
        assert!(world.enabled().is_empty());
        world.assert_closed();
    }
}

#[test]
fn conversion_never_writes_over_a_generation_that_may_be_needed() {
    for occupied in 1..=5 {
        let world = World::new();
        for slot in 0..occupied {
            world.journal(&volume_name(slot, "journal"), 300, slot as u8);
            world.store.put(&volume_name(slot, "index"), &index_header(OUTDATED));
            let source = (slot > 0).then(|| made_from(slot - 1, 300).unwrap());
            world.seal(slot, slot + 1, source);
        }
        let newest = volume_name(occupied - 1, "journal");
        let source = world.store.contents(&newest);
        // Interrupted, and tried again.
        world.refuse("none", Fault::TooLarge);
        *world.fail.lock().unwrap() = Some(("convert", Errno::EIO));
        assert!(world.open().is_err());
        *world.fail.lock().unwrap() = None;
        for slot in 0..occupied {
            assert_eq!(world.store.contents(&volume_name(slot, "journal")).len(), 300);
        }
        let journal = world.open().unwrap();
        assert_eq!(journal.place, place(occupied, occupied + 1));
        assert_eq!(world.store.contents(&newest), source);
        // Beyond the ring the generations before the source go.
        let left = (0..=occupied).filter(|slot| !world.store.contents(&volume_name(*slot, "seal")).is_empty());
        let left: Vec<_> = left.collect();
        if occupied >= 3 {
            assert_eq!(left, [occupied - 1, occupied]);
        } else {
            assert_eq!(left.len() as u64, occupied + 1);
        }
        drop(journal);
        let (_, result) = world.reopen();
        assert_eq!(result.unwrap().place, place(occupied, occupied + 1));
    }
}

#[test]
fn compactions_take_the_three_slots_in_turn() {
    let world = World::new();
    world.journal("journal", 90, 5);
    let mut journal = world.open().unwrap();
    for (slot, number) in [(0, 1), (1, 2), (2, 3), (0, 4), (1, 5)] {
        assert_eq!(world.compact(&mut journal), Ok(true));
        assert_eq!(journal.place, place(slot, number));
        // The first journal goes once its copy has a successor.
        assert_eq!(world.store.file_names().contains(&"journal".to_string()), number == 1);
        drop(journal);
        journal = world.open().unwrap();
        assert_eq!(journal.place, place(slot, number));
    }
    drop(journal);
    world.assert_closed();
}

#[test]
fn a_first_journal_that_changed_or_cannot_be_removed_stays() {
    for changed in [false, true] {
        let world = World::new();
        world.journal("journal", 90, 5);
        let mut journal = world.open().unwrap();
        assert_eq!(world.compact(&mut journal), Ok(true));
        if changed { world.journal("journal", 95, 5); }
        assert_eq!(world.compact(&mut journal), Ok(true));
        assert_eq!(world.store.file_names().contains(&"journal".to_string()), changed);
        drop(journal);
        // Emptied, but not removed: the next start does that.
        world.store.put("journal", if changed { b"changed" } else { b"" });
        assert_eq!(world.open().unwrap().place, place(1, 2));
        assert_eq!(world.store.file_names().contains(&"journal".to_string()), changed);
    }
}

#[test]
fn compaction_does_not_take_the_slot_of_its_source() {
    let world = World::new();
    world.generation(1, 2, Some(MODERN), None);
    world.generation(0, 3, Some(MODERN), made_from(1, 80));
    let mut journal = world.open().unwrap();
    assert_eq!(journal.place, place(0, 3));
    let source = world.store.contents("g1.journal");
    assert_eq!(world.compact(&mut journal), Ok(true));
    assert_eq!(journal.place, place(2, 4));
    assert_eq!(world.store.contents("g1.journal"), source);
}

#[test]
fn a_failed_compaction_leaves_its_source_in_use() {
    for step in ["prepare", "checkpoint"] {
        let world = World::new();
        world.generation(0, 1, Some(MODERN), None);
        let mut journal = world.open().unwrap();
        *world.fail.lock().unwrap() = Some((step, Errno::ENOSPC));
        assert_eq!(world.compact(&mut journal), Err(Refusal::Failed(Errno::ENOSPC)));
        assert_eq!(*world.cancelled.lock().unwrap(), usize::from(step == "checkpoint"));
        for file in ["g1.journal", "g1.index", "g1.seal"] {
            assert!(world.store.contents(file).is_empty());
        }
        assert_eq!(journal.place, place(0, 1));
        *world.fail.lock().unwrap() = None;
        assert_eq!(world.compact(&mut journal), Ok(true));
        assert_eq!(journal.place, place(1, 2));
    }
    // Once the kernel may write to the target, nobody may empty it.
    let world = World::new();
    world.generation(0, 1, Some(MODERN), None);
    let mut journal = world.open().unwrap();
    *world.fail.lock().unwrap() = Some(("activate", Errno::EBUSY));
    assert_eq!(world.compact(&mut journal), Err(Refusal::Unconfirmed(Errno::EBUSY)));
    assert!(!world.store.contents("g1.journal").is_empty());
    assert_eq!(*world.cancelled.lock().unwrap(), 0);
}

#[test]
fn a_start_compacts_a_long_tail_unless_the_disk_is_full() {
    for (pressure, tail, full, taken) in [
        (false, 1500, false, place(1, 2)),
        (false, 1500, true, place(0, 1)),
        (false, 500, false, place(0, 1)),
        (true, 0, false, place(1, 2)),
    ] {
        let mut world = World::new();
        world.pressure = pressure;
        world.generation(0, 1, Some(MODERN), None);
        let mut bytes = world.store.contents("g0.journal");
        bytes.resize(bytes.len() + tail, 1);
        world.store.put("g0.journal", &bytes);
        if full { *world.fail.lock().unwrap() = Some(("prepare", Errno::ENOSPC)); }
        assert_eq!(world.open().unwrap().place, taken, "{pressure}, {tail}, {full}");
    }
    let world = World::new();
    world.generation(0, 1, Some(MODERN), None);
    let mut bytes = world.store.contents("g0.journal");
    bytes.resize(2000, 1);
    world.store.put("g0.journal", &bytes);
    *world.fail.lock().unwrap() = Some(("prepare", Errno::EIO));
    assert_eq!(world.open().err(), Some(Refusal::Failed(Errno::EIO)));
}

/// Fail each call to the host once, and lose power at each: a start that ends
/// well has the changes, and another start follows it.
#[test]
fn no_host_failure_makes_a_start_take_something_older() {
    for outdated in [false, true] {
        for (fault, kept) in [
            (HostFault::Fail(Errno::EIO), Kept::All),
            (HostFault::Fail(Errno::ENOSPC), Kept::All),
            (HostFault::PowerLoss, Kept::All),
            (HostFault::PowerLoss, Kept::Nothing),
            (HostFault::PowerLoss, Kept::Torn),
        ] {
            for call in 0.. {
                let world = World::new();
                world.journal("journal", 90, 1);
                world.generation(0, 1, Some(MODERN), None);
                world.journal("g1.journal", if outdated { 300 } else { 100 }, 42);
                world.store.put("g1.index", &index_header(if outdated { OUTDATED } else { MODERN }));
                world.seal(1, 2, made_from(0, 80));
                world.store.fail_at(call, fault);
                let result = world.open();
                let hit = world.store.hit();
                let context = format!("{outdated}, {fault:?} at call {call}, then {kept:?}");
                let newest = |world: &World, journal: &Journal<Store>| {
                    let bytes = world.store.contents(&world.name(&journal.journal));
                    assert_eq!(bytes.last(), Some(&42), "{context}");
                    assert!(journal.place.number >= 2, "{context}");
                };
                match &result {
                    Ok(journal) => newest(&world, journal),
                    // Never that there is nothing to open.
                    Err(refusal) => assert!(hit && *refusal != Refusal::NoGeneration, "{context}: {refusal:?}"),
                }
                drop(result);
                let next = World::on(world.store.restart(kept));
                newest(&next, &next.open().unwrap_or_else(|refusal| panic!("{context}: {refusal:?}")));
                if !hit { break; }
            }
        }
    }
}

impl World {
    fn journal_grows(&self, slot: u64) {
        let name = volume_name(slot, "journal");
        let mut bytes = self.store.contents(&name);
        bytes.extend([1; 10]);
        self.store.put(&name, &bytes);
    }
}
