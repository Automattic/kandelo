//! What a child reads lies in the program's own memory, so each part of it can
//! be wrong. Every test here damages one thing and expects the check that is
//! there for it. `a_changed_memory_never_causes_a_panic` in `forks.rs` damages
//! many things at random.

mod common;

use common::{ANCHOR, CHANNEL, Host, Memory, PAGE, module, replaying};
use process_runtime::{
    Error, Fault, Forks, Frame, Kind, Module, Operation, Phase, Program, Record, RecordCursor, TABLES, Width,
};

const WIDTHS: [Width; 2] = [Width::W32, Width::W64];
const MODULES: [u32; 2] = [0, 7];
/// More than one chunk of frames, part of the order and chunk of records hold.
const FRAMES: u32 = 4100;

fn what(error: Error) -> &'static str {
    match error {
        Error::Fault(Fault { what, .. }) => what,
        Error::Errno(errno) => panic!("{errno:?}"),
    }
}

/// A sealed fork: its innermost two frames are of module 7, the others of 0.
struct Saved {
    host: Host,
    /// What the child is given.
    stack: u64,
    /// The chunks of module 0's frames, of module 7's, and of the records.
    frames: [u64; 2],
    other: u64,
    records: [u64; 2],
}

/// Where the parts of a header of a chunk are.
const ROOT: u64 = 0;
const PREVIOUS: u64 = 1;
const NEXT: u64 = 2;
const SIZE: u64 = 3;
const USED: u64 = 4;
const LAST: u64 = 5;

impl Saved {
    fn new(width: Width) -> Self {
        let mut host = Host::new(width);
        let mut forks = host.thread(&MODULES.map(module));
        host.run(&mut forks, Operation::Save).unwrap();
        for function in 0..FRAMES {
            host.save(&mut forks, if function < 2 { 7 } else { 0 }, function, 24);
        }
        host.run(&mut forks, Operation::Seal).unwrap();
        let word = |at| read(&host.memory, width, at);
        let stack = word(ANCHOR);
        let after = |at| [at, word(at + field(width, NEXT))];
        let frames = after(stack / PAGE * PAGE);
        let records = after(forks.records());
        let stacks = record(&host.memory, width, records[0], Kind::Stacks);
        let other = word(stacks.at + 24 + 16 + 8) / PAGE * PAGE;
        assert!(frames[1] != 0 && records[1] != 0 && other != 0 && other != frames[0]);
        Self { host, stack, frames, other, records }
    }

    /// What a child makes of the memory after `damage`.
    fn child(&self, damage: impl FnOnce(&mut Memory)) -> Result<(), Error> {
        self.child_from(self.stack, None, damage)
    }

    fn child_from(
        &self, stack: u64, own: Option<(u64, u64)>, damage: impl FnOnce(&mut Memory),
    ) -> Result<(), Error> {
        let mut child = Host { memory: self.host.memory.clone(), ..Host::new(self.host.width) };
        damage(&mut child.memory);
        let mut forks = child.thread(&MODULES.map(module));
        let result = child.run(&mut forks, Operation::ResumeChild { stack, own }).and_then(|()| {
            let mut frames = [Frame::default(); 64];
            while forks.read_frames(&child.memory, &mut frames)? != 0 {}
            child.run(&mut forks, Operation::Finish)
        });
        if result.is_err() {
            // What is left may be too damaged to unmap, but the child is done.
            let _ = child.run(&mut forks, Operation::Cancel);
        }
        assert_eq!(forks.phase(), Phase::Idle);
        result
    }

    /// The header and contents of a record.
    fn record(&self, kind: Kind) -> Record {
        record(&self.host.memory, self.host.width, self.records[0], kind)
    }
}

fn field(width: Width, index: u64) -> u64 {
    8 + index * width.bytes()
}

fn read(memory: &Memory, width: Width, at: u64) -> u64 {
    let mut bytes = [0; 8];
    memory.read(at, &mut bytes[..width.bytes() as usize]).unwrap();
    u64::from_le_bytes(bytes)
}

fn record(memory: &Memory, width: Width, root: u64, kind: Kind) -> Record {
    let mut cursor = RecordCursor::new(width, root);
    loop {
        let record = cursor.next(memory).unwrap().expect("there is one");
        if record.kind == kind {
            return record;
        }
    }
}

