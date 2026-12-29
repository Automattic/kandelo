//! Parent, pthread and fork restore have distinct initialization ownership.
use super::*;
use wasm_encoder::{BlockType, Instruction};

struct Body {
    function: Function,
    limit: usize,
    work: crate::limits::Work,
}
impl Body {
    fn emit<'a>(&mut self, instructions: impl IntoIterator<Item = Instruction<'a>>) -> Result<()> {
        for instruction in instructions {
            step(&mut self.work)?;
            self.function.instruction(&instruction);
            ensure!(
                self.function.byte_len() <= self.limit,
                "bootstrap exceeds output budget"
            );
        }
        Ok(())
    }
}
pub(super) fn helper(plan: &FrozenModuleBootstrap, ordinal: u32, limit: usize) -> Result<Function> {
    ensure!(ordinal < 3, "unknown bootstrap helper");
    let mut body = Body {
        function: Function::new([]),
        limit,
        work: plan.limits.work,
    };
    body.emit([
        Instruction::GlobalGet(plan.done_global),
        Instruction::I32Eqz,
        Instruction::If(BlockType::Empty),
    ])?;
    // Elements precede data, which precedes the source's own functions, as in
    // an instantiation with a start section. Fork restore repeats only the local table baseline.
    for active in &plan.elements {
        body.emit([
            Instruction::GlobalGet(active.offset_global),
            Instruction::I32Const(0),
            Instruction::I32Const(active.len as i32),
            Instruction::TableInit {
                table: active.destination,
                elem_index: active.segment,
            },
        ])?;
        if ordinal != 2 {
            body.emit([Instruction::ElemDrop(active.segment)])?;
        }
    }
    if ordinal != 2 {
        for active in &plan.data {
            if ordinal == 0 {
                body.emit([
                    Instruction::GlobalGet(active.offset_global),
                    Instruction::I32Const(0),
                    Instruction::I32Const(active.len as i32),
                    Instruction::MemoryInit {
                        mem: active.destination,
                        data_index: active.segment,
                    },
                ])?;
            }
            body.emit([Instruction::DataDrop(active.segment)])?;
        }
    }
    body.emit([
        Instruction::I32Const(1),
        Instruction::GlobalSet(plan.done_global),
    ])?;
    // The addresses of a library are in globals, which each instance has for
    // itself. Fork restore writes them with the other globals.
    let addresses = plan.init_addresses.filter(|_| ordinal != 2);
    let memory = plan.init_memory.filter(|_| ordinal == 0);
    for function in [addresses, memory].into_iter().flatten() {
        body.emit([Instruction::Call(function)])?;
    }
    body.emit([Instruction::End, Instruction::End])?;
    Ok(body.function)
}
