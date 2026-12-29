mod common;

use common::{ANCHOR, CHANNEL, Host, Random, identity, module, replaying};
use process_runtime::{
    Error, Export, Fault, Forks, Frame, Kind, MODULES, Module, Operation, Phase, Program, RecordCursor,
    References, Step, Width, release_records,
};
use wasm_posix_shared::Errno;

const WIDTHS: [Width; 2] = [Width::W32, Width::W64];

fn what(result: Result<impl Sized, Error>) -> &'static str {
    match result.err().expect("this should fail") {
        Error::Fault(Fault { what, .. }) => what,
        Error::Errno(errno) => panic!("{errno:?}"),
    }
}

/// Two modules with state, and a stack that crosses them.
fn saved(width: Width, modules: &[Module]) -> (Host, Box<Forks>) {
    let mut host = Host::new(width);
    let mut forks = host.thread(modules);
    host.instances.get_mut(&0).unwrap().globals = vec![11, 12];
    host.instances.get_mut(&7).unwrap().globals = vec![71];
    for page in [3, 4, 9] {
        host.instances.get_mut(&7).unwrap().table.insert(page, page as u32 * 100);
        forks.mark_table(7, 1, page, 1).unwrap();
    }
    host.run(&mut forks, Operation::Save).unwrap();
    assert_eq!(forks.phase(), Phase::Saving);
    for (id, function) in [(0, 5), (7, 1), (7, 2), (0, 6)] {
        assert_eq!(host.save(&mut forks, id, function, 24), Some(false));
    }
    (host, forks)
}

fn stack(host: &Host) -> u64 {
    let mut bytes = [0; 8];
    host.memory.read(ANCHOR, &mut bytes[..host.width.bytes() as usize]).unwrap();
    u64::from_le_bytes(bytes)
}

const STACK: [(u32, u32); 4] = [(0, 6), (7, 2), (7, 1), (0, 5)];

#[test]
fn a_parent_goes_on_from_its_saved_stack() {
    for width in WIDTHS {
        let (mut host, mut forks) = saved(width, &[module(0), module(7)]);
        host.run(&mut forks, Operation::Seal).unwrap();
        // The generator is told what is on the stack before the kernel forks.
        assert_eq!(host.frames(&mut forks).unwrap(), STACK);
        host.instances.get_mut(&0).unwrap().globals = vec![0, 0];
        host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
        assert_eq!(host.frames(&mut forks).unwrap(), STACK);
        assert_eq!(host.instances[&0].globals, [11, 12]);
        host.run(&mut forks, Operation::Finish).unwrap();
        assert_eq!((forks.phase(), stack(&host)), (Phase::Idle, 0));
        assert!(host.memory.mapped.is_empty());
        assert_eq!(host.references, [References::Begin, References::Finish]);
        assert!(host.instances.values().all(|instance| instance.state == 0));
    }
}

/// A fork sink's code tail-calls the code for its next fork, so nothing may be
/// left to do when the code of the last one returns: it never does.
#[test]
fn a_loop_of_forks_leaves_nothing_behind() {
    for width in WIDTHS {
        let mut host = Host::new(width);
        let mut forks = host.thread(&[module(0), module(7)]);
        host.instances.get_mut(&0).unwrap().globals = vec![11];
        // More often than any list in `Forks` has room.
        for round in 0..400 {
            forks.mark_table(7, 1, round % 3, 1).unwrap();
            host.run(&mut forks, Operation::Save).unwrap();
            host.save(&mut forks, 7, 2, 24);
            host.save(&mut forks, 0, round as u32, 64);
            host.run(&mut forks, Operation::Seal).unwrap();
            assert_eq!(host.frames(&mut forks).unwrap(), [(0, round as u32), (7, 2)]);
            host.run(&mut forks, Operation::Resume { failed: round % 5 == 0 }).unwrap();
            host.run(&mut forks, Operation::Finish).unwrap();
            assert_eq!((forks.phase(), stack(&host)), (Phase::Idle, 0));
            assert!(host.memory.mapped.is_empty());
            assert!(host.instances.values().all(|instance| instance.state == 0));
        }
        assert_eq!(forks.changed_pages(7, 1), 3);
    }
}

