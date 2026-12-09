//! Which inline table guards a non-resumable function can skip or hoist.
//!
//! A guard brings this Worker's table copy up to date. Once it has run, every
//! table index this Worker already held is valid: another Worker's later
//! publication can only add entries this Worker has not been handed yet (or
//! reuse slots of unloaded modules, which a correct program no longer calls).
//! So a read whose index comes straight from `local.get L` needs no guard when
//! a guard has run on every path since `L` was last written. The only events
//! that invalidate that fact are writes to `L`; calls, atomics and other
//! synchronization do not, because they cannot change the value in `L`.
//!
//! Loops: a pointer that a loop reads but never writes (a `qsort` comparator,
//! a callback parameter) is checked once before the loop instead of once per
//! iteration. The hoisted guard runs on every loop entry, so it never adds a
//! guard per iteration.
//!
//! Resumable functions keep a guard on every read: a fork child resumes them
//! mid-body, past guards that ran in the parent.

use super::Key;
use super::SourceInstruction;
use std::collections::{BTreeMap, BTreeSet};
use wasmparser::Operator;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuardAction {
    /// The read's index local is already covered; emit no guard.
    Skip,
    /// Emit a guard before this `loop`; the loop's reads then need none.
    Hoist,
}

/// Per-function decisions keyed by source byte offset. Reads not listed keep
/// their guard; loops not listed get none.
#[derive(Default, Debug)]
pub struct GuardPlan {
    actions: BTreeMap<usize, GuardAction>,
}

impl GuardPlan {
    pub(crate) fn action(&self, offset: usize) -> Option<GuardAction> {
        self.actions.get(&offset).copied()
    }

    /// Number of reads that need no guard and loops that get one up front.
    pub fn counts(&self) -> (usize, usize) {
        let skipped = self
            .actions
            .values()
            .filter(|a| **a == GuardAction::Skip)
            .count();
        (skipped, self.actions.len() - skipped)
    }
}

/// Locals whose current value was obtained before the last guard on every
/// path. `None` marks unreachable code, the identity for path joins.
#[derive(Clone, Debug)]
struct Covered(Option<Vec<u64>>);

impl Covered {
    fn none(locals: usize) -> Self {
        Self(Some(vec![0; locals.div_ceil(64)]))
    }
    fn all(locals: usize) -> Self {
        Self(Some(vec![u64::MAX; locals.div_ceil(64)]))
    }
    fn unreachable() -> Self {
        Self(None)
    }
    fn contains(&self, local: u32) -> bool {
        match &self.0 {
            None => true,
            Some(bits) => bits
                .get(local as usize / 64)
                .is_some_and(|w| w & (1 << (local % 64)) != 0),
        }
    }
    fn remove(&mut self, local: u32) {
        if let Some(bits) = &mut self.0
            && let Some(w) = bits.get_mut(local as usize / 64)
        {
            *w &= !(1 << (local % 64));
        }
    }
    fn meet(&mut self, other: &Self) {
        match (&mut self.0, &other.0) {
            (_, None) => {}
            (None, Some(b)) => self.0 = Some(b.clone()),
            (Some(a), Some(b)) => a.iter_mut().zip(b).for_each(|(x, y)| *x &= y),
        }
    }
}

enum Kind {
    Block,
    Loop,
    If { entry: Covered, has_else: bool },
}

struct Frame {
    kind: Kind,
    /// Meet of every branch to this label (unused for loops: those branches
    /// return to the header, whose state excludes every local the loop writes).
    exit: Covered,
}

/// What a `loop` (by instruction ordinal) does with locals, nested code
/// included.
struct LoopLocals {
    /// Read as a table index and never written inside the loop.
    candidates: BTreeSet<u32>,
    /// Written anywhere inside the loop.
    writes: BTreeSet<u32>,
}

fn loop_locals(
    instructions: &[SourceInstruction<'_>],
    index_local: &dyn Fn(usize) -> Option<u32>,
) -> BTreeMap<usize, LoopLocals> {
    struct Open {
        at: usize,
        is_loop: bool,
        reads: BTreeSet<u32>,
        writes: BTreeSet<u32>,
    }
    let mut out = BTreeMap::new();
    let mut stack: Vec<Open> = Vec::new();
    for (i, source) in instructions.iter().enumerate() {
        match source.operation {
            Operator::Block { .. }
            | Operator::If { .. }
            | Operator::Try { .. }
            | Operator::TryTable { .. } => stack.push(Open {
                at: i,
                is_loop: false,
                reads: BTreeSet::new(),
                writes: BTreeSet::new(),
            }),
            Operator::Loop { .. } => stack.push(Open {
                at: i,
                is_loop: true,
                reads: BTreeSet::new(),
                writes: BTreeSet::new(),
            }),
            Operator::End | Operator::Delegate { .. } => {
                if let Some(open) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        parent.reads.extend(open.reads.iter().copied());
                        parent.writes.extend(open.writes.iter().copied());
                    }
                    if open.is_loop {
                        let candidates = open.reads.difference(&open.writes).copied().collect();
                        out.insert(
                            open.at,
                            LoopLocals {
                                candidates,
                                writes: open.writes,
                            },
                        );
                    }
                }
            }
            Operator::LocalSet { local_index } | Operator::LocalTee { local_index } => {
                if let Some(open) = stack.last_mut() {
                    open.writes.insert(local_index);
                }
            }
            _ => {
                if let (Some(local), Some(open)) = (index_local(i), stack.last_mut()) {
                    open.reads.insert(local);
                }
            }
        }
    }
    out
}

