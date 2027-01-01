//! Which loops go round without a `longjmp`.
//!
//! A compiler puts the body of a function that calls `setjmp` in a loop, which
//! goes round when a `longjmp` arrives. No program computes for ever in that
//! loop alone, so it needs no poll.

use wasmparser::{Catch, FunctionBody, Operator};

use crate::scan::{is_longjmp, text};

/// The ways to get to a place in the code.
#[derive(Clone, Copy, Default)]
struct Ways {
    /// There is one.
    any: bool,
    /// For each open loop, from the outermost, whether one leads here from the
    /// loop's beginning without a `longjmp`.
    direct: u128,
}

impl Ways {
    fn add(&mut self, other: Self) {
        self.any |= other.any;
        self.direct |= other.direct;
    }
}

struct Open {
    /// Its number in the function, if it is a loop.
    repeats: Option<usize>,
    /// How many loops it is in.
    loops: u32,
    /// The ways to where it begins, and to where it ends.
    begin: Ways,
    end: Ways,
    /// An `if` without an `else` so far.
    may_skip: bool,
}

/// Whether each loop of `body`, in order, goes round without a `longjmp`.
pub(crate) fn without_longjmp(body: &FunctionBody<'_>, longjmp_tag: Option<u32>) -> Result<Vec<bool>, String> {
    let mut passes = Vec::new();
    let mut open = vec![Open { repeats: None, loops: 0, begin: Ways::default(), end: Ways::default(), may_skip: false }];
    let mut here = Ways { any: true, direct: 0 };
    let mut reader = body.get_operators_reader().map_err(text)?;
    while !reader.eof() {
        let operator = reader.read().map_err(text)?;
        let loops = open.last().map_or(0, |last| last.loops + u32::from(last.repeats.is_some()));
        let mut branch = |relative: u32, ways: Ways| {
            let Some(at) = open.len().checked_sub(1 + relative as usize) else { return };
            let target = &mut open[at];
            if !ways.any {
            } else if let Some(number) = target.repeats {
                // Too many to tell apart count as direct.
                passes[number] |= bit(target.loops) == 0 || ways.direct & bit(target.loops) != 0;
            } else {
                target.end.add(Ways { any: true, direct: ways.direct & (bit(target.loops).wrapping_sub(1)) });
            }
        };
        match &operator {
            Operator::Br { relative_depth } => branch(*relative_depth, here),
            Operator::BrIf { relative_depth }
            | Operator::BrOnNull { relative_depth }
            | Operator::BrOnNonNull { relative_depth }
            | Operator::BrOnCast { relative_depth, .. }
            | Operator::BrOnCastFail { relative_depth, .. } => branch(*relative_depth, here),
            Operator::BrTable { targets } => {
                for target in targets.targets() {
                    branch(target.map_err(text)?, here);
                }
                branch(targets.default(), here);
            }
            Operator::TryTable { try_table } => {
                for catch in &try_table.catches {
                    let (Catch::One { label, .. } | Catch::OneRef { label, .. } | Catch::All { label } | Catch::AllRef { label }) = *catch;
                    branch(label, if is_longjmp(catch, longjmp_tag) { Ways { any: here.any, direct: 0 } } else { here });
                }
            }
            _ => {}
        }
        match operator {
            Operator::Loop { .. } => {
                open.push(Open { repeats: Some(passes.len()), loops, begin: here, end: Ways::default(), may_skip: false });
                passes.push(false);
                here.direct |= if here.any { bit(loops) } else { 0 };
            }
            Operator::Block { .. } | Operator::If { .. } | Operator::Try { .. } | Operator::TryTable { .. } => {
                let may_skip = matches!(operator, Operator::If { .. });
                open.push(Open { repeats: None, loops, begin: here, end: Ways::default(), may_skip });
            }
            Operator::Else | Operator::Catch { .. } | Operator::CatchAll => {
                let last = open.last_mut().ok_or("unbalanced blocks")?;
                last.end.add(here);
                last.may_skip = false;
                here = last.begin;
                if matches!(operator, Operator::Catch { tag_index } if Some(tag_index) == longjmp_tag) {
                    here.direct = 0;
                }
            }
            Operator::End | Operator::Delegate { .. } => {
                let last = open.pop().ok_or("unbalanced blocks")?;
                here.add(last.end);
                if last.may_skip {
                    here.add(last.begin);
                }
                here.direct &= bit(last.loops).wrapping_sub(1);
            }
            Operator::Br { .. }
            | Operator::BrTable { .. }
            | Operator::Return
            | Operator::Unreachable
            | Operator::Throw { .. }
            | Operator::ThrowRef
            | Operator::Rethrow { .. }
            | Operator::ReturnCall { .. }
            | Operator::ReturnCallIndirect { .. }
            | Operator::ReturnCallRef { .. } => here = Ways::default(),
            _ => {}
        }
    }
    Ok(passes)
}

/// The bit of the loop that is in `loops` others, or 0 if there are too many.
fn bit(loops: u32) -> u128 {
    1u128.checked_shl(loops).unwrap_or(0)
}
