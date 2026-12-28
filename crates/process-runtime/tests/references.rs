//! References to functions, exceptions and objects across a fork.
mod common;

use std::collections::BTreeMap;

use common::{ANCHOR, Host, PAGE, Random, module};
use process_runtime::{Error, Fault, Forks, Kind, Make, Object, Operation, Program, RecordCursor, Source, Width, release_records};
use wasm_posix_shared::Errno;
use wasm_posix_shared::abi;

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

/// The layouts of a module's objects as the instrumenter writes them.
#[derive(Clone, Default)]
struct Layouts {
    records: Vec<u8>,
    fields: Vec<u8>,
}

const NEEDS_MADE: u16 = 1;
const SHELL: u16 = 2;
const REFERENCE: u8 = 4;
const NEEDED: u8 = 8;

impl Layouts {
    /// Returns its number.
    fn add(&mut self, ty: u32, (kind, constructor): (u8, u8), flags: u16, bytes: u32, fields: &[u8], more: [u32; 3]) -> u32 {
        let id = self.records.len() as u32 / 44 + 1;
        let first = self.fields.len() as u32 / 12;
        for word in [id, ty, u32::from(kind) | u32::from(constructor) << 8 | u32::from(flags) << 16, bytes, first,
            fields.len() as u32, u32::MAX, id, more[0], more[1], more[2]]
        {
            self.records.extend(word.to_le_bytes());
        }
        let mut ordinal = 0;
        for &flags in fields {
            let is_reference = flags & REFERENCE != 0;
            self.fields.extend([if is_reference { 8 } else { 3 }, flags, 0, 0]);
            self.fields.extend(if is_reference { u32::MAX } else { 0 }.to_le_bytes());
            self.fields.extend(if is_reference { ordinal } else { u32::MAX }.to_le_bytes());
            ordinal += u32::from(is_reference);
        }
        id
    }

    fn section(&self) -> Vec<u8> {
        let mut bytes = abi::WPK_FORK_GC_CODEC_MAGIC.to_vec();
        bytes.extend(abi::WPK_FORK_GC_CODEC_VERSION.to_le_bytes());
        bytes.extend(abi::WPK_FORK_GC_CODEC_HEADER_SIZE.to_le_bytes());
        bytes.extend((self.records.len() as u32 / 44).to_le_bytes());
        bytes.extend((self.fields.len() as u32 / 12).to_le_bytes());
        bytes.extend(&self.records);
        bytes.extend(&self.fields);
        bytes
    }

    fn give(&self, host: &mut Host, forks: &mut Forks, module: u32) {
        assert!(!forks.has_layouts(&host.memory, module).unwrap());
        let section = self.section();
        let at = forks.add_layouts(&mut host.memory, module, section.len() as u32).unwrap();
        host.memory.store(at, &section);
        assert!(forks.has_layouts(&host.memory, module).unwrap());
    }
}

const STRUCT: (u8, u8) = (1, 0);
const ARRAY_NEW: (u8, u8) = (2, 2);
const ARRAY_FIXED: (u8, u8) = (2, 4);
const ARRAY_DATA: (u8, u8) = (2, 5);

#[test]
fn a_child_finds_what_its_parent_saved() {
    for width in WIDTHS {
        let (mut host, mut forks) = saving(width);
        let memory = &mut host.memory;
        let function = forks.add_reference(memory, Source::Function, 7, 3).unwrap();
        let other = forks.add_reference(memory, Source::Function, 0, 3).unwrap();
        let root = forks.add_reference(memory, Source::Root, 7, 9).unwrap();
        // The same function again is the same reference.
        assert_eq!(forks.add_reference(memory, Source::Function, 7, 3).unwrap(), function);
        assert_ne!(function, other);
        let one = list(&mut host, &mut forks, &[function, 0, root]);
        let two = list(&mut host, &mut forks, &[other]);
        assert_eq!(list(&mut host, &mut forks, &[function, 0, root]), one);

        let memory = &mut host.memory;
        let exception = forks.add_reference(memory, Source::Exception, 0, 0).unwrap();
        memory.store(VALUES, b"sixteen bytes ab");
        memory.store(VALUES + 16, &root.to_le_bytes());
        memory.store(VALUES + 20, &function.to_le_bytes());
        forks.define_exception(memory, exception, (7, 2, 40), (VALUES, 16), (VALUES + 16, 2)).unwrap();

        let (mut child, mut its) = child(&mut host, &mut forks);
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: None }).unwrap();
        for forks in [&mut forks, &mut its] {
            if forks.phase() == process_runtime::Phase::Saved {
                host.run(forks, Operation::Resume { failed: false }).unwrap();
            }
            let found = forks.reference(&host.memory, function).unwrap();
            assert_eq!((found.source, found.module, found.detail), (Source::Function, 7, 3));
            let found = forks.reference(&host.memory, root).unwrap();
            assert_eq!((found.source, found.module, found.detail), (Source::Root, 7, 9));
            assert_eq!(listed(&host, forks, one, 3), [function, 0, root]);
            assert_eq!(listed(&host, forks, two, 1), [other]);
            let found = forks.reference(&host.memory, exception).unwrap();
            assert_eq!((found.source, found.module, found.detail), (Source::Exception, 7, 40));
            assert_eq!(forks.exception_index(&host.memory, exception).unwrap(), 1);
        }
        let to = VALUES + 256;
        its.load_exception(&mut child.memory, exception, (7, 2, 40), (to, 16), (to + 16, 2)).unwrap();
        assert_eq!(child.memory.bytes[to as usize..][..16], *b"sixteen bytes ab");
        assert_eq!([child.memory.word(to + 16), child.memory.word(to + 20)], [root, function]);
        let another = its.load_exception(&mut child.memory, exception, (7, 3, 40), (to, 16), (to + 16, 2));
        assert_eq!(what(another), "a reference is another exception");

        host.run(&mut forks, Operation::Finish).unwrap();
        child.run(&mut its, Operation::Finish).unwrap();
        assert!(host.memory.mapped.is_empty() && child.memory.mapped.is_empty());
        assert_eq!(what(its.reference(&child.memory, function)), "a program saves or makes a reference outside a fork");
    }
}

