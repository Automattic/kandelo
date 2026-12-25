//! Stepping over a function body's instructions.
//!
//! WHY not only wasmparser: nearly all of a rewrite's time is this loop, and
//! a user waits for it when a program first starts. Most instructions are an
//! opcode with no immediate or one integer, which [`step`] skips itself. It
//! leaves the rest (vectors, garbage collection, atomics, tables and
//! anything newer) to wasmparser. It checks no types: the engine validates
//! the rewritten module.
use alloc::{format, vec::Vec};
use anyhow::{Context, Result};
use wasmparser::{BinaryReader, FrameKind, FrameStack, MemArg, VisitOperator, VisitSimdOperator};

pub(crate) fn malformed(error: wasmparser::BinaryReaderError) -> anyhow::Error {
    anyhow::Error::msg(format!("{error}"))
}

/// Decode the instruction at `bytes[at..]`, telling `visitor` if it is one
/// the plan needs, and return the position after it. `base` is the program
/// offset of `bytes[0]`.
#[inline]
pub(crate) fn step(bytes: &[u8], at: usize, base: usize, visitor: &mut Visitor) -> Result<usize> {
    let truncated = "a function body is truncated";
    let next = at + 1;
    let end = match bytes[at] {
        // unreachable, nop, else, throw_ref, return, catch_all, drop,
        // select, and the plain numeric instructions
        0x00 | 0x01 | 0x05 | 0x0a | 0x0f | 0x19..=0x1b | 0x45..=0xc4 => next,
        // catch, throw, rethrow, br, br_if, local.*, table.get, table.set,
        // i32.const, i64.const
        0x07..=0x09 | 0x0c | 0x0d | 0x20..=0x22 | 0x25 | 0x26 | 0x41 | 0x42 => {
            integer(bytes, next).context(truncated)?
        }
        // global.get, global.set
        opcode @ (0x23 | 0x24) => {
            let (global, length) = crate::read::leb(&bytes[next..])?;
            if visitor.moved == Some(global) {
                visitor.seen = Seen::Moved { opcode };
            }
            next + length
        }
        // end
        0x0b => {
            visitor.leave();
            next
        }
        // delegate, which also ends its try
        0x18 => {
            visitor.leave();
            integer(bytes, next).context(truncated)?
        }
        // loads and stores: an alignment without a memory index, an offset
        0x28..=0x3e if bytes.get(next).is_some_and(|&align| align < 0x40) => {
            integer(bytes, next + 1).context(truncated)?
        }
        // block, loop, if, try, with no type, a one-byte value type, or a
        // function type; reference types take the last arm
        opcode @ (0x02..=0x04 | 0x06)
            if bytes
                .get(next)
                .is_some_and(|&ty| !(0x41..0x65).contains(&ty)) =>
        {
            visitor.enter(opcode == 0x03);
            integer(bytes, next).context(truncated)?
        }
        0x10 => {
            let (function, length) = crate::read::leb(&bytes[next..])?;
            visitor.call(function, false);
            next + length
        }
        0x43 => next + 4,
        0x44 => next + 8,
        _ => {
            let mut reader = BinaryReader::new(&bytes[at..], base + at);
            reader.visit_operator(visitor).map_err(malformed)?;
            reader.original_position() - base
        }
    };
    anyhow::ensure!(end <= bytes.len(), truncated);
    Ok(end)
}

/// The position after the LEB128 integer at `bytes[at..]`.
#[inline]
fn integer(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let byte = *bytes.get(at)?;
        at += 1;
        if byte & 0x80 == 0 {
            return Some(at);
        }
    }
}

pub(crate) enum Seen {
    Nothing,
    /// A loop, and whether it is outside every other one.
    Loop {
        outermost: bool,
    },
    /// A call outside every loop that could close a cycle of calls.
    Call(Target, Tail),
    /// A 64-bit wait or not, and its memory operand.
    Wait(bool, MemArg),
    /// A use of the global that the rewrite moves.
    Moved {
        opcode: u8,
    },
}

/// The function a call runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// One the module defines, by index among those.
    Defined(u32),
    /// Known only when the call is made.
    Unknown,
}

/// Whether a call replaces its caller's frame.
pub(crate) type Tail = bool;

/// Picks out the few instructions the plan needs.
pub(crate) struct Visitor {
    imported: u32,
    side_module: bool,
    /// The index of the global that the rewrite moves, if it moves one.
    pub(crate) moved: Option<u32>,
    /// Whether each open block is a loop.
    blocks: Vec<bool>,
    /// How many of them are.
    loops: u32,
    /// What the last instruction was.
    pub(crate) seen: Seen,
}

