//! Where a source function may keep translated pages in locals.
//!
//! A *region* is a maximal nest of source loops that contains no barrier:
//! no call of any kind, no atomic memory operation (including wait and
//! notify), no `atomic.fence` and no `memory.grow`. Inside a region a
//! replica can acknowledge an image pause only at a loop-header safe point,
//! and the poll reports when it did, so a translation read from the page
//! table stays valid until that report. See the README's page cache section
//! for the argument.
//!
//! Plain loads and stores inside a region share up to [`SLOTS`] slots per
//! function, keyed by the local their address expression starts from and by
//! direction (a read slot never serves a write). The rewrite invalidates
//! every slot just before each region's outermost `loop`; structured
//! control flow reaches the rest of a region only through that loop or from
//! inside it.
use std::collections::{BTreeMap, BTreeSet};
use wasmparser::{FunctionBody, Operator as O};

use super::{Access, access, layout};

/// Slots per function: a tag (the page base, zero-extended) and a delta
/// (frame minus page base) each.
pub(crate) const SLOTS: usize = 8;

pub(crate) struct Plan {
    /// Slots the function uses.
    pub slots: u32,
    /// For each memory access in operator order, its slot, if cached.
    pub sites: Vec<Option<u32>>,
    /// Block ordinals (blocks, ifs, loops and trys, counted as they open)
    /// of the loops that head a region.
    pub heads: BTreeSet<u32>,
}

/// Whether an access may use the cache: a plain load or store whose offset
/// and width fit in one page (an atomic one is a barrier instead).
fn cacheable(a: &Access) -> bool {
    !a.atomic && a.memarg.offset + (1u64 << a.memarg.max_align) <= u64::from(layout::PAGE_BYTES)
}

fn barrier(op: &O<'_>) -> bool {
    match op {
        O::Call { .. }
        | O::CallIndirect { .. }
        | O::CallRef { .. }
        | O::ReturnCall { .. }
        | O::ReturnCallIndirect { .. }
        | O::ReturnCallRef { .. }
        | O::AtomicFence
        | O::MemoryGrow { .. } => true,
        _ => matches!(access(op), Some(Ok(a)) if a.atomic),
    }
}

fn opens(op: &O<'_>) -> bool {
    matches!(
        op,
        O::Block { .. } | O::If { .. } | O::Loop { .. } | O::Try { .. } | O::TryTable { .. }
    )
}

/// Operand count of a scalar numeric instruction (one result), so an
/// address root below its operands survives it; `None` for anything else.
fn scalar_arity(op: &O<'_>) -> Option<usize> {
    let name = format!("{op:?}");
    let name = name.split([' ', '{', '(']).next().unwrap_or("");
    let tail = ["I32", "I64", "F32", "F64"]
        .iter()
        .find_map(|t| name.strip_prefix(t))?;
    const BINARY: &[&str] = &[
        "Add", "Sub", "Mul", "DivS", "DivU", "Div", "RemS", "RemU", "And", "Or", "Xor", "Shl",
        "ShrS", "ShrU", "Rotl", "Rotr", "Eq", "Ne", "LtS", "LtU", "GtS", "GtU", "LeS", "LeU",
        "GeS", "GeU", "Lt", "Gt", "Le", "Ge", "Min", "Max", "Copysign",
    ];
    const UNARY: &[&str] = &[
        "Eqz",
        "Clz",
        "Ctz",
        "Popcnt",
        "Abs",
        "Neg",
        "Sqrt",
        "Ceil",
        "Floor",
        "Trunc",
        "Nearest",
        "WrapI64",
        "ExtendI32S",
        "ExtendI32U",
        "Extend8S",
        "Extend16S",
        "Extend32S",
        "TruncF32S",
        "TruncF32U",
        "TruncF64S",
        "TruncF64U",
        "TruncSatF32S",
        "TruncSatF32U",
        "TruncSatF64S",
        "TruncSatF64U",
        "ConvertI32S",
        "ConvertI32U",
        "ConvertI64S",
        "ConvertI64U",
        "DemoteF64",
        "PromoteF32",
        "ReinterpretF32",
        "ReinterpretF64",
        "ReinterpretI32",
        "ReinterpretI64",
    ];
    if BINARY.contains(&tail) {
        Some(2)
    } else if UNARY.contains(&tail) {
        Some(1)
    } else {
        None
    }
}

/// The root of an address expression, tracked through local.get/tee and
/// i32.add/sub with constants or other values; anything else is unknown.
#[derive(Clone, Copy)]
enum Root {
    Local(u32),
    Const,
    Unknown,
}