/// Run each damage by itself. Undamaged memory must pass, or a refusal would
/// say nothing.
fn refuses(cases: &[(&str, &str, &dyn Fn(&Saved, &mut Memory))]) {
    for width in WIDTHS {
        let saved = Saved::new(width);
        saved.child(|_| {}).unwrap();
        for (damage, refusal, apply) in cases {
            let error = saved.child(|memory| apply(&saved, memory)).expect_err(damage);
            assert_eq!(what(error), *refusal, "{damage}, {width:?}");
        }
    }
}

/// Store one word of a chunk's header.
fn put(saved: &Saved, memory: &mut Memory, chunk: u64, index: u64, value: u64) {
    let width = saved.host.width;
    memory.store(chunk + field(width, index), &value.to_le_bytes()[..width.bytes() as usize]);
}

fn get(saved: &Saved, chunk: u64, index: u64) -> u64 {
    read(&saved.host.memory, saved.host.width, chunk + field(saved.host.width, index))
}

#[test]
fn chunks_of_frames() {
    const ELSEWHERE: &str = "a saved stack is at an impossible address";
    const UNKNOWN: &str = "memory does not hold a saved stack";
    const SIZED: &str = "a saved stack has an impossible size";
    const ORDER: &str = "a saved stack is not in order";
    refuses(&[
        ("next chunk within a page", ELSEWHERE, &|s, m| put(s, m, s.frames[0], NEXT, s.frames[1] + 16)),
        ("next chunk past the memory", "fork reached memory the program does not have", &|s, m| {
            put(s, m, s.frames[0], NEXT, m.bytes.len() as u64);
        }),
        ("magic", UNKNOWN, &|s, m| m.store(s.frames[1], b"KFCX")),
        ("version", UNKNOWN, &|s, m| m.store(s.frames[0] + 4, &[0xff])),
        ("flags", UNKNOWN, &|s, m| m.store(s.frames[0] + 6, &[1])),
        ("chunk of another stack", UNKNOWN, &|s, m| put(s, m, s.frames[1], ROOT, s.other)),
        ("another module's chunk", UNKNOWN, &|s, m| put(s, m, s.frames[0], NEXT, s.other)),
        ("no size", SIZED, &|s, m| put(s, m, s.frames[0], SIZE, 0)),
        ("part of a page", SIZED, &|s, m| put(s, m, s.frames[0], SIZE, PAGE + 16)),
        ("less than its header", SIZED, &|s, m| put(s, m, s.frames[1], USED, 8)),
        ("more than its size", SIZED, &|s, m| put(s, m, s.frames[1], USED, PAGE + 16)),
        ("a chunk before the first", ORDER, &|s, m| put(s, m, s.frames[0], PREVIOUS, s.frames[1])),
        ("no chunk before the second", ORDER, &|s, m| put(s, m, s.frames[1], PREVIOUS, 0)),
        ("a circle of two", ORDER, &|s, m| put(s, m, s.frames[1], NEXT, s.frames[0])),
        ("a circle of one", ORDER, &|s, m| put(s, m, s.frames[0], NEXT, s.frames[0])),
        ("another size than was mapped", "memory of a fork could not be unmapped", &|s, m| {
            put(s, m, s.frames[0], SIZE, 2 * PAGE);
        }),
    ]);
}

#[test]
fn frames() {
    const OUTSIDE: &str = "a saved frame is outside its chunk";
    const UNKNOWN: &str = "memory does not hold a saved frame";
    const WHOLE: &str = "a saved frame does not end where the next begins";
    /// The outermost frame, and the frame inward from `at`.
    fn outermost(s: &Saved) -> u64 {
        get(s, s.frames[0], LAST)
    }
    fn inward(s: &Saved, at: u64) -> u64 {
        get(s, at, 0)
    }
    /// The first frame in the second chunk.
    fn first(s: &Saved) -> u64 {
        let mut at = outermost(s);
        while inward(s, at) >= s.frames[1] {
            at = inward(s, at);
        }
        at
    }
    fn contents(s: &Saved, at: u64) -> u64 {
        at + (field(s.host.width, 3)).next_multiple_of(8)
    }
    refuses(&[
        ("in another chunk", OUTSIDE, &|s, m| put(s, m, s.frames[0], LAST, s.frames[0] + 128)),
        ("between frames", OUTSIDE, &|s, m| put(s, m, s.frames[0], LAST, outermost(s) + 4)),
        ("magic", UNKNOWN, &|s, m| m.store(outermost(s), b"KFCX")),
        ("version", UNKNOWN, &|s, m| m.store(outermost(s) + 4, &[0xff])),
        ("not committed", UNKNOWN, &|s, m| m.store(outermost(s) + 6, &[1])),
        ("size of the frame", WHOLE, &|s, m| put(s, m, outermost(s), 1, 256)),
        ("size of the node", WHOLE, &|s, m| put(s, m, outermost(s), 2, 16)),
        ("the outermost frame left out", WHOLE, &|s, m| put(s, m, s.frames[0], LAST, inward(s, outermost(s)))),
        ("a frame left out", WHOLE, &|s, m| {
            let next = inward(s, outermost(s));
            put(s, m, outermost(s), 0, inward(s, next));
        }),
        ("a frame after itself", "saved frames are not in order", &|s, m| {
            put(s, m, outermost(s), 0, outermost(s));
        }),
        ("no frames before the second chunk", "a saved stack ends before its first frame", &|s, m| {
            put(s, m, first(s), 0, 0);
        }),
        ("function", "a saved frame is of another function", &|s, m| {
            m.store(contents(s, outermost(s)), &[0xff; 4]);
        }),
    ]);
}