#[test]
fn a_child_finds_everything_in_its_copy_of_the_memory() {
    for width in WIDTHS {
        for modules in [[module(0), module(7)], [replaying(0), replaying(7)]] {
            let (mut host, mut forks) = saved(width, &modules);
            host.run(&mut forks, Operation::Seal).unwrap();

            let mut child = Host { memory: host.memory.clone(), ..Host::new(width) };
            let mut its = child.thread(&modules);
            child.instances.get_mut(&0).unwrap().globals = vec![0, 0];
            child.instances.get_mut(&7).unwrap().globals = vec![0];
            let operation = Operation::ResumeChild { stack: stack(&host), own: None };
            child.run(&mut its, operation).unwrap();
            assert_eq!(child.instances[&0].globals, [11, 12]);
            assert_eq!(child.instances[&7].globals, [71]);
            assert_eq!(child.instances[&7].table, host.instances[&7].table);
            assert_eq!(its.changed_pages(7, 1), 3);
            if modules[0].largest_frame.is_some() {
                assert_eq!(child.frames(&mut its).unwrap(), STACK);
            } else {
                replay(&mut child, &mut its);
            }
            child.run(&mut its, Operation::Finish).unwrap();
            assert!(child.memory.mapped.is_empty());
            assert_eq!(child.references, [References::Make, References::Finish]);

            // It can fork, too.
            child.run(&mut its, Operation::Save).unwrap();
            child.save(&mut its, 0, 3, 16);
            child.run(&mut its, Operation::Seal).unwrap();
            assert_eq!(child.frames(&mut its).unwrap(), [(0, 3)]);
        }
    }
}

fn replay(host: &mut Host, forks: &mut Forks) {
    for expected in STACK {
        assert_eq!(forks.next_frame(&host.memory).unwrap(), Some(expected));
        let other = 7 - expected.0;
        assert_eq!(what(forks.replay_frame(&host.memory, other, 24, true)), "a module replays a frame out of order");
        assert_eq!(what(forks.replay_frame(&host.memory, expected.0, 16, true)), "a saved frame has another size");
        let looked = forks.replay_frame(&host.memory, expected.0, 24, false).unwrap();
        assert_eq!(forks.replay_frame(&host.memory, expected.0, 24, true).unwrap(), looked);
        assert_eq!(host.memory.word(looked), expected.1);
    }
    assert_eq!(forks.next_frame(&host.memory).unwrap(), None);
}

#[test]
fn a_vfork_child_leaves_its_parents_memory_as_it_was() {
    for width in WIDTHS {
        let modules = [module(0), module(7)];
        let (mut host, mut forks) = saved(width, &modules);
        host.run(&mut forks, Operation::Seal).unwrap();
        let (own, bytes) = (PAGE_OF_CHILD, forks.prefix_bytes().unwrap());
        assert_eq!(bytes, 80);

        let before = host.memory.clone();
        let mut child = Host { memory: before.clone(), ..Host::new(width) };
        let mut its = child.thread(&modules);
        let operation = Operation::ResumeChild { stack: stack(&host), own: Some((own, bytes)) };
        child.run(&mut its, operation).unwrap();
        assert_eq!((child.instances[&0].begun, child.instances[&7].begun), (own, own + 40));
        assert_eq!(child.frames(&mut its).unwrap(), STACK);
        child.run(&mut its, Operation::Finish).unwrap();
        assert_eq!(child.memory.mapped, before.mapped);
        child.memory.bytes[own as usize..][..bytes as usize].fill(0);
        assert!(child.memory.bytes == before.bytes);

        let operation = Operation::ResumeChild { stack: stack(&host), own: Some((own, bytes - 8)) };
        assert_eq!(what(child.run(&mut its, operation)), "a vfork child has too little memory of its own");
        assert_eq!(child.memory.mapped, before.mapped);
        assert_eq!(its.phase(), Phase::Idle);
    }
}
const PAGE_OF_CHILD: u64 = common::PAGE;

#[test]
fn modules_without_frames_are_not_on_the_stack() {
    let mut host = Host::new(Width::W32);
    let mut forks = host.thread(&[module(0), module(7), replaying(8)]);
    host.run(&mut forks, Operation::Save).unwrap();
    host.save(&mut forks, 7, 1, 32);
    host.run(&mut forks, Operation::Seal).unwrap();
    // A child starts from the first module that is.
    assert_eq!(stack(&host), host.instances[&7].begun);
    host.calls.clear();
    host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
    let begun = host.calls.iter().filter(|(_, export)| *export == Export::RewindBegin);
    assert_eq!(begun.map(|(id, _)| *id).collect::<Vec<_>>(), [7]);
    host.run(&mut forks, Operation::Finish).unwrap();
    assert!(host.memory.mapped.is_empty());
}

