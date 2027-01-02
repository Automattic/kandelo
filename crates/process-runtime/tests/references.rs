//! References to functions and exceptions across a fork.
mod common;

use std::collections::BTreeMap;

use common::{ANCHOR, Host, PAGE, Random, module};
use process_runtime::{Error, Fault, Forks, Kind, Make, Operation, Program, RecordCursor, Source, Width, release_records};
use wasm_posix_shared::Errno;

const WIDTHS: [Width; 2] = [Width::W32, Width::W64];
/// Memory of the program's own that these tests save values from and load
/// them to.
const VALUES: u64 = 64;

fn what<T>(result: Result<T, Error>) -> &'static str {
    match result.err().expect("this should fail") {
        Error::Fault(Fault { what, .. }) => what,
        Error::Errno(errno) => panic!("{errno:?}"),
    }
}

fn stack(host: &Host) -> u64 {
    let mut bytes = [0; 8];
    host.memory.read(ANCHOR, &mut bytes[..host.width.bytes() as usize]).unwrap();
    u64::from_le_bytes(bytes)
}

fn saving(width: Width) -> (Host, Box<Forks>) {
    let mut host = Host::new(width);
    let mut forks = host.thread(&[module(0), module(7)]);
    host.run(&mut forks, Operation::Save).unwrap();
    (host, forks)
}

fn list(host: &mut Host, forks: &mut Forks, ids: &[u32]) -> u32 {
    if ids.is_empty() {
        return 0;
    }
    let list = forks.begin_list(&mut host.memory, ids.len() as u32).unwrap();
    for &id in ids {
        forks.append_to_list(&mut host.memory, list, id).unwrap();
    }
    forks.finish_list(&mut host.memory, list).unwrap()
}

fn listed(host: &Host, forks: &mut Forks, list: u32, length: u32) -> Vec<u32> {
    let ids = (0..length).map(|index| forks.in_list(&host.memory, list, index).unwrap()).collect();
    if list != 0 {
        assert_eq!(what(forks.in_list(&host.memory, list, length)), "a list of references is shorter");
    }
    ids
}

/// The child of a fork whose stack is one frame, before it makes anything.
fn child(host: &mut Host, forks: &mut Forks) -> (Host, Box<Forks>) {
    host.save(forks, 0, 5, 24);
    host.run(forks, Operation::Seal).unwrap();
    let mut child = Host { memory: host.memory.clone(), ..Host::new(host.width) };
    let its = child.thread(&[module(0), module(7)]);
    (child, its)
}

fn make_all(host: &mut Host, forks: &mut Forks, root: u32) -> Vec<Make> {
    let mut steps = Vec::new();
    while let Some(step) = forks.make_reference(&mut host.memory, root).unwrap() {
        steps.push(step);
    }
    steps
}

/// Define the exception `id` of module `module`, which holds `values` and `ids`.
fn define(host: &mut Host, forks: &mut Forks, id: u32, module: u32, values: &[u8], ids: &[u32]) {
    host.memory.store(VALUES, values);
    for (index, id) in ids.iter().enumerate() {
        host.memory.store(VALUES + 64 + index as u64 * 4, &id.to_le_bytes());
    }
    let holds = (VALUES + 64, ids.len() as u32);
    forks.define_exception(&mut host.memory, id, (module, 1, 0), (VALUES, values.len() as u32), holds).unwrap();
}

