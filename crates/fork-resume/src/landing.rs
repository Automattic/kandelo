//! Where a saved frame's operand stack is rebuilt.
//!
//! The instrumenter keeps no value of a frame on the operand stack across a
//! call that can fork, or across a construct that contains one. Before each it
//! pushes what the code needs again, from locals and by operators that have
//! one result and no effect. Such a sequence starts with only the operands
//! that belong to the enclosing constructs on the stack, and has a value of
//! its own on it from its first instruction to its last. So it starts at the
//! last instruction that the enclosing construct reaches with none of its own
//! operands on the stack, its *landing*, which the resume map does not record.
//!
//! A call can also have a marker right before it, `i32.const k; local.set l`,
//! which notes for a later capture that the frame is in call `k`. It is part
//! of the sequence, so it moves the landing of a call without operands. A
//! program can store a constant there itself, where the instrumenter wrote no
//! marker. The landing moves then too: storing the constant again changes
//! nothing.
//!
//! The instrumenter knows where it put each sequence, and refuses its own
//! output where this rule finds another place
//! (`crates/fork-instrument/src/resume_map.rs`).
use crate::program::{Program, Source};
use alloc::vec::Vec;
use anyhow::{Context, Result, ensure};
use wasmparser::{BinaryReader, FuncValidator, FunctionBody, Operator, ValidatorResources};

/// The landings of one activation, as offsets in its function body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Landings {
    /// The landing of each call that can be saved, by call ordinal.
    pub calls: Vec<CallLanding>,
    /// `[landing, opener]` of each construct that holds such a call and has
    /// operands of an enclosing construct below it, by opener.
    pub constructs: Vec<[u32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallLanding {
    pub at: u32,
    /// Where the call is, if it has no operands and the landing is a constant
    /// stored right before it. An instrumenter that wrote no marker there
    /// starts its sequence here.
    pub unmarked: Option<u32>,
}

impl Program {
    /// Where the generator restores each operand stack of activation
    /// `ordinal`, for the instrumenter to compare with where it wrote the
    /// code that does.
    pub fn landings<S: Source + ?Sized>(&self, source: &S, ordinal: u32) -> Result<Landings> {
        let activation = self.activation(ordinal)?;
        let (offset, bytes) = self.read_body(source, ordinal)?;
        let body = FunctionBody::new(BinaryReader::new(&bytes, offset));
        let mut validator = self.validator(activation.function)?;
        let mut locals = body.get_locals_reader()?;
        for _ in 0..locals.get_count() {
            let at = locals.original_position();
            let (count, ty) = locals.read()?;
            validator.define_locals(at, count, ty)?;
        }
        let mut walk = Walk::new(validator);
        let mut found = Landings::default();
        let (mut offsets, mut ops) = (Vec::new(), Vec::new());
        let mut reader = body.get_operators_reader()?;
        while found.calls.len() < activation.calls.len() {
            ensure!(!reader.eof(), "the function ends before its last saved call");
            let index = ops.len();
            offsets.push(u32::try_from(reader.original_position() - offset)?);
            ops.push(reader.read()?);
            walk.arrive(index);
            let end = u32::try_from(reader.original_position() - offset)?;
            if end == activation.calls[found.calls.len()] {
                let landing = walk.call_landing(&ops, index);
                found.calls.push(CallLanding {
                    at: offsets[landing],
                    unmarked: (landing != walk.landing()).then(|| offsets[index]),
                });
                for (level, outer) in walk.levels().iter().enumerate() {
                    if let Some(inner) = walk.levels().get(level + 1) {
                        let construct = [offsets[outer.landing], offsets[inner.opener]];
                        if walk.has_operands_below(level) && !found.constructs.contains(&construct) {
                            found.constructs.push(construct);
                        }
                    }
                }
            }
            walk.pass(index, offset + offsets[index] as usize, &ops[index])?;
        }
        Ok(found)
    }
}

/// A construct that is open where a [`Walk`] stands, or the function itself.
pub(crate) struct Level {
    /// The index of the instruction that opened it; 0 for the function.
    pub(crate) opener: usize,
    /// How many operands were on the stack when it was entered.
    height: usize,
    /// The last instruction directly in it that it reached with none of its
    /// own operands on the stack.
    pub(crate) landing: usize,
}

/// A pass over a function body from its start, one instruction at a time.
pub(crate) struct Walk {
    pub(crate) validator: FuncValidator<ValidatorResources>,
    levels: Vec<Level>,
}

impl Walk {
    /// `validator` knows the function's locals.
    pub(crate) fn new(validator: FuncValidator<ValidatorResources>) -> Self {
        Walk {
            validator,
            levels: alloc::vec![Level { opener: 0, height: 0, landing: 0 }],
        }
    }

    /// The landing of the call at `index`, where the walk has arrived.
    pub(crate) fn call_landing(&self, ops: &[Operator<'_>], index: usize) -> usize {
        let landing = self.landing();
        match ops[..landing] {
            // WHY no check that it is the instrumenter's: storing a constant
            // again right after it was stored changes nothing.
            [.., Operator::I32Const { .. }, Operator::LocalSet { .. }] if landing == index => {
                index - 2
            }
            _ => landing,
        }
    }

    /// The landing in the innermost open construct, markers aside.
    fn landing(&self) -> usize {
        self.levels.last().expect("the walk is inside the function").landing
    }

    /// The open constructs, outermost first.
    pub(crate) fn levels(&self) -> &[Level] {
        &self.levels
    }

    /// Whether operands of the construct at `level` lie below the one open
    /// inside it.
    pub(crate) fn has_operands_below(&self, level: usize) -> bool {
        self.levels[level + 1].height != self.levels[level].height
    }

    /// Arrive at instruction `index`: what [`Walk::levels`] says of a call is
    /// complete once the walk has arrived there.
    pub(crate) fn arrive(&mut self, index: usize) {
        let height = self.validator.operand_stack_height() as usize;
        if let Some(level) = self.levels.last_mut().filter(|level| level.height == height) {
            level.landing = index;
        }
    }

    /// Go past instruction `index`, `operator`, at `offset` in the program.
    pub(crate) fn pass(&mut self, index: usize, offset: usize, operator: &Operator<'_>) -> Result<()> {
        self.validator.op(offset, operator)?;
        match operator {
            Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::TryTable { .. }
            | Operator::Try { .. } => {
                let frame = self.validator.get_control_frame(0).context("missing control frame")?;
                self.levels.push(Level {
                    opener: index,
                    height: frame.height,
                    landing: index + 1,
                });
            }
            Operator::End | Operator::Delegate { .. } => {
                self.levels.pop();
            }
            _ => {}
        }
        Ok(())
    }
}