pub(crate) fn plan(body: &FunctionBody<'_>) -> anyhow::Result<Plan> {
    // Loops containing a barrier at any depth.
    let mut blocked: BTreeSet<u32> = BTreeSet::new();
    {
        let mut open: Vec<Option<u32>> = Vec::new();
        let mut ordinal = 0u32;
        let mut ops = body.get_operators_reader()?;
        while !ops.eof() {
            let op = ops.read()?;
            if opens(&op) {
                open.push(matches!(op, O::Loop { .. }).then_some(ordinal));
                ordinal += 1;
            } else if matches!(op, O::End | O::Delegate { .. }) {
                open.pop();
            } else if barrier(&op) {
                blocked.extend(open.iter().flatten());
            }
        }
    }
    // Region heads, and each access site's key and weight.
    let mut heads = BTreeSet::new();
    let mut keys: Vec<Option<(i64, bool)>> = Vec::new();
    let mut weight: BTreeMap<(i64, bool), u64> = BTreeMap::new();
    {
        // Per open block: the region head it lies in, if any, and its loop depth.
        let mut open: Vec<(Option<u32>, u32)> = Vec::new();
        let mut ordinal = 0u32;
        let mut stack: Vec<Root> = Vec::new();
        let mut unknown = -1i64;
        let mut ops = body.get_operators_reader()?;
        while !ops.eof() {
            let op = ops.read()?;
            let (region, depth) = open.last().copied().unwrap_or((None, 0));
            if let Some(a) = access(&op) {
                let a = a?;
                let operands = a.values.len();
                let root = if stack.len() > operands {
                    stack[stack.len() - 1 - operands]
                } else {
                    Root::Unknown
                };
                stack.truncate(stack.len().saturating_sub(operands + 1));
                if a.result.is_some() {
                    stack.push(Root::Unknown);
                }
                if a.atomic {
                    continue;
                }
                let key = (region.is_some() && cacheable(&a)).then(|| {
                    let root = match root {
                        Root::Local(l) => i64::from(l),
                        _ => {
                            unknown -= 1;
                            unknown
                        }
                    };
                    (root, a.write)
                });
                if let Some(key) = key {
                    *weight.entry(key).or_default() += 8u64.saturating_pow(depth.min(6));
                }
                keys.push(key);
                continue;
            }
            match op {
                O::LocalGet { local_index } => stack.push(Root::Local(local_index)),
                O::LocalTee { local_index } => {
                    stack.pop();
                    stack.push(Root::Local(local_index));
                }
                O::LocalSet { .. } | O::Drop => {
                    stack.pop();
                }
                O::I32Const { .. } => stack.push(Root::Const),
                O::I64Const { .. }
                | O::F32Const { .. }
                | O::F64Const { .. }
                | O::GlobalGet { .. } => stack.push(Root::Unknown),
                O::Select | O::TypedSelect { .. } => {
                    stack.truncate(stack.len().saturating_sub(3));
                    stack.push(Root::Unknown);
                }
                O::I32Add | O::I32Sub => {
                    let b = stack.pop().unwrap_or(Root::Unknown);
                    let a = stack.pop().unwrap_or(Root::Unknown);
                    stack.push(match (a, b) {
                        (Root::Local(l), _) => Root::Local(l),
                        (_, Root::Local(l)) if matches!(op, O::I32Add) => Root::Local(l),
                        (Root::Const, Root::Const) => Root::Const,
                        _ => Root::Unknown,
                    });
                }
                _ if scalar_arity(&op).is_some() => {
                    let arity = scalar_arity(&op).unwrap_or(0);
                    stack.truncate(stack.len().saturating_sub(arity));
                    stack.push(Root::Unknown);
                }
                _ => {
                    // Anything else: forget the stack (sites then get their
                    // own slots), and follow block structure.
                    stack.clear();
                    if opens(&op) {
                        let entry = if let O::Loop { .. } = op {
                            let head = match region {
                                Some(head) => Some(head),
                                None if !blocked.contains(&ordinal) => {
                                    heads.insert(ordinal);
                                    Some(ordinal)
                                }
                                None => None,
                            };
                            (head, depth + 1)
                        } else {
                            (region, depth)
                        };
                        open.push(entry);
                        ordinal += 1;
                    } else if matches!(op, O::End | O::Delegate { .. }) {
                        open.pop();
                    }
                }
            }
        }
    }
    // The heaviest keys get slots (ties in key order, so output is stable).
    let mut ranked: Vec<_> = weight.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    ranked.truncate(SLOTS);
    let slot: BTreeMap<_, _> = ranked
        .iter()
        .enumerate()
        .map(|(i, (k, _))| (*k, i as u32))
        .collect();
    let sites = keys
        .into_iter()
        .map(|k| k.and_then(|k| slot.get(&k).copied()))
        .collect();
    // A region whose sites all lost the ranking needs no reset.
    let slots = slot.len() as u32;
    if slots == 0 {
        heads.clear();
    }
    Ok(Plan {
        slots,
        sites,
        heads,
    })
}