#[test]
fn modules_that_resume_in_different_ways_cannot_share_a_stack() {
    let mut host = Host::new(Width::W32);
    let mut forks = host.thread(&[module(0), replaying(7)]);
    host.run(&mut forks, Operation::Save).unwrap();
    host.save(&mut forks, 0, 1, 16);
    host.save(&mut forks, 7, 1, 16);
    let error = what(host.run(&mut forks, Operation::Seal));
    assert_eq!(error, "a stack crosses modules that resume in different ways");
    assert!(host.memory.mapped.is_empty());
}

#[test]
fn a_stack_may_be_deeper_than_a_chunk_of_memory_or_of_the_order() {
    for width in WIDTHS {
        let mut host = Host::new(width);
        let mut forks = host.thread(&[module(0), module(7)]);
        // At, before and after the end of a part of the order.
        for count in [1, 4079, 4080, 4081, 8160, 10_000] {
            host.run(&mut forks, Operation::Save).unwrap();
            let id = |index: u32| if index.is_multiple_of(3) { 7 } else { 0 };
            for index in 0..count {
                assert_eq!(host.save(&mut forks, id(index), index, 8 + u64::from(index % 57)), Some(false));
            }
            host.run(&mut forks, Operation::Seal).unwrap();
            let expected: Vec<_> = (0..count).rev().map(|index| (id(index), index)).collect();
            assert_eq!(host.frames(&mut forks).unwrap(), expected);
            host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
            assert_eq!(host.frames(&mut forks).unwrap(), expected);
            host.run(&mut forks, Operation::Finish).unwrap();
            assert!(host.memory.mapped.is_empty());
        }
    }
}

#[test]
fn a_frame_and_a_record_may_be_larger_than_a_chunk_of_memory() {
    const FRAME: u64 = 90_000;
    const RECORD: u64 = 70_000;
    let pattern = |bytes: u64| (0..bytes).map(|at| (at * 31 + 5) as u8).collect::<Vec<_>>();
    for width in WIDTHS {
        let modules = [replaying(0)];
        let mut host = Host::new(width);
        let mut forks = host.thread(&modules);
        forks.begin(Operation::Save).unwrap();
        let mut answer = 0;
        loop {
            match forks.step(&mut host.memory, answer).unwrap() {
                Step::Done => break,
                Step::AddRecords => {
                    let at = forks.reserve_record(&mut host.memory, Kind::ImportedGlobals, 0, 2, RECORD).unwrap();
                    host.memory.store(at, &pattern(RECORD));
                    forks.commit_record(&mut host.memory, at).unwrap();
                    answer = 0;
                }
                step => answer = host.perform(&mut forks, step).unwrap(),
            }
        }
        host.save(&mut forks, 0, 1, 24);
        let frame = forks.reserve_frame(&mut host.memory, 0, FRAME).unwrap() & !1;
        host.memory.store(frame, &pattern(FRAME));
        forks.commit_frame(&mut host.memory, 0, frame).unwrap();

        host.run(&mut forks, Operation::Seal).unwrap();

        let mut child = Host { memory: host.memory.clone(), ..Host::new(width) };
        let mut its = child.thread(&modules);
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: None }).unwrap();
        for (host, forks) in [(&child, &mut its), (&host, &mut forks)] {
            let record = forks.find_record(&host.memory, Kind::ImportedGlobals, 0, 2, 0).unwrap();
            assert_eq!(host.memory.bytes[record as usize..][..RECORD as usize], pattern(RECORD));
        }
        let frame = its.replay_frame(&child.memory, 0, FRAME, true).unwrap();
        assert_eq!(child.memory.bytes[frame as usize..][..FRAME as usize], pattern(FRAME));
        assert_eq!(its.next_frame(&child.memory).unwrap(), Some((0, 1)));
        its.replay_frame(&child.memory, 0, 24, true).unwrap();
        child.run(&mut its, Operation::Finish).unwrap();
        host.run(&mut forks, Operation::Cancel).unwrap();
        assert!(child.memory.mapped.is_empty() && host.memory.mapped.is_empty());
    }
}

