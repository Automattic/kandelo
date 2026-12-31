//! Copying a program with its checks spliced in.
use crate::decode::Tail;
use crate::plan::{Channel, Plan, Wait, What};
use crate::read::{Source, Window};
use alloc::vec::Vec;
use anyhow::Result;
use kandelo_shared::retirement::{CHECKS_PER_WAIT, WAIT_SLICE_NS, WORD_OFFSET};

/// Where the rewritten program goes, in order.
pub trait Sink {
    fn write(&mut self, bytes: &[u8]) -> Result<()>;
}

impl Sink for Vec<u8> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.extend_from_slice(bytes);
        Ok(())
    }
}

/// A part of the output, in order.
pub(crate) enum Piece<'p> {
    /// The program's bytes between two offsets.
    Copy(usize, usize),
    Insert(&'p [u8]),
}

/// More locals than any function gains.
pub(crate) const MAX_NEW_LOCALS: u32 = 8;

/// Longest run of the program copied at once.
const COPY: usize = 1 << 20;
/// Output gathered before it goes to the sink, which may be a host call.
const FLUSH: usize = 1 << 18;

impl Plan {
    /// Write the rewritten module. `source` is the program the plan was made
    /// from.
    pub fn write<S: Source + ?Sized>(&self, source: &S, sink: &mut dyn Sink) -> Result<()> {
        let mut window = Window::new(source);
        let mut buffer = Vec::with_capacity(FLUSH + COPY);
        pieces(self, &mut |piece| {
            match piece {
                Piece::Insert(bytes) => buffer.extend_from_slice(bytes),
                Piece::Copy(mut start, end) => {
                    while start < end {
                        let next = end.min(start + COPY);
                        buffer.extend_from_slice(window.get(start, next - start)?);
                        start = next;
                        if buffer.len() >= FLUSH {
                            sink.write(&buffer)?;
                            buffer.clear();
                        }
                    }
                }
            }
            Ok(())
        })?;
        sink.write(&buffer)
    }
}