impl Visitor {
    pub(crate) fn new(imported: u32, side_module: bool) -> Self {
        Visitor {
            imported,
            side_module,
            moved: None,
            blocks: Vec::new(),
            loops: 0,
            seen: Seen::Nothing,
        }
    }

    /// Start another function.
    pub(crate) fn reset(&mut self) {
        self.blocks.clear();
        self.loops = 0;
    }

    pub(crate) fn in_loop(&self) -> bool {
        self.loops > 0
    }

    #[inline]
    fn enter(&mut self, is_loop: bool) {
        self.blocks.push(is_loop);
        if is_loop {
            self.seen = Seen::Loop {
                outermost: self.loops == 0,
            };
            self.loops += 1;
        }
    }

    /// The function's own `end` finds no block.
    #[inline]
    fn leave(&mut self) {
        if self.blocks.pop() == Some(true) {
            self.loops -= 1;
        }
    }

    fn call(&mut self, function: u32, tail: Tail) {
        if let Some(defined) = function.checked_sub(self.imported) {
            self.site(Target::Defined(defined), tail);
        } else if self.side_module {
            // A side module's imports are other modules' functions, which
            // can call back. The host answers a program's imports, and runs
            // guest code only for calls that themselves pass a check.
            self.site(Target::Unknown, tail);
        }
    }

    /// A thread that reaches a call inside a loop has passed the loop's
    /// check since it entered the function.
    fn site(&mut self, target: Target, tail: Tail) {
        if !self.in_loop() {
            self.seen = Seen::Call(target, tail);
        }
    }
}

macro_rules! visit_one {
    (visit_loop $block:ident: $ty:ty) => {
        fn visit_loop(&mut self, _: $ty) { self.enter(true); }
    };
    (visit_block $block:ident: $ty:ty) => {
        fn visit_block(&mut self, _: $ty) { self.enter(false); }
    };
    (visit_if $block:ident: $ty:ty) => {
        fn visit_if(&mut self, _: $ty) { self.enter(false); }
    };
    (visit_try $block:ident: $ty:ty) => {
        fn visit_try(&mut self, _: $ty) { self.enter(false); }
    };
    (visit_try_table $block:ident: $ty:ty) => {
        fn visit_try_table(&mut self, _: $ty) { self.enter(false); }
    };
    (visit_memory_atomic_wait32 $memory:ident: $ty:ty) => {
        fn visit_memory_atomic_wait32(&mut self, memory: $ty) { self.seen = Seen::Wait(false, memory); }
    };
    (visit_memory_atomic_wait64 $memory:ident: $ty:ty) => {
        fn visit_memory_atomic_wait64(&mut self, memory: $ty) { self.seen = Seen::Wait(true, memory); }
    };
    (visit_call $function:ident: $ty:ty) => {
        fn visit_call(&mut self, function: $ty) { self.call(function, false); }
    };
    (visit_return_call $function:ident: $ty:ty) => {
        fn visit_return_call(&mut self, function: $ty) { self.call(function, true); }
    };
    (visit_call_indirect $($arg:ident: $ty:ty),*) => {
        fn visit_call_indirect(&mut self, $(_: $ty),*) { self.site(Target::Unknown, false); }
    };
    (visit_return_call_indirect $($arg:ident: $ty:ty),*) => {
        fn visit_return_call_indirect(&mut self, $(_: $ty),*) { self.site(Target::Unknown, true); }
    };
    (visit_call_ref $($arg:ident: $ty:ty),*) => {
        fn visit_call_ref(&mut self, $(_: $ty),*) { self.site(Target::Unknown, false); }
    };
    (visit_return_call_ref $($arg:ident: $ty:ty),*) => {
        fn visit_return_call_ref(&mut self, $(_: $ty),*) { self.site(Target::Unknown, true); }
    };
    ($visit:ident $($arg:ident: $ty:ty),*) => {
        #[inline]
        fn $visit(&mut self, $(_: $ty),*) {}
    };
}
macro_rules! visit_all {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $ty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        $( visit_one!($visit $($($arg: $ty),*)?); )*
    };
}

/// [`step`] decodes the instructions whose encoding depends on the frame, so
/// wasmparser sees none of them.
impl FrameStack for Visitor {
    fn current_frame(&self) -> Option<FrameKind> {
        Some(FrameKind::Block)
    }
}

impl<'a> VisitOperator<'a> for Visitor {
    type Output = ();

    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = ()>> {
        Some(self)
    }

    wasmparser::for_each_visit_operator!(visit_all);
}