#[test]
fn chunks_of_records() {
    const UNKNOWN: &str = "memory does not hold the records of a fork";
    const SIZED: &str = "records of a fork have an impossible size";
    const ORDER: &str = "records of a fork are not in order";
    const COMPLETE: &str = "the records of a fork are not complete";
    refuses(&[
        ("first chunk within a page", "records of a fork are at an impossible address", &|s, m| {
            let width = s.host.width;
            m.store(s.stack + width.bytes(), &(s.records[0] as u32 + 16).to_le_bytes());
        }),
        ("magic", UNKNOWN, &|s, m| m.store(s.records[0], b"KFMX")),
        ("version", UNKNOWN, &|s, m| m.store(s.records[0] + 4, &[0xff])),
        ("unknown flag", UNKNOWN, &|s, m| m.store(s.records[0] + 7, &[0x80])),
        ("chunk of another list", UNKNOWN, &|s, m| put(s, m, s.records[1], ROOT, s.other)),
        ("no size", SIZED, &|s, m| put(s, m, s.records[0], SIZE, 0)),
        ("part of a page", SIZED, &|s, m| put(s, m, s.records[1], SIZE, PAGE + 16)),
        ("less than its header", SIZED, &|s, m| put(s, m, s.records[1], USED, 16)),
        ("more than its size", SIZED, &|s, m| put(s, m, s.records[0], USED, get(s, s.records[0], SIZE) + 16)),
        ("not a multiple of 8", SIZED, &|s, m| put(s, m, s.records[1], USED, get(s, s.records[1], USED) - 4)),
        ("no chunk before the second", ORDER, &|s, m| put(s, m, s.records[1], PREVIOUS, 0)),
        ("a circle of one", ORDER, &|s, m| put(s, m, s.records[0], NEXT, s.records[0])),
        ("first chunk not sealed", COMPLETE, &|s, m| {
            let flags = m.bytes[s.records[0] as usize + 6] & !sealed(s);
            m.store(s.records[0] + 6, &[flags]);
        }),
        ("second chunk not sealed", COMPLETE, &|s, m| m.store(s.records[1] + 6, &[0])),
    ]);
    /// The flag that only the second chunk's header has by itself.
    fn sealed(s: &Saved) -> u8 {
        s.host.memory.bytes[s.records[1] as usize + 6]
    }
}

#[test]
fn records() {
    const UNKNOWN: &str = "memory does not hold a record of a fork";
    const SIZED: &str = "a record of a fork has an impossible size";
    const ABSENT: &str = "a fork did not save this record";
    // From the contents back to the fields of the record's header.
    const MAGIC: u64 = 24;
    const VERSION: u64 = 20;
    const KIND: u64 = 18;
    const SIZE: u64 = 16;
    const CONTENTS: u64 = 12;
    const MODULE: u64 = 8;
    const OWNER: u64 = 4;
    fn shorter(s: &Saved, m: &mut Memory, kind: Kind) {
        let record = s.record(kind);
        m.store(record.at - CONTENTS, &(record.bytes - 1).to_le_bytes());
    }
    refuses(&[
        ("magic", UNKNOWN, &|s, m| m.store(s.record(Kind::Module).at - MAGIC, b"KFMX")),
        ("version", UNKNOWN, &|s, m| m.store(s.record(Kind::Table).at - VERSION, &[0xff])),
        ("kind", UNKNOWN, &|s, m| m.store(s.record(Kind::Table).at - KIND, &[0xff])),
        ("size", SIZED, &|s, m| m.store(s.record(Kind::Table).at - SIZE, &[0xf0])),
        ("past the end of its chunk", SIZED, &|s, m| {
            let record = s.record(Kind::Stacks);
            m.store(record.at - SIZE, &(PAGE as u32 + 32).to_le_bytes());
            m.store(record.at - CONTENTS, &(PAGE as u32).to_le_bytes());
        }),
        ("more than a record can hold", "a record of a fork is too large", &|s, m| {
            m.store(s.record(Kind::Table).at - CONTENTS, &[0xff; 4]);
        }),
        ("identity", "a module is not the one that was saved", &|s, m| m.store(s.record(Kind::Module).at, &[0xff])),
        ("size of the identity", "a module's record has an impossible size", &|s, m| shorter(s, m, Kind::Module)),
        ("another module's identity", "a fork did not save this record", &|s, m| {
            m.store(s.record(Kind::Module).at - MODULE, &[9]);
        }),
        ("no order", ABSENT, &|s, m| m.store(s.record(Kind::Order).at - OWNER, &[9])),
        ("no stacks", ABSENT, &|s, m| m.store(s.record(Kind::Stacks).at - OWNER, &[9])),
        ("no first part of the order", ABSENT, &|s, m| m.store(s.record(Kind::OrderPart).at - OWNER, &[9])),
    ]);
}