type Each<'e> = &'e mut dyn FnMut(Piece<'_>) -> Result<()>;

/// The output, piece by piece.
pub(crate) fn pieces(plan: &Plan, each: Each<'_>) -> Result<()> {
    let [code, contents, end] = plan.code;
    let mut splices = plan.splices.iter().peekable();
    let mut at = 0;
    while let Some(splice) = splices.next_if(|splice| splice.start <= code) {
        each(Piece::Copy(at, splice.start))?;
        each(Piece::Insert(&splice.bytes))?;
        at = splice.end;
    }
    each(Piece::Copy(at, code))?;
    let mut header = Vec::new();
    header.push(10);
    header.leb(u64::from(plan.code_length));
    each(Piece::Insert(&header))?;
    at = contents;
    for index in 0..plan.functions.len() {
        if plan.changes(index) {
            let function = &plan.functions[index];
            each(Piece::Copy(at, function.size as usize))?;
            let mut size = Vec::new();
            size.leb(body_length(plan, index) as u64);
            each(Piece::Insert(&size))?;
            body(plan, index, each)?;
            at = function.end as usize;
        }
    }
    each(Piece::Copy(at, end))?;
    at = end;
    for splice in splices {
        each(Piece::Copy(at, splice.start))?;
        each(Piece::Insert(&splice.bytes))?;
        at = splice.end;
    }
    each(Piece::Copy(at, plan.length))
}

pub(crate) fn body_length(plan: &Plan, index: usize) -> usize {
    let mut length = 0;
    // Measuring does not fail.
    let _ = body(plan, index, &mut |piece| {
        length += match piece {
            Piece::Copy(start, end) => end - start,
            Piece::Insert(bytes) => bytes.len(),
        };
        Ok(())
    });
    length
}

/// A changed function's body.
fn body(plan: &Plan, index: usize, each: Each<'_>) -> Result<()> {
    let function = &plan.functions[index];
    let skipped = function.skipped;
    let points = plan
        .points(index)
        .iter()
        .filter(|point| !skipped || matches!(point.what, What::Moved { .. }));
    let waits = if skipped { &[] } else { plan.waits(index) };
    let pointer = if plan.memory64 { I64 } else { I32 };
    let mut new = Vec::new();
    let mut groups = 0;
    // The channel's address, for the checks in loops.
    let link = function.first_local;
    if points
        .clone()
        .any(|point| matches!(point.what, What::Channel))
    {
        new.extend_from_slice(&[1, pointer]);
        groups += 1;
    }
    let locals = link + groups;
    if !waits.is_empty() {
        new.extend_from_slice(&[1, pointer, 2, I32, 3, I64]);
        groups += 3;
    }
    let mut count = Vec::new();
    count.leb(u64::from(function.group_count) + u64::from(groups));
    each(Piece::Insert(&count))?;
    each(Piece::Copy(
        function.groups as usize,
        function.code as usize,
    ))?;

    each(Piece::Insert(&new))?;

    let mut at = function.code as usize;
    let mut waits = waits.iter();
    for point in points {
        each(Piece::Copy(at, point.at as usize))?;
        at = point.at as usize;
        new.clear();
        match point.what {
            What::Channel => {
                write_channel(&mut new, plan);
                new.op(LOCAL_SET, link);
            }
            What::Loop => {
                if plan.channel.is_some() {
                    write_loop_check(&mut new, link, plan.memory64);
                }
                write_count(&mut new, plan);
            }
            What::Call { tail, .. } => {
                if plan.channel.is_some() {
                    write_call_check(&mut new, plan, tail);
                }
                write_count(&mut new, plan);
            }
            What::Moved { opcode, end } => {
                new.op(opcode, plan.moved);
                at = end as usize;
            }
            What::Wait => {
                let Some(wait) = waits.next() else { continue };
                write_wait(&mut new, wait, link, plan.memory64, locals);
                at = wait.end as usize;
            }
        }
        each(Piece::Insert(&new))?;
    }
    each(Piece::Copy(at, function.end as usize))
}

const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const EMPTY_BLOCK: u8 = 0x40;
const UNREACHABLE: u8 = 0x00;
const LOOP: u8 = 0x03;
const IF: u8 = 0x04;
const END: u8 = 0x0b;
const BR_IF: u8 = 0x0d;
const DROP: u8 = 0x1a;
const SELECT: u8 = 0x1b;
const LOCAL_GET: u8 = 0x20;
const LOCAL_SET: u8 = 0x21;
const LOCAL_TEE: u8 = 0x22;
const GLOBAL_GET: u8 = 0x23;
const GLOBAL_SET: u8 = 0x24;
const I32_LOAD: u8 = 0x28;
const I64_LOAD: u8 = 0x29;
const I32_CONST: u8 = 0x41;
const I64_CONST: u8 = 0x42;
const I32_EQZ: u8 = 0x45;
const I32_EQ: u8 = 0x46;
const I64_EQZ: u8 = 0x50;
const I64_LT_S: u8 = 0x53;
const I64_LT_U: u8 = 0x54;
const I64_GT_S: u8 = 0x55;
const I32_ADD: u8 = 0x6a;
const I32_AND: u8 = 0x71;
const I64_SUB: u8 = 0x7d;
const ATOMIC: u8 = 0xfe;
const WAIT32: u8 = 0x01;
const WAIT64: u8 = 0x02;
const I32_ATOMIC_LOAD: u8 = 0x10;
const I64_ATOMIC_LOAD: u8 = 0x11;

/// The channel's address. A mutable imported global is a load from memory
/// each time, which is why the checks in loops do not read it.
fn write_channel(out: &mut Vec<u8>, plan: &Plan) {
    match plan.channel {
        Some(Channel::Global(global)) => out.op(GLOBAL_GET, global),
        Some(Channel::Address(address)) if plan.memory64 => {
            out.push(I64_CONST);
            out.signed(address as i64);
        }
        Some(Channel::Address(address)) => {
            out.push(I32_CONST);
            out.signed(i64::from(address as u32 as i32));
        }
        // Only a program in a memory group has none, and it gets no checks.
        None => {}
    }
}

/// `if ((link = link->retirement word) == 0) trap`.
///
/// The word holds the channel's address until the host retires the thread,
/// so each check loads from the address the check before it loaded.
///
/// WHY: an engine may move an ordinary load of an unchanging address out of
/// a loop that writes no memory, and then never see the host's store.
/// JavaScriptCore does. It cannot move this one, whose address each pass
/// learns from the last. An atomic load would stay too, but JavaScriptCore
/// forgets all it knows about memory at one, which slows the rest of the
/// loop: PHP by 11% where this costs 2%.
fn write_loop_check(out: &mut Vec<u8>, link: u32, memory64: bool) {
    out.op(LOCAL_GET, link);
    write_load(out, memory64, false);
    out.op(LOCAL_TEE, link);
    write_trap_if_zero(out, memory64);
}

/// `if (retirement word == 0) trap`, before a call outside every loop.
///
/// An ordinary load does: each pass through a cycle of calls enters the
/// function again. The exception is a tail call, which an engine may compile
/// as a loop, so that one's load is atomic.
fn write_call_check(out: &mut Vec<u8>, plan: &Plan, tail: Tail) {
    write_channel(out, plan);
    write_load(out, plan.memory64, tail);
    write_trap_if_zero(out, plan.memory64);
}

/// Load the retirement word of the channel whose address is on the stack.
fn write_load(out: &mut Vec<u8>, memory64: bool, atomic: bool) {
    match (atomic, memory64) {
        (false, false) => out.extend_from_slice(&[I32_LOAD, 2]),
        (false, true) => out.extend_from_slice(&[I64_LOAD, 3]),
        (true, false) => out.extend_from_slice(&[ATOMIC, I32_ATOMIC_LOAD, 2]),
        (true, true) => out.extend_from_slice(&[ATOMIC, I64_ATOMIC_LOAD, 3]),
    }
    out.leb(WORD_OFFSET as u64);
}

/// The counter: a mutable i32 global of the module's own, from 0.
pub(crate) const COUNTER: [u8; 5] = [I32, 1, I32_CONST, 0, END];

/// `if (++counter % CHECKS_PER_WAIT == 0) memory.atomic.wait32(0, *0, 0)`.
///
/// A check needs a host that clears the word. When a page is reloaded, the
/// kernel's Worker and the supervisor are gone before the programs, and
/// JavaScriptCore stops a Worker's Wasm only where the engine itself looks
/// for it. A wait looks, also one for no time, if the value is the expected
/// one. A call into JavaScript does not surely do so.
///
/// WHY a global and not a local: a local begins again in each call, so loops
/// that call each other could go round for hours before one of them counts
/// far enough. With one counter there are never more than `CHECKS_PER_WAIT`
/// checks between two waits.
///
/// WHY address 0: any aligned word of a shared memory does. Nobody waits for
/// this one, and if another thread changes it in between, the wait ends at
/// once and the next one looks.
fn write_count(out: &mut Vec<u8>, plan: &Plan) {
    out.op(GLOBAL_GET, plan.counter);
    out.extend_from_slice(&[I32_CONST, 1, I32_ADD]);
    out.op(GLOBAL_SET, plan.counter);
    out.op(GLOBAL_GET, plan.counter);
    out.push(I32_CONST);
    out.signed(i64::from(CHECKS_PER_WAIT - 1));
    out.extend_from_slice(&[I32_AND, I32_EQZ, IF, EMPTY_BLOCK]);
    let address = if plan.memory64 { I64_CONST } else { I32_CONST };
    out.extend_from_slice(&[address, 0, address, 0, I32_LOAD, 2, 0]);
    out.extend_from_slice(&[I64_CONST, 0, ATOMIC, WAIT32, 2, 0, DROP, END]);
}

fn write_trap_if_zero(out: &mut Vec<u8>, memory64: bool) {
    let is_zero = if memory64 { I64_EQZ } else { I32_EQZ };
    out.extend_from_slice(&[is_zero, IF, EMPTY_BLOCK, UNREACHABLE, END]);
}

/// A wait in slices, with a check before each.
///
/// A slice that ends without a wake asks again, so nothing here depends on
/// how long a slice is; it bounds how long a retired thread takes to look.
/// A program that changes the value before it wakes a waiter, as one must,
/// loses no wake between two slices: the next slice finds the value changed
/// and returns 1, as a wait that begins after the change does. A finite wait
/// ends once its slices add up to its timeout.
fn write_wait(out: &mut Vec<u8>, wait: &Wait, link: u32, memory64: bool, locals: u32) {
    let address = locals;
    let result = locals + 2;
    let expected = if wait.wide { locals + 3 } else { locals + 1 };
    let (timeout, slice) = (locals + 4, locals + 5);
    out.op(LOCAL_SET, timeout);
    out.op(LOCAL_SET, expected);
    out.op(LOCAL_SET, address);
    out.extend_from_slice(&[LOOP, EMPTY_BLOCK]);
    write_loop_check(out, link, memory64);
    // slice = min(timeout, WAIT_SLICE_NS), a negative timeout being infinite.
    out.op(LOCAL_GET, timeout);
    out.push(I64_CONST);
    out.signed(WAIT_SLICE_NS);
    out.op(LOCAL_GET, timeout);
    out.push(I64_CONST);
    out.signed(WAIT_SLICE_NS);
    out.push(I64_LT_U);
    out.push(SELECT);
    out.op(LOCAL_SET, slice);
    out.op(LOCAL_GET, address);
    out.op(LOCAL_GET, expected);
    out.op(LOCAL_GET, slice);
    let align = if wait.wide { 3 } else { 2 };
    out.extend_from_slice(&[ATOMIC, if wait.wide { WAIT64 } else { WAIT32 }]);
    if wait.memory == 0 {
        out.push(align);
    } else {
        out.push(align | 0x40);
        out.leb(u64::from(wait.memory));
    }
    out.leb(wait.offset);
    out.op(LOCAL_SET, result);
    // Timed out (2): go on if the wait is infinite or has time left.
    out.op(LOCAL_GET, result);
    out.extend_from_slice(&[I32_CONST, 2, I32_EQ, IF, EMPTY_BLOCK]);
    out.op(LOCAL_GET, timeout);
    out.extend_from_slice(&[I64_CONST, 0, I64_LT_S, BR_IF, 1]);
    out.op(LOCAL_GET, timeout);
    out.op(LOCAL_GET, slice);
    out.push(I64_SUB);
    out.op(LOCAL_TEE, timeout);
    out.extend_from_slice(&[I64_CONST, 0, I64_GT_S, BR_IF, 1, END, END]);
    out.op(LOCAL_GET, result);
}

/// Writing the binary format's integers.
pub(crate) trait Emit {
    fn leb(&mut self, value: u64);
    fn signed(&mut self, value: i64);
    fn op(&mut self, op: u8, index: u32);
}

impl Emit for Vec<u8> {
    fn leb(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.push(value as u8 | 0x80);
            value >>= 7;
        }
        self.push(value as u8);
    }

    fn signed(&mut self, mut value: i64) {
        loop {
            let byte = value as u8 & 0x7f;
            value >>= 7;
            if (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0) {
                self.push(byte);
                return;
            }
            self.push(byte | 0x80);
        }
    }

    fn op(&mut self, op: u8, index: u32) {
        self.push(op);
        self.leb(u64::from(index));
    }
}

pub(crate) fn leb_length(value: u64) -> usize {
    let mut length = 1;
    let mut value = value >> 7;
    while value != 0 {
        length += 1;
        value >>= 7;
    }
    length
}