impl<'a> VisitSimdOperator<'a> for Visitor {
    wasmparser::for_each_visit_simd_operator!(visit_all);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every instruction of these modules, at the offsets wasmparser finds.
    #[test]
    fn steps_match_wasmparser() {
        let module = wat::parse_str(
            r#"(module
              (type $pair (func (param i32) (result i32)))
              (type $box (struct (field i32)))
              (import "env" "memory" (memory 1 2 shared))
              (memory $other 1)
              (table 4 funcref)
              (global $g (mut i64) (i64.const -1))
              (tag $t (param i32))
              (func $f (param i32) (result i32)
                (local $x v128) (local $r (ref null $box)) (local $d f64)
                (local.set $x (v128.const i32x4 1 2 3 4))
                (local.set $x (i8x16.shuffle 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 (local.get $x) (local.get $x)))
                (local.set $r (struct.new $box (i32.const -300)))
                (local.set $d (f64.const 3.25))
                (drop (f32.const 1.5))
                (drop (i64.const 0x7fffffffffffffff))
                (block $out (result (ref null $box))
                  (local.get $r)
                )
                (local.set $r)
                (loop $l (param i32) (result i32)
                  (br_if $l (i32.const 0))
                  (br_table 0 0 (i32.const 0))
                  local.get 0
                ) (i32.const 1)
                drop drop i32.const 5
                (loop (type $pair) (drop) (i32.const 2))
                drop
                (loop (block (result (ref null $box)) (local.get $r)) drop
                  (try_table (catch $t 1) (nop)) try nop delegate 0
                  (loop (if (i32.const 1) (then (drop (call $f (i32.const 1))))))
                  (drop (call_indirect (type $pair) (i32.const 1) (i32.const 0))))
                try i32.const 1 throw $t catch $t drop catch_all rethrow 0 end
                try nop delegate 0
                (block $h (result i32)
                  (try_table (catch $t $h) (nop))
                  (i32.const 3))
                drop
                (i32.store8 $other offset=70000 (i32.const 0) (i32.const 1))
                (i64.store offset=5 align=1 (i32.const 0) (global.get $g))
                (drop (memory.atomic.wait32 offset=8 (i32.const 0) (i32.const 0) (i64.const -1)))
                (drop (memory.atomic.wait64 offset=16 (i32.const 0) (i64.const 0) (i64.const -1)))
                (memory.copy (i32.const 0) (i32.const 0) (i32.const 0))
                (memory.fill $other (i32.const 0) (i32.const 0) (i32.const 0))
                (drop (i32.trunc_sat_f64_s (local.get $d)))
                (drop (memory.size $other))
                (drop (select (result i32) (i32.const 1) (i32.const 2) (i32.const 3)))
                (drop (ref.func $f)) (drop (table.get (i32.const 0)))
                (if (i32.const 1) (then (nop)) (else (nop)))
                (call_indirect (type $pair) (call $f (i32.const 1)) (i32.const 0))
                (return_call $f)
              )
              (elem declare func $f)
            )"#,
        )
        .unwrap();
        let mut compared = 0;
        for payload in wasmparser::Parser::new(0).parse_all(&module) {
            let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() else {
                continue;
            };
            let expected: Vec<usize> = body
                .get_operators_reader()
                .unwrap()
                .into_iter_with_offsets()
                .map(|op| op.unwrap().1)
                .collect();
            let mut at = expected[0];
            let mut visitor = Visitor::new(0, false);
            visitor.moved = Some(0);
            let mut globals = 0;
            let mut steps = Vec::new();
            let (mut loops, mut waits, mut calls) = (Vec::new(), 0, Vec::new());
            while at < body.range().end {
                steps.push(at);
                at = step(&module[..body.range().end], at, 0, &mut visitor).unwrap();
                match core::mem::replace(&mut visitor.seen, Seen::Nothing) {
                    Seen::Loop { outermost } => loops.push(outermost),
                    Seen::Call(target, tail) => calls.push((target, tail)),
                    Seen::Wait(..) => waits += 1,
                    Seen::Moved { .. } => globals += 1,
                    Seen::Nothing => {}
                }
            }
            assert_eq!(steps, expected);
            assert_eq!(globals, 1);
            assert_eq!((loops, waits), ([true, true, true, false].to_vec(), 2));
            // Not the calls inside loops.
            let expected = [
                (Target::Defined(0), false),
                (Target::Unknown, false),
                (Target::Defined(0), true),
            ];
            assert_eq!(calls, expected);
            assert!(visitor.blocks.is_empty() && !visitor.in_loop());
            compared += steps.len();
        }
        assert!(compared > 80);
    }
}
