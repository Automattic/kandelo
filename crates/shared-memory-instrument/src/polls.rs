use crate::Shape;
use std::collections::BTreeMap;
use wasmparser::{FunctionBody, Operator as O, Parser, Payload, ValType};

// Bound the combined scalar work before the call and inside the leaf. Count
// the call, parameters, results, and local initialization against the budget.
const BUDGET: u32 = 16;

pub(crate) struct Leaf<'a> {
    pub(crate) body: FunctionBody<'a>,
    pub(crate) cost: u32,
}

pub(crate) fn find_leaves<'a>(
    source: &'a [u8],
    shape: &Shape,
) -> anyhow::Result<BTreeMap<u32, Leaf<'a>>> {
    let mut index = shape.imported_functions;
    let mut leaves = BTreeMap::new();
    for payload in Parser::new(0).parse_all(source) {
        if let Payload::CodeSectionEntry(body) = payload? {
            if let Some(cost) = leaf_cost(
                &body,
                &shape.types[shape.functions[index as usize] as usize],
            )? {
                leaves.insert(index, Leaf { body, cost });
            }
            index += 1;
        }
    }
    Ok(leaves)
}

fn leaf_cost(body: &FunctionBody<'_>, ty: &wasmparser::FuncType) -> anyhow::Result<Option<u32>> {
    if !ty.params().iter().chain(ty.results()).copied().all(integer) {
        return Ok(None);
    }
    let mut cost = 1 + ty.params().len() as u32 + ty.results().len() as u32;
    for local in body.get_locals_reader()? {
        let (count, ty) = local?;
        cost = cost.saturating_add(count);
        if !integer(ty) || cost > BUDGET {
            return Ok(None);
        }
    }
    let mut ops = body.get_operators_reader()?;
    while cost <= BUDGET {
        let op = ops.read()?;
        if matches!(op, O::End) && ops.eof() {
            return Ok(Some(cost));
        }
        if !scalar(&op) {
            break;
        }
        cost += 1;
    }
    Ok(None)
}

fn integer(ty: ValType) -> bool {
    matches!(ty, ValType::I32 | ValType::I64)
}

// No branches, traps, calls, memory, references, or module indices. The same
// allowlist bounds the caller gap and permits copying a leaf body as-is.
fn scalar(op: &O<'_>) -> bool {
    matches!(
        op,
        O::Nop
            | O::Drop
            | O::LocalGet { .. }
            | O::LocalSet { .. }
            | O::LocalTee { .. }
            | O::I32Const { .. }
            | O::I64Const { .. }
            | O::I32Add
            | O::I32Sub
            | O::I32Mul
            | O::I32And
            | O::I32Or
            | O::I32Xor
            | O::I32Shl
            | O::I32ShrS
            | O::I32ShrU
            | O::I32Rotl
            | O::I32Rotr
            | O::I32Eq
            | O::I32Eqz
            | O::I64Add
            | O::I64Sub
            | O::I64Mul
            | O::I64And
            | O::I64Or
            | O::I64Xor
            | O::I64Shl
            | O::I64ShrS
            | O::I64ShrU
            | O::I64Rotl
            | O::I64Rotr
            | O::I64Eq
            | O::I64Eqz
    )
}

pub(crate) struct FromCheckpoint(Option<u32>);

impl FromCheckpoint {
    pub(crate) fn at_entry() -> Self {
        Self(Some(0))
    }

    pub(crate) fn covers(&self, cost: u32) -> bool {
        self.0.is_some_and(|gap| gap + cost <= BUDGET)
    }

    pub(crate) fn advance(&mut self, op: &O<'_>) {
        self.0 = if matches!(op, O::Loop { .. }) {
            // Every path into a loop header executes its retained poll.
            Some(0)
        } else if scalar(op) {
            self.0.filter(|gap| *gap < BUDGET).map(|gap| gap + 1)
        } else {
            // This includes all calls, even those using a poll-free leaf.
            None
        };
    }
}