#[test]
fn a_child_finds_what_its_parent_saved() {
    for width in WIDTHS {
        let (mut host, mut forks) = saving(width);
        let memory = &mut host.memory;
        let function = forks.add_reference(memory, Source::Function, 7, 3).unwrap();
        let other = forks.add_reference(memory, Source::Function, 0, 3).unwrap();
        let third = forks.add_reference(memory, Source::Function, 7, 9).unwrap();
        // The same function again is the same reference.
        assert_eq!(forks.add_reference(memory, Source::Function, 7, 3).unwrap(), function);
        assert_ne!(function, other);
        let one = list(&mut host, &mut forks, &[function, 0, third]);
        let two = list(&mut host, &mut forks, &[other]);
        assert_eq!(list(&mut host, &mut forks, &[function, 0, third]), one);

        let memory = &mut host.memory;
        let exception = forks.add_reference(memory, Source::Exception, 0, 0).unwrap();
        memory.store(VALUES, b"sixteen bytes ab");
        memory.store(VALUES + 16, &third.to_le_bytes());
        memory.store(VALUES + 20, &function.to_le_bytes());
        forks.define_exception(memory, exception, (7, 2, 40), (VALUES, 16), (VALUES + 16, 2)).unwrap();

        let (mut child, mut its) = child(&mut host, &mut forks);
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), borrowed: false }).unwrap();
        for forks in [&mut forks, &mut its] {
            if forks.phase() == process_runtime::Phase::Saved {
                host.run(forks, Operation::Resume).unwrap();
            }
            let found = forks.reference(&host.memory, function).unwrap();
            assert_eq!((found.source, found.module, found.detail), (Source::Function, 7, 3));
            let found = forks.reference(&host.memory, third).unwrap();
            assert_eq!((found.source, found.module, found.detail), (Source::Function, 7, 9));
            assert_eq!(listed(&host, forks, one, 3), [function, 0, third]);
            assert_eq!(listed(&host, forks, two, 1), [other]);
            let found = forks.reference(&host.memory, exception).unwrap();
            assert_eq!((found.source, found.module, found.detail), (Source::Exception, 7, 40));
            assert_eq!(forks.exception_index(&host.memory, exception).unwrap(), 1);
        }
        let to = VALUES + 256;
        its.load_exception(&mut child.memory, exception, (7, 2, 40), (to, 16), (to + 16, 2)).unwrap();
        assert_eq!(child.memory.bytes[to as usize..][..16], *b"sixteen bytes ab");
        assert_eq!([child.memory.word(to + 16), child.memory.word(to + 20)], [third, function]);
        let another = its.load_exception(&mut child.memory, exception, (7, 3, 40), (to, 16), (to + 16, 2));
        assert_eq!(what(another), "a reference is another exception");

        host.run(&mut forks, Operation::Finish).unwrap();
        child.run(&mut its, Operation::Finish).unwrap();
        assert!(host.memory.mapped.is_empty() && child.memory.mapped.is_empty());
        assert_eq!(what(its.reference(&child.memory, function)), "a program saves or makes a reference outside a fork");
    }
}

/// Exceptions that hold others, two of them the same one.
#[test]
fn a_child_makes_each_exception_after_what_it_holds() {
    for width in WIDTHS {
        let (mut host, mut forks) = saving(width);
        let ids: Vec<u32> =
            (0..5).map(|_| forks.add_reference(&mut host.memory, Source::Exception, 0, 0).unwrap()).collect();
        let [a, b, c, d, e] = ids[..] else { unreachable!() };
        let function = forks.add_reference(&mut host.memory, Source::Function, 7, 3).unwrap();
        define(&mut host, &mut forks, a, 7, b"a", &[c, 0, b]);
        define(&mut host, &mut forks, b, 0, b"b", &[d, function]);
        define(&mut host, &mut forks, c, 7, b"", &[]);
        define(&mut host, &mut forks, d, 7, b"d", &[c]);
        define(&mut host, &mut forks, e, 0, b"e", &[a, d]);
        let again = forks.define_exception(&mut host.memory, e, (0, 1, 0), (VALUES, 0), (0, 0));
        assert_eq!(what(again), "no such reference is being saved");

        let (mut child, mut its) = child(&mut host, &mut forks);
        // A module that is not there yet needs one of them for its imports.
        let records = its.records_of(&child.memory, stack(&host)).unwrap();
        its.open_references(&mut child.memory, records, None).unwrap();
        assert!(make_all(&mut child, &mut its, function).is_empty());
        let make = |module, id| Make { module, id };
        assert_eq!(make_all(&mut child, &mut its, b), [make(7, c), make(7, d), make(0, b)]);
        assert!(make_all(&mut child, &mut its, b).is_empty());
        // `ResumeChild` goes on with the rest.
        its.begin(Operation::ResumeChild { stack: stack(&host), borrowed: false }).unwrap();
        child.finish(&mut its).unwrap();
        assert_eq!(child.made, [make(7, a), make(0, e)]);
        child.run(&mut its, Operation::Finish).unwrap();
        assert!(child.memory.mapped.is_empty());
    }
}

/// No program can throw such exceptions, but its memory can say so.
#[test]
fn exceptions_that_hold_each_other_are_refused() {
    let (mut host, mut forks) = saving(Width::W32);
    let one = forks.add_reference(&mut host.memory, Source::Exception, 0, 0).unwrap();
    let two = forks.add_reference(&mut host.memory, Source::Exception, 0, 0).unwrap();
    define(&mut host, &mut forks, one, 0, b"", &[two]);
    define(&mut host, &mut forks, two, 0, b"", &[one]);
    let (mut child, mut its) = child(&mut host, &mut forks);
    let result = child.run(&mut its, Operation::ResumeChild { stack: stack(&host), borrowed: false });
    assert_eq!(what(result), "exceptions hold each other");
}