/// Wherever memory runs out, a fork fails without a trace, and what was saved
/// can be resumed.
#[test]
fn a_fork_without_memory_fails_and_the_program_goes_on() {
    for width in WIDTHS {
        for modules in [[module(0), module(7)], [replaying(0), replaying(7)]] {
            let on_demand = modules[0].largest_frame.is_some();
            let mut completed = false;
            for budget in 0.. {
                let mut host = Host::new(width);
                let mut forks = host.thread(&modules);
                host.memory.budget = budget;
                if let Err(error) = host.run(&mut forks, Operation::Save) {
                    assert_eq!(error, Error::Errno(Errno::ENOMEM));
                    assert!(host.memory.mapped.is_empty() && forks.phase() == Phase::Idle);
                    assert!(host.instances.values().all(|instance| instance.state == 0));
                    assert!(host.references.is_empty() || host.references.ends_with(&[References::Abort]));
                    continue;
                }
                let mut saved = Vec::new();
                let mut ended = false;
                for index in 0..9000 {
                    let id = if index % 2 == 0 { 0 } else { 7 };
                    match host.save(&mut forks, id, index, 8 + u64::from(index % 57)) {
                        Some(last) => {
                            saved.insert(0, (id, index));
                            assert!(on_demand || !last);
                            ended = last;
                        }
                        None => ended = !on_demand,
                    }
                    if ended {
                        break;
                    }
                }
                if !ended {
                    completed = true;
                    break;
                }
                assert_eq!(forks.exhausted(), Some(Errno::ENOMEM));
                host.run(&mut forks, Operation::ResumeExhausted).unwrap();
                if on_demand {
                    assert_eq!(host.frames(&mut forks).unwrap(), saved);
                    assert!(host.instances.values().all(|instance| instance.state == 0));
                } else {
                    assert!(host.instances.values().all(|instance| instance.state == 3));
                    for &(id, index) in &saved {
                        forks.replay_frame(&host.memory, id, 8 + u64::from(index % 57), true).unwrap();
                    }
                }
                host.run(&mut forks, Operation::Finish).unwrap();
                assert!(host.memory.mapped.is_empty() && forks.phase() == Phase::Idle);
                assert!(host.instances.values().all(|instance| instance.state == 0));
            }
            assert!(completed);
        }
    }
}

#[test]
fn a_replayed_stack_must_be_replayed_to_its_end() {
    let modules = [replaying(0), replaying(7)];
    let (mut host, mut forks) = saved(Width::W32, &modules);
    host.run(&mut forks, Operation::Seal).unwrap();
    host.run(&mut forks, Operation::Resume { failed: true }).unwrap();
    assert!(host.instances.values().all(|instance| instance.state == 3));
    forks.replay_frame(&host.memory, 0, 24, true).unwrap();
    assert_eq!(what(host.run(&mut forks, Operation::Finish)), "a stack was not read to its end");
    assert!(host.memory.mapped.is_empty());
}

#[test]
fn a_fork_can_be_given_up_at_every_step() {
    let modules = [module(0), module(7)];
    for operations in [
        &[Operation::Save, Operation::Seal, Operation::Resume { failed: false }, Operation::Finish][..],
        &[Operation::Save, Operation::ResumeExhausted, Operation::Finish],
    ] {
        for stop in 0.. {
            let mut host = Host::new(Width::W32);
            let mut forks = host.thread(&modules);
            let mut steps = 0;
            let mut stopped = false;
            'all: for &operation in operations {
                forks.begin(operation).unwrap();
                let mut answer = 0;
                loop {
                    let step = forks.step(&mut host.memory, answer).unwrap();
                    if steps == stop {
                        stopped = true;
                        break 'all;
                    }
                    steps += 1;
                    if step == Step::Done {
                        break;
                    }
                    answer = host.perform(&mut forks, step).unwrap();
                }
                if operation == Operation::Save {
                    host.save(&mut forks, 0, 1, 16);
                }
            }
            if !stopped {
                break;
            }
            host.run(&mut forks, Operation::Cancel).unwrap();
            assert!(host.memory.mapped.is_empty(), "stopped before step {stop}");
            assert_eq!((forks.phase(), stack(&host)), (Phase::Idle, 0));
            assert_eq!(host.references.last(), Some(&References::Abort));
            host.run(&mut forks, Operation::Save).unwrap();
        }
    }
}