/// `next` for a program with a linked list, a circle and objects that can only
/// be made from others.
#[test]
fn a_child_makes_each_object_after_what_it_needs() {
    for width in WIDTHS {
        let (mut host, mut forks) = saving(width);
        let mut layouts = Layouts::default();
        // A mutable pair, which can be made empty, and one that cannot.
        let shell = layouts.add(1, STRUCT, SHELL, 4, &[0, REFERENCE, REFERENCE], [0; 3]);
        let fixed = layouts.add(2, STRUCT, 0, 0, &[REFERENCE | NEEDED, REFERENCE], [0; 3]);
        let filled = layouts.add(3, ARRAY_NEW, 0, 0, &[REFERENCE | NEEDED], [0; 3]);
        let elements = layouts.add(4, ARRAY_FIXED, 0, 0, &[REFERENCE | NEEDED], [2, 0, 0]);
        let data = layouts.add(5, ARRAY_DATA, NEEDS_MADE, 1, &[0], [0, 8, 0]);
        layouts.give(&mut host, &mut forks, 7);

        let ids: Vec<u32> =
            (0..5).map(|_| forks.add_reference(&mut host.memory, Source::Struct, 0, 0).unwrap()).collect();
        let [a, b, c, d, e] = ids[..] else { unreachable!() };
        let number = forks.add_reference(&mut host.memory, Source::Number, 0, -5i32 as u32).unwrap();
        let exception = forks.add_reference(&mut host.memory, Source::Exception, 0, 0).unwrap();
        let root = forks.add_reference(&mut host.memory, Source::Root, 0, 1).unwrap();
        let two = 2u32.to_le_bytes();
        let object = |layout, ty, array, bytes, references| Object {
            module: 7, ty, layout, array, values: (VALUES, bytes), references, made: None,
        };
        // a needs b, b (a shell) refers to a; c is d three times; d is [e, exception].
        host.memory.store(VALUES, b"none");
        let of_a = list(&mut host, &mut forks, &[b, a]);
        forks.define_object(&mut host.memory, a, &object(fixed, 2, false, 0, of_a)).unwrap();
        let of_b = list(&mut host, &mut forks, &[a, number]);
        forks.define_object(&mut host.memory, b, &object(shell, 1, false, 4, of_b)).unwrap();
        host.memory.store(VALUES, &3u32.to_le_bytes());
        let of_c = list(&mut host, &mut forks, &[d, d, d]);
        forks.define_object(&mut host.memory, c, &object(filled, 3, true, 4, of_c)).unwrap();
        host.memory.store(VALUES, &two);
        let of_d = list(&mut host, &mut forks, &[e, exception]);
        forks.define_object(&mut host.memory, d, &object(elements, 4, true, 4, of_d)).unwrap();
        // e was made from bytes 100 to 102 of a segment, then changed.
        host.memory.store(VALUES + 4, b"xy");
        let made = [100 | 2 << 32, 0xdead];
        let from_data = Object { made: Some((data, made, 0)), ..object(data, 5, true, 6, 0) };
        assert_eq!(
            what(forks.define_object(&mut host.memory, e, &object(data, 5, true, 6, 0))),
            "an object does not say how it was made"
        );
        forks.define_object(&mut host.memory, e, &from_data).unwrap();
        host.memory.store(VALUES + 16, &a.to_le_bytes());
        forks.define_exception(&mut host.memory, exception, (0, 0, 0), (0, 0), (VALUES + 16, 1)).unwrap();

        let (mut child, mut its) = child(&mut host, &mut forks);
        // A module that is not there yet needs one of them for its imports.
        let records = {
            let mut bytes = [0; 8];
            let at = stack(&host) + width.bytes();
            child.memory.read(at, &mut bytes[..width.bytes() as usize]).unwrap();
            u64::from_le_bytes(bytes)
        };
        its.open_references(&mut child.memory, records, None).unwrap();
        let module = 7;
        let first = make_all(&mut child, &mut its, a);
        assert_eq!(first, [
            Make::Allocate { module, id: b },
            Make::Allocate { module: 0, id: number },
            Make::Allocate { module, id: a },
            Make::Fill { module, id: a },
            Make::Fill { module, id: b },
        ]);
        assert!(make_all(&mut child, &mut its, a).is_empty());

        // `ResumeChild` goes on with the rest.
        its.begin(Operation::ResumeChild { stack: stack(&host), own: None }).unwrap();
        child.finish(&mut its).unwrap();
        assert_eq!(child.made, [
            Make::Publish { module: 0, ordinal: 1, id: root },
            Make::Allocate { module, id: e },
            Make::Exception { module: 0, id: exception },
            Make::Allocate { module, id: d },
            Make::Allocate { module, id: c },
            Make::Fill { module, id: c },
            Make::Fill { module, id: d },
            Make::Fill { module, id: e },
        ]);

        let to = VALUES + 256;
        assert_eq!(its.value_bytes(&child.memory, e, module, data).unwrap(), 14);
        let none = its.load_object(&mut child.memory, e, module, (5, data), true, (to, 14)).unwrap();
        assert_eq!(none, 0);
        let mut expected = made[0].to_le_bytes().to_vec();
        expected.extend(two);
        expected.extend(b"xy");
        assert_eq!(child.memory.bytes[to as usize..][..14], expected);
        let of_b = its.load_object(&mut child.memory, b, module, (1, shell), false, (to, 4)).unwrap();
        assert_eq!(listed(&child, &mut its, of_b, 2), [a, number]);
        assert_eq!(its.value_bytes(&child.memory, number, module, 0).unwrap(), 4);
        its.load_object(&mut child.memory, number, module, (u32::MAX, 0), false, (to, 4)).unwrap();
        assert_eq!(child.memory.word(to), -5i32 as u32);
        assert_eq!(what(its.value_bytes(&child.memory, e, 0, data)), "a reference is another object");
        child.run(&mut its, Operation::Finish).unwrap();
        assert!(child.memory.mapped.is_empty());
    }
}