#[test]
fn the_order_of_the_frames() {
    const UNKNOWN: &str = "memory does not hold the order of a stack";
    const PART: &str = "memory does not hold part of the order of a stack";
    const PART_SIZED: &str = "part of the order of a stack has an impossible size";
    fn total(s: &Saved, m: &mut Memory, total: u32) {
        m.store(s.record(Kind::Order).at + 32, &total.to_le_bytes());
    }
    refuses(&[
        ("magic", UNKNOWN, &|s, m| m.store(s.record(Kind::Order).at, &[0])),
        ("number of parts", UNKNOWN, &|s, m| m.store(s.record(Kind::Order).at + 24, &[9])),
        ("another number of frames", PART_SIZED, &|s, m| total(s, m, FRAMES - 1)),
        ("number of a part", PART, &|s, m| m.store(s.record(Kind::OrderPart).at + 8, &[9])),
        ("frames in a part", PART, &|s, m| m.store(s.record(Kind::OrderPart).at + 16, &[9])),
        ("size", "the order of a stack has an impossible size", &|s, m| {
            let at = s.record(Kind::Order).at;
            m.store(at - 12, &[39]);
        }),
        ("the innermost frame of another module", "a module has fewer frames than the stack", &|s, m| {
            m.store(s.record(Kind::OrderPart).at + 24, &0u32.to_le_bytes());
        }),
        ("no such module", "this module cannot fork", &|s, m| {
            m.store(s.record(Kind::OrderPart).at + 24, &9u32.to_le_bytes());
        }),
    ]);
}

#[test]
fn where_the_stacks_are() {
    const UNKNOWN: &str = "memory does not hold where the stacks of a fork are";
    const MODULE: &str = "a stack is of no module, or a second one";
    refuses(&[
        ("magic", UNKNOWN, &|s, m| m.store(s.record(Kind::Stacks).at, &[0])),
        ("number of stacks", UNKNOWN, &|s, m| m.store(s.record(Kind::Stacks).at + 12, &[3])),
        ("unknown module", MODULE, &|s, m| m.store(s.record(Kind::Stacks).at + 24, &[9])),
        ("one module twice", MODULE, &|s, m| m.store(s.record(Kind::Stacks).at + 24 + 16, &[0])),
        ("no frames", "a module's stack has no frames", &|s, m| put(s, m, s.other, LAST, 0)),
        ("too short", "a fork did not save where its stacks are", &|s, m| {
            // The record of the references follows, and is the last one.
            let record = s.record(Kind::Stacks);
            let mut last = [0; 24];
            m.read(record.at + u64::from(record.bytes), &mut last).unwrap();
            m.store(record.at + 16, &last);
            m.store(record.at - 16, &40u32.to_le_bytes());
            m.store(record.at - 12, &16u32.to_le_bytes());
            put(s, m, s.records[1], USED, record.at + 40 - s.records[1]);
        }),
    ]);
}

#[test]
fn a_child_that_is_started_wrongly() {
    for width in WIDTHS {
        let saved = Saved::new(width);
        let other = saved.stack - saved.frames[0] + saved.other;
        let error = saved.child_from(other, None, |memory| {
            // Every module's globals begin with where the records are.
            let records = saved.records[0].to_le_bytes();
            memory.store(other + width.bytes(), &records[..width.bytes() as usize]);
        });
        assert_eq!(what(error.unwrap_err()), "a child starts from another stack than was saved");
        let error = saved.child_from(saved.stack, Some((0, PAGE)), |_| {});
        assert_eq!(what(error.unwrap_err()), "a vfork child has no memory of its own");
    }
}