#[test]
fn what_is_not_complete_is_not_saved() {
    for number in 0..3 {
        let (mut host, mut forks) = saving(Width::W32);
        let memory = &mut host.memory;
        match number {
            0 => assert_eq!(forks.add_reference(memory, Source::Exception, 0, 0).unwrap(), 1),
            1 => assert_eq!(forks.begin_list(memory, 2).unwrap(), 1),
            _ => assert!(forks.take_scratch(memory, 8).unwrap() != 0),
        }
        host.save(&mut forks, 0, 5, 24);
        assert_eq!(what(host.run(&mut forks, Operation::Seal)), "a program did not complete its references");
        assert!(host.memory.mapped.is_empty());
    }
}

/// More references than fit in one block, and lists that are begun within
/// others.
#[test]
fn many_references() {
    let (mut host, mut forks) = saving(Width::W32);
    let mut random = Random(5);
    let mut expected = BTreeMap::new();
    let mut lists = Vec::new();
    for round in 0..40_000 {
        let id = forks.add_reference(&mut host.memory, Source::Function, round % 5, round).unwrap();
        assert_eq!(expected.insert(id, (round % 5, round)), None);
        if round % 7 == 0 {
            let outer = forks.begin_list(&mut host.memory, 3).unwrap();
            forks.append_to_list(&mut host.memory, outer, id).unwrap();
            let inner = list(&mut host, &mut forks, &[random.below(u64::from(id)) as u32 + 1]);
            forks.append_to_list(&mut host.memory, outer, 0).unwrap();
            forks.append_to_list(&mut host.memory, outer, id).unwrap();
            assert_eq!(what(forks.append_to_list(&mut host.memory, outer, id)), "a list of references is longer than it was to be");
            let outer = forks.finish_list(&mut host.memory, outer).unwrap();
            assert_ne!(inner, outer);
            lists.push((outer, id));
        }
    }
    let (mut child, mut its) = child(&mut host, &mut forks);
    child.run(&mut its, Operation::ResumeChild { stack: stack(&host), borrowed: false }).unwrap();
    for (id, (module, detail)) in expected {
        let found = its.reference(&child.memory, id).unwrap();
        assert_eq!((found.source, found.module, found.detail), (Source::Function, module, detail));
    }
    for (outer, id) in lists {
        assert_eq!(listed(&child, &mut its, outer, 3), [id, 0, id]);
    }
    for forks in [&mut its, &mut forks] {
        let host = if forks.phase() == process_runtime::Phase::Saved { &mut host } else { &mut child };
        host.run(forks, Operation::Cancel).unwrap();
        assert!(host.memory.mapped.is_empty());
    }
}

/// A deep recursion saves the same function in each frame.
#[test]
fn equal_references_of_many_frames_take_no_more_memory() {
    let (mut host, mut forks) = saving(Width::W32);
    let mapped = host.memory.mapped.len();
    for _ in 0..100_000 {
        let id = forks.add_reference(&mut host.memory, Source::Function, 7, 3).unwrap();
        assert_eq!((id, list(&mut host, &mut forks, &[id, 0, id])), (1, 1));
    }
    assert_eq!(host.memory.mapped.len(), mapped);
}

/// A program whose memory is full forks with ENOMEM, and does not end.
#[test]
fn a_frame_can_save_references_when_memory_is_full() {
    for width in WIDTHS {
        for budget in 0..6 {
            let (mut host, mut forks) = saving(width);
            host.memory.budget = budget;
            let mut frames = 0;
            let last = loop {
                // As generated code does it: references first, then the frame.
                let scratch = forks.take_scratch(&mut host.memory, 48).unwrap();
                let ids: Vec<u32> = (0..3)
                    .map(|index| forks.add_reference(&mut host.memory, Source::Function, 0, frames * 3 + index).unwrap())
                    .collect();
                let exception = forks.add_reference(&mut host.memory, Source::Exception, 0, 0).unwrap();
                host.memory.store(scratch, &ids[0].to_le_bytes());
                forks.define_exception(&mut host.memory, exception, (0, 0, 0), (scratch, 40), (scratch, 1)).unwrap();
                forks.give_back_scratch(&mut host.memory, scratch, 48).unwrap();
                list(&mut host, &mut forks, &ids);
                frames += 1;
                if host.save(&mut forks, 0, frames, 24) {
                    break forks.exhausted();
                }
                assert!(frames < 100_000);
            };
            assert_eq!(last, Some(Errno::ENOMEM));
            // Still without memory, it makes its exceptions again and goes on.
            host.run(&mut forks, Operation::ResumeExhausted).unwrap();
            assert_eq!(host.frames(&mut forks).unwrap().len(), frames as usize);
            let scratch = forks.take_scratch(&mut host.memory, 48).unwrap();
            forks.load_exception(&mut host.memory, 4, (0, 0, 0), (scratch, 40), (scratch + 40, 1)).unwrap();
            forks.give_back_scratch(&mut host.memory, scratch, 48).unwrap();
            host.run(&mut forks, Operation::Finish).unwrap();
            assert!(host.memory.mapped.is_empty());
        }
    }
}