#[test]
fn objects_that_need_each_other_are_refused() {
    let (mut host, mut forks) = saving(Width::W32);
    let mut layouts = Layouts::default();
    let layout = layouts.add(1, STRUCT, 0, 0, &[REFERENCE | NEEDED], [0; 3]);
    layouts.give(&mut host, &mut forks, 0);
    let one = forks.add_reference(&mut host.memory, Source::Struct, 0, 0).unwrap();
    let two = forks.add_reference(&mut host.memory, Source::Struct, 0, 0).unwrap();
    for (id, other) in [(one, two), (two, one)] {
        let references = list(&mut host, &mut forks, &[other]);
        let object = Object { module: 0, ty: 1, layout, array: false, values: (VALUES, 0), references, made: None };
        assert_eq!(what(forks.define_object(&mut host.memory, id, &Object { ty: 2, ..object })), "an object has another layout");
        assert_eq!(what(forks.define_object(&mut host.memory, id, &Object { references: 0, ..object })), "an object does not fit its layout");
        forks.define_object(&mut host.memory, id, &object).unwrap();
        assert_eq!(what(forks.define_object(&mut host.memory, id, &object)), "no such reference is being saved");
    }
    let (mut child, mut its) = child(&mut host, &mut forks);
    let result = child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: None });
    assert_eq!(what(result), "objects need each other to be made");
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
    child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: None }).unwrap();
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
                if host.save(&mut forks, 0, frames, 24).unwrap() {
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
        let prefix = host.memory.map(PAGE).unwrap();

        let before = host.memory.mapped.clone();
        let mut child = Host { memory: host.memory.clone(), ..Host::new(width) };
        let mut its = child.thread(&[module(0), module(7)]);
        let mut records = [0; 8];
        child.memory.read(stack(&host) + width.bytes(), &mut records[..width.bytes() as usize]).unwrap();
        its.open_references(&mut child.memory, u64::from_le_bytes(records), Some(own)).unwrap();
        for (at, bytes) in takes(&mut child, &mut its) {
            assert!(at >= own.0 && at + bytes <= own.0 + own.1);
        }
        assert_eq!(child.memory.mapped, before);
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: Some((prefix, PAGE)) }).unwrap();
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
        child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: None }).unwrap();
        host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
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
        let mut layouts = Layouts::default();
        let layout = layouts.add(1, STRUCT, if round % 2 == 0 { SHELL } else { 0 }, 4, &[0, REFERENCE | NEEDED, REFERENCE], [0; 3]);
        layouts.give(&mut host, &mut forks, 7);
        let mut last = 0;
        for index in 0..6 {
            let id = forks.add_reference(&mut host.memory, Source::Struct, 0, 0).unwrap();
            let function = forks.add_reference(&mut host.memory, Source::Function, 7, index).unwrap();
            let references = list(&mut host, &mut forks, &[last, function]);
            let object = Object { module: 7, ty: 1, layout, array: false, values: (VALUES, 4), references, made: None };
            forks.define_object(&mut host.memory, id, &object).unwrap();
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
        let outcome = child.run(&mut its, Operation::ResumeChild { stack: stack(&host), own: None });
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