#[test]
fn a_module_that_does_not_follow_ends_the_fork() {
    for export in [Export::UnwindBegin, Export::UnwindEnd, Export::RewindBegin, Export::RewindEnd] {
        let (mut host, mut forks) = {
            let mut host = Host::new(Width::W32);
            let forks = host.thread(&[module(0)]);
            (host, forks)
        };
        host.broken = Some(export);
        let mut run = || {
            host.run(&mut forks, Operation::Save)?;
            host.save(&mut forks, 0, 1, 16);
            host.run(&mut forks, Operation::Seal)?;
            host.run(&mut forks, Operation::Resume { failed: false })
        };
        assert_eq!(what(run()), "a module did not change its state");
        assert!(host.memory.mapped.is_empty());
    }
}

#[test]
fn frames_and_records_are_saved_one_at_a_time() {
    let (mut host, mut forks) = saved(Width::W32, &[module(0), module(7)]);
    let memory = &mut host.memory;
    let at = forks.reserve_frame(memory, 0, 16).unwrap();
    assert_eq!(what(forks.reserve_frame(memory, 7, 16)), "a frame is saved within or after another");
    assert_eq!(what(forks.commit_frame(memory, 7, at)), "no such frame is being saved");
    let mut forks = Forks::new(Width::W32, CHANNEL);
    assert_eq!(what(forks.reserve_frame(memory, 0, 16)), "a fork is not where this belongs");
    assert_eq!(what(forks.reserve_record(memory, Kind::Global, 0, 1, 16)), "no records are being saved");
    assert_eq!(what(forks.find_record(memory, Kind::Global, 0, 1, 0)), "records are read before they are complete");
    assert_eq!(what(forks.read_frames(memory, &mut [Frame::default()])), "there is no saved stack");
}

#[test]
fn modules_stay_the_same_during_a_fork() {
    let mut host = Host::new(Width::W32);
    let mut forks = host.thread(&[module(0), module(7)]);
    forks.begin(Operation::Save).unwrap();
    forks.step(&mut host.memory, 0).unwrap();
    assert_eq!(what(forks.remove_module(7)), "modules changed during a fork");
    host.finish(&mut forks).unwrap();
    assert_eq!(what(forks.add_module(module(8))), "a fork is not where this belongs");
}

#[test]
fn a_frame_larger_than_its_module_declares_is_refused() {
    let mut host = Host::new(Width::W32);
    let mut forks = host.thread(&[module(0)]);
    host.run(&mut forks, Operation::Save).unwrap();
    let result = forks.reserve_frame(&mut host.memory, 0, 72);
    assert_eq!(what(result), "a frame is larger than its module's largest");
}

#[test]
fn a_child_needs_the_same_modules() {
    let (mut host, mut forks) = saved(Width::W32, &[module(0), module(7)]);
    host.run(&mut forks, Operation::Seal).unwrap();
    let operation = Operation::ResumeChild { stack: stack(&host), own: None };
    let child = |modules: &[Module]| {
        let mut child = Host { memory: host.memory.clone(), ..Host::new(Width::W32) };
        let mut its = child.thread(modules);
        what(child.run(&mut its, operation))
    };
    assert_eq!(child(&[module(0)]), "a module that was saved is not there");
    assert_eq!(child(&[module(0), module(7), module(9)]), "a fork did not save this record");
    let mut forks = host.thread(&[module(0), module(7)]);
    let at = host.memory.bytes.windows(32).position(|bytes| bytes == identity(7)).unwrap();
    host.memory.bytes[at] ^= 1;
    assert_eq!(what(host.run(&mut forks, operation)), "a module is not the one that was saved");
}

#[test]
fn tables_reach_another_thread_without_a_fork() {
    for width in WIDTHS {
        let mut host = Host::new(width);
        let mut forks = host.thread(&[module(0), module(7)]);
        host.instances.get_mut(&7).unwrap().table.insert(2, 200);
        forks.mark_table(7, 1, 2, 1).unwrap();
        host.run(&mut forks, Operation::SaveTables).unwrap();
        let records = forks.take_records();
        assert_eq!(forks.phase(), Phase::Idle);

        let mut other = Host { memory: host.memory.clone(), ..Host::new(width) };
        let mut its = other.thread(&[module(0), module(7)]);
        other.run(&mut its, Operation::RestoreTables { records }).unwrap();
        assert_eq!(other.instances[&7].table, host.instances[&7].table);
        // The records stay for a third thread.
        assert_eq!(other.memory.mapped, host.memory.mapped);
        release_records(&mut other.memory, width, records).unwrap();
        assert!(other.memory.mapped.is_empty());
        host.run(&mut forks, Operation::Save).unwrap();
    }
}