/// Plan one non-resumable body. `guarded(op)` names the reads that carry an
/// inline guard by default.
pub(super) fn plan(
    instructions: &[SourceInstruction<'_>],
    locals: usize,
    guarded: &dyn Fn(&Operator<'_>) -> Option<Key>,
) -> GuardPlan {
    // The index is the read's last operand, so it comes from `local.get L`
    // only when that is the instruction directly before the read. table.size
    // has no index and always keeps its guard.
    let index_local = |i: usize| -> Option<u32> {
        let key = guarded(&instructions[i].operation)?;
        if matches!(key, Key::Size(_)) || i == 0 {
            return None;
        }
        match instructions[i - 1].operation {
            Operator::LocalGet { local_index } => Some(local_index),
            _ => None,
        }
    };
    let loops = loop_locals(instructions, &index_local);
    let mut plan = GuardPlan::default();
    let mut covered = Covered::none(locals);
    // The function body is the outermost block.
    let mut stack = vec![Frame {
        kind: Kind::Block,
        exit: Covered::unreachable(),
    }];
    let merge_into = |stack: &mut Vec<Frame>, depth: u32, state: &Covered| {
        let Some(at) = stack.len().checked_sub(1 + depth as usize) else {
            return;
        };
        if !matches!(stack[at].kind, Kind::Loop) {
            stack[at].exit.meet(state);
        }
    };
    for (i, source) in instructions.iter().enumerate() {
        let offset = source.point.offset;
        match &source.operation {
            Operator::Block { .. } => stack.push(Frame {
                kind: Kind::Block,
                exit: Covered::unreachable(),
            }),
            Operator::Loop { .. } => {
                if let Some(inner) = loops.get(&i) {
                    if inner.candidates.iter().any(|&l| !covered.contains(l)) {
                        plan.actions.insert(offset, GuardAction::Hoist);
                        covered = Covered::all(locals);
                    }
                    // Header state: entry minus everything the loop writes.
                    for &local in &inner.writes {
                        covered.remove(local);
                    }
                }
                stack.push(Frame {
                    kind: Kind::Loop,
                    exit: Covered::unreachable(),
                });
            }
            Operator::If { .. } => stack.push(Frame {
                kind: Kind::If {
                    entry: covered.clone(),
                    has_else: false,
                },
                exit: Covered::unreachable(),
            }),
            Operator::Else => {
                if let Some(frame) = stack.last_mut()
                    && let Kind::If { entry, has_else } = &mut frame.kind
                {
                    frame.exit.meet(&covered);
                    covered = entry.clone();
                    *has_else = true;
                }
            }
            // Exceptions can leave from any point: nothing is known at a
            // handler or at a catch target.
            Operator::Try { .. } => stack.push(Frame {
                kind: Kind::Block,
                exit: Covered::unreachable(),
            }),
            Operator::Catch { .. } | Operator::CatchAll => {
                if let Some(frame) = stack.last_mut() {
                    frame.exit.meet(&covered);
                }
                covered = Covered::none(locals);
            }
            Operator::TryTable { .. } => {
                let nothing = Covered::none(locals);
                for frame in stack.iter_mut() {
                    frame.exit.meet(&nothing);
                }
                stack.push(Frame {
                    kind: Kind::Block,
                    exit: Covered::unreachable(),
                });
            }
            Operator::Delegate { .. } => {
                stack.pop();
                covered = Covered::none(locals);
            }
            Operator::End => {
                if let Some(frame) = stack.pop() {
                    match frame.kind {
                        Kind::Loop => {}
                        Kind::Block => covered.meet(&frame.exit),
                        Kind::If { entry, has_else } => {
                            covered.meet(&frame.exit);
                            if !has_else {
                                covered.meet(&entry);
                            }
                        }
                    }
                }
            }
            Operator::Br { relative_depth } => {
                merge_into(&mut stack, *relative_depth, &covered);
                covered = Covered::unreachable();
            }
            Operator::BrIf { relative_depth }
            | Operator::BrOnNull { relative_depth }
            | Operator::BrOnNonNull { relative_depth }
            | Operator::BrOnCast { relative_depth, .. }
            | Operator::BrOnCastFail { relative_depth, .. } => {
                merge_into(&mut stack, *relative_depth, &covered);
            }
            Operator::BrTable { targets } => {
                for depth in targets.targets().flatten().chain([targets.default()]) {
                    merge_into(&mut stack, depth, &covered);
                }
                covered = Covered::unreachable();
            }
            Operator::Return
            | Operator::Unreachable
            | Operator::Throw { .. }
            | Operator::ThrowRef
            | Operator::Rethrow { .. }
            | Operator::ReturnCall { .. }
            | Operator::ReturnCallRef { .. } => covered = Covered::unreachable(),
            Operator::LocalSet { local_index } | Operator::LocalTee { local_index } => {
                covered.remove(*local_index);
            }
            op => {
                if guarded(op).is_some() {
                    match index_local(i) {
                        Some(local) if covered.contains(local) => {
                            plan.actions.insert(offset, GuardAction::Skip);
                        }
                        // The guard runs here and covers every local.
                        _ => covered = Covered::all(locals),
                    }
                    if matches!(op, Operator::ReturnCallIndirect { .. }) {
                        covered = Covered::unreachable();
                    }
                }
            }
        }
    }
    plan
}