/// Only 64-bit programs can name such an address.
#[test]
fn a_chunk_that_wraps_around_the_memory() {
    let saved = Saved::new(Width::W64);
    for chunk in [saved.frames[0], saved.records[0]] {
        let error = saved.child(|memory| put(&saved, memory, chunk, SIZE, PAGE.wrapping_neg())).unwrap_err();
        assert_eq!(what(error), "a range wraps around the program's memory");
    }
}

#[test]
fn a_module_that_calls_at_the_wrong_time() {
    let mut host = Host::new(Width::W32);
    let mut forks = Forks::new(Width::W32, CHANNEL);
    let error = forks.add_module(Module { prefix: 4, ..module(0) }).unwrap_err();
    assert_eq!(what(error), "a module has no room for its globals");

    let mut forks = host.thread(&[module(0)]);
    assert_eq!(what(forks.remove_module(7).unwrap_err()), "this module cannot fork");
    host.run(&mut forks, Operation::Save).unwrap();
    let memory = &mut host.memory;
    assert_eq!(what(forks.reserve_frame(memory, 7, 16).unwrap_err()), "this module cannot fork");
    // The part of the order is a record that is being saved.
    let error = forks.reserve_record(memory, Kind::Global, 0, 1, 16).unwrap_err();
    assert_eq!(what(error), "a record is saved within another");
    assert_eq!(what(forks.commit_record(memory, 16).unwrap_err()), "no such record is being saved");
    assert_eq!(what(host.run(&mut forks, Operation::Seal).unwrap_err()), "a fork saved no frames");
    assert!(host.memory.mapped.is_empty());

    // A frame that is replayed must be as large as it was.
    let mut forks = host.thread(&[replaying(0)]);
    host.run(&mut forks, Operation::Save).unwrap();
    host.save(&mut forks, 0, 1, 24);
    host.run(&mut forks, Operation::Seal).unwrap();
    host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
    let error = forks.replay_frame(&host.memory, 0, 32, true).unwrap_err();
    assert_eq!(what(error), "a saved frame has another size");
    assert_eq!(what(forks.replay_frame(&host.memory, 7, 24, true).unwrap_err()), "a module replays a frame out of order");
}

#[test]
fn an_operation_out_of_turn() {
    const OUT_OF_TURN: &str = "a fork is not where this belongs";
    let mut host = Host::new(Width::W32);
    let mut forks = host.thread(&[module(0)]);
    for operation in [Operation::Seal, Operation::Resume { failed: false }, Operation::Finish] {
        assert_eq!(what(forks.begin(operation).unwrap_err()), OUT_OF_TURN);
    }
    host.run(&mut forks, Operation::Save).unwrap();
    assert_eq!(what(forks.begin(Operation::Save).unwrap_err()), OUT_OF_TURN);
    host.save(&mut forks, 0, 1, 16);
    host.run(&mut forks, Operation::Seal).unwrap();
    assert_eq!(what(forks.begin(Operation::Finish).unwrap_err()), OUT_OF_TURN);
    // Nothing that was refused did any harm.
    host.run(&mut forks, Operation::Resume { failed: false }).unwrap();
    assert_eq!(host.frames(&mut forks).unwrap(), [(0, 1)]);
    host.run(&mut forks, Operation::Finish).unwrap();
}

#[test]
fn tables_that_cannot_be() {
    let mut forks = Forks::new(Width::W32, CHANNEL);
    assert_eq!(what(forks.mark_table(0, 0, 1, 1).unwrap_err()), "a table has no owner");
    let end = u64::from(u32::MAX);
    assert_eq!(what(forks.mark_table(0, 1, end, 1).unwrap_err()), "a changed page is beyond every table");
    assert_eq!(what(forks.mark_table(0, 1, u64::MAX, 1).unwrap_err()), "a changed page is beyond every table");
    forks.mark_table(0, 1, 4, 2).unwrap();
    assert_eq!(forks.changed_page(0, 1, 1).unwrap(), 5);
    assert_eq!(what(forks.changed_page(0, 1, 2).unwrap_err()), "a table has fewer changed pages");
    for owner in 2..=TABLES as u32 {
        forks.mark_table(0, owner, 0, 1).unwrap();
    }
    let error = forks.mark_table(0, TABLES as u32 + 1, 0, 1).unwrap_err();
    assert_eq!(what(error), "the program has too many tables");
}