#[test]
fn records_are_listed_in_the_order_they_were_saved() {
    let (mut host, mut forks) = saved(Width::W32, &[module(0), module(7)]);
    host.run(&mut forks, Operation::Seal).unwrap();
    let mut cursor = RecordCursor::new(Width::W32, forks.records());
    let mut all = Vec::new();
    while let Some(record) = cursor.next(&host.memory).unwrap() {
        all.push((record.kind, record.module, record.owner));
    }
    use Kind::*;
    let expected = [
        (ReferencesPart, 0, 1), (Module, 0, 0), (Module, 7, 0), (Global, 0, 1), (Global, 0, 2), (Table, 0, 1), (Global, 7, 1), (Table, 7, 1),
        (TablePage, 7, 1), (TablePage, 7, 1), (TablePage, 7, 1), (ImportedGlobals, 0, 2), (OrderPart, 0, 1),
        (Order, 0, 1), (Stacks, 0, 3), (References, 0, 1),
    ];
    assert_eq!(all, expected);
}

/// Whatever a program does to its memory before a child reads it, the child
/// fails or runs, and gives up what it was given.
#[test]
fn a_changed_memory_never_causes_a_panic() {
    let mut random = Random(1);
    for width in WIDTHS {
        for modules in [[module(0), module(7)], [replaying(0), replaying(7)]] {
            let (mut host, mut forks) = saved(width, &modules);
            host.run(&mut forks, Operation::Seal).unwrap();
            let start = stack(&host);
            let used: Vec<_> = (common::MAPPINGS as usize..host.memory.bytes.len())
                .filter(|&at| host.memory.bytes[at] != 0)
                .collect();
            let (mut failed, mut ran) = (0, 0);
            for round in 0..20_000 {
                let mut child = Host { memory: host.memory.clone(), ..Host::new(width) };
                for _ in 0..=random.below(3) {
                    // Near something that is used, so that it matters.
                    let at = used[random.below(used.len() as u64) as usize] + random.below(8) as usize;
                    child.memory.bytes[at] = match random.below(4) {
                        0 => 0,
                        1 => 0xff,
                        2 => child.memory.bytes[at] ^ 1 << random.below(8),
                        _ => random.next() as u8,
                    };
                }
                let own = (round % 2 == 1).then_some((PAGE_OF_CHILD, 80));
                let mapped = child.memory.mapped.clone();
                let mut its = child.thread(&modules);
                child.instances.get_mut(&0).unwrap().globals = vec![0, 0];
                let result = child.run(&mut its, Operation::ResumeChild { stack: start, own }).and_then(|()| {
                    if modules[0].largest_frame.is_some() {
                        // The number of the call is the program's own.
                        let mut frames = [Frame::default(); 3];
                        while its.read_frames(&child.memory, &mut frames)? != 0 {}
                    } else {
                        while let Some((id, _)) = its.next_frame(&child.memory)? {
                            its.replay_frame(&child.memory, id, 24, true)?;
                        }
                    }
                    child.run(&mut its, Operation::Finish)
                });
                match result {
                    Ok(()) => ran += 1,
                    Err(_) => {
                        failed += 1;
                        // Reading frames does not give up by itself.
                        let _ = child.run(&mut its, Operation::Cancel);
                    }
                }
                assert_eq!(its.phase(), Phase::Idle);
                if own.is_some() {
                    assert_eq!(child.memory.mapped, mapped, "a vfork child unmapped its parent's memory");
                }
            }
            assert!(failed > 1000 && ran > 1000, "{failed} failed and {ran} ran");
        }
    }
}

#[test]
fn a_program_can_have_many_modules_but_not_more_than_there_is_room_for() {
    let mut host = Host::new(Width::W32);
    let all: Vec<_> = (0..MODULES as u32).rev().map(module).collect();
    let mut forks = host.thread(&all);
    assert_eq!(forks.add_module(module(1000)), Err(Error::Errno(Errno::ENOMEM)));
    assert_eq!(what(forks.add_module(module(3))), "a module was added twice");
    host.run(&mut forks, Operation::Save).unwrap();
    for id in 0..MODULES as u32 {
        host.save(&mut forks, id, id, 16);
    }
    host.run(&mut forks, Operation::Seal).unwrap();
    assert_eq!(host.frames(&mut forks).unwrap().len(), MODULES);
    host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
    host.run(&mut forks, Operation::Finish).unwrap();
    forks.remove_module(9).unwrap();
    forks.add_module(module(1000)).unwrap();
}