#[test]
fn scratch_memory_is_a_stack() {
    let (mut host, mut forks) = saving(Width::W64);
    let mapped = host.memory.mapped.len();
    let mut taken = Vec::new();
    for bytes in [1, 700, 40, 60_000, 200_000, 8] {
        let at = forks.take_scratch(&mut host.memory, bytes).unwrap();
        assert!(at.is_multiple_of(16));
        assert!(host.memory.bytes[at as usize..][..bytes as usize].iter().all(|&byte| byte == 0));
        host.memory.store(at, &vec![0xaa; bytes as usize]);
        taken.push((at, bytes));
    }
    assert_eq!(host.memory.mapped.len(), mapped + 2);
    let (at, bytes) = taken[0];
    assert_eq!(what(forks.give_back_scratch(&mut host.memory, at, bytes)), "scratch memory was not given back in order");
    while let Some((at, bytes)) = taken.pop() {
        assert_eq!(what(forks.give_back_scratch(&mut host.memory, at, bytes + 1)), "scratch memory was not given back in order");
        forks.give_back_scratch(&mut host.memory, at, bytes).unwrap();
    }
    assert_eq!(host.memory.mapped.len(), mapped);
    assert_eq!(what(forks.take_scratch(&mut host.memory, 0)), "scratch memory has an impossible size");
    host.save(&mut forks, 0, 5, 24);
    host.run(&mut forks, Operation::Seal).unwrap();
    let taken = [16, 704, 48, 60_000, 200_000, 16].map(|bytes| bytes + 16).into_iter().sum::<u64>();
    assert_eq!(forks.scratch_bytes().unwrap(), 16 + 32 + taken);
}

/// A `vfork` child takes scratch memory from its own while it makes what its
/// parent saved, and maps nothing.
#[test]
fn a_vfork_child_has_scratch_memory_of_its_own() {
    for width in WIDTHS {
        let (mut host, mut forks) = saving(width);
        let sizes = [300, 500, 90_000];
        let takes = |host: &mut Host, forks: &mut Forks| {
            let taken = sizes.map(|bytes| (forks.take_scratch(&mut host.memory, bytes).unwrap(), bytes));
            for (at, bytes) in taken.into_iter().rev() {
                forks.give_back_scratch(&mut host.memory, at, bytes).unwrap();
            }
            taken
        };
        takes(&mut host, &mut forks);
        let id = forks.add_reference(&mut host.memory, Source::Function, 7, 3).unwrap();
        host.save(&mut forks, 0, 5, 24);
        host.run(&mut forks, Operation::Seal).unwrap();
        let own = (host.memory.map((forks.scratch_bytes().unwrap() + PAGE - 1) / PAGE * PAGE).unwrap(), forks.scratch_bytes().unwrap());

        let before = host.memory.mapped.clone();
        let mut child = Host { memory: host.memory.clone(), ..Host::new(width) };
        let mut its = child.thread(&[module(0), module(7)]);
        let records = its.records_of(&child.memory, stack(&host)).unwrap();
        its.open_references(&mut child.memory, records, Some(own)).unwrap();
        for (at, bytes) in takes(&mut child, &mut its) {
            assert!(at >= own.0 && at + bytes <= own.0 + own.1);
        }
        assert_eq!(child.memory.mapped, before);
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), borrowed: true }).unwrap();
        assert_eq!(its.reference(&child.memory, id).unwrap().detail, 3);
        // From here on it runs the program, which may take more.
        let (at, _) = takes(&mut child, &mut its)[0];
        assert!(at < own.0 || at >= own.0 + own.1);
        child.run(&mut its, Operation::Finish).unwrap();
        assert_eq!(child.memory.mapped, before);
    }
}

/// The parent and a child have a little scratch memory without mapping any.
#[test]
fn references_are_made_without_more_memory() {
    for width in WIDTHS {
        let (mut host, mut forks) = saving(width);
        let (mut child, mut its) = child(&mut host, &mut forks);
        host.memory.budget = 0;
        child.memory.budget = 0;
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), borrowed: false }).unwrap();
        host.run(&mut forks, Operation::Resume).unwrap();
        for (host, forks) in [(&mut host, &mut forks), (&mut child, &mut its)] {
            for _ in 0..3 {
                let at = forks.take_scratch(&mut host.memory, 500).unwrap();
                forks.give_back_scratch(&mut host.memory, at, 500).unwrap();
            }
            host.run(forks, Operation::Finish).unwrap();
            assert!(host.memory.mapped.is_empty());
        }
    }
}

/// Threads read the references in another thread's tables, one after another.
#[test]
fn tables_for_other_threads_keep_their_references() {
    for width in WIDTHS {
        let mut host = Host::new(width);
        let mut forks = host.thread(&[module(0), module(7)]);
        host.references_in_tables = Some((Source::Function, 7, 12));
        host.run(&mut forks, Operation::SaveTables).unwrap();
        let records = forks.take_records();
        let mapped = host.memory.mapped.clone();
        assert!(!mapped.is_empty());
        for _ in 0..3 {
            let mut peer = host.thread(&[module(0), module(7)]);
            host.found.clear();
            host.run(&mut peer, Operation::RestoreTables { records }).unwrap();
            let found = host.found.iter().map(|found| (found.source, found.module, found.detail));
            assert_eq!(found.collect::<Vec<_>>(), [(Source::Function, 7, 12); 2]);
            assert_eq!(host.memory.mapped, mapped);
        }
        // A copy that fails leaves the records, too.
        let mut peer = host.thread(&[module(0), module(7)]);
        peer.begin(Operation::RestoreTables { records }).unwrap();
        peer.step(&mut host.memory, 0).unwrap();
        host.run(&mut peer, Operation::Cancel).unwrap();
        assert_eq!(host.memory.mapped, mapped);
        release_records(&mut host.memory, width, records).unwrap();
        assert!(host.memory.mapped.is_empty());
    }
}

/// The program can write to all of this. Whatever it does, a child must not
/// get a reference that nobody saved, hang or reach other memory.
#[test]
fn damaged_references_are_found() {
    let mut refused = 0;
    for round in 0..3_000 {
        let mut random = Random(round);
        let (mut host, mut forks) = saving(Width::W32);
        let mut last = 0;
        for index in 0..6 {
            let id = forks.add_reference(&mut host.memory, Source::Exception, 0, 0).unwrap();
            let function = forks.add_reference(&mut host.memory, Source::Function, 7, index).unwrap();
            define(&mut host, &mut forks, id, 7, b"four", &[last, function]);
            last = id;
        }
        let (mut child, mut its) = child(&mut host, &mut forks);
        let mut records = [0; 4];
        child.memory.read(stack(&host) + 4, &mut records).unwrap();
        let mut cursor = RecordCursor::new(Width::W32, u32::from_le_bytes(records).into());
        while let Some(record) = cursor.next(&child.memory).unwrap() {
            if matches!(record.kind, Kind::References | Kind::ReferencesPart) {
                // The records' own headers have a test of their own.
                let used = u64::from(record.bytes).min(9_500);
                for _ in 0..1 + random.below(20) {
                    let at = record.at + random.below(used);
                    let byte = if random.below(2) == 0 { random.next() as u8 } else { random.below(20) as u8 };
                    child.memory.store(at, &[byte]);
                }
            }
        }
        let outcome = child.run(&mut its, Operation::ResumeChild { stack: stack(&host), borrowed: false });
        refused += u32::from(outcome.is_err());
        if outcome.is_ok() {
            for id in 0..20 {
                if let Ok(found) = its.reference(&child.memory, id) {
                    assert!(found.module < 1 << 28 && id < 13);
                }
                for index in 0..3 {
                    if let Ok(id) = its.in_list(&child.memory, id, index) {
                        assert!(id < 13);
                    }
                }
            }
            let _ = child.run(&mut its, Operation::Finish);
        }
    }
    assert!(refused > 1_000, "{refused}");
}
