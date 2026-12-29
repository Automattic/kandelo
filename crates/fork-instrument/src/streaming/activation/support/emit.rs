//! Generate one frozen activation helper at a time. The catalog holds only
//! compact recipes, so emitting helpers never retains source function bodies.
use super::{ActivationCallTarget, FrozenActivationSupport, Recipe, Transport};
use crate::streaming::FrozenDeclarations;
use crate::streaming::frame::FRAME_CALL_OFFSET;
use crate::streaming::runtime::{load, ptr_const, store};
use anyhow::{Context, Result, ensure};
use wasm_encoder::{BlockType, Function, HeapType, Instruction, MemArg, ValType};

impl FrozenActivationSupport {
    pub fn declarations(&self) -> &FrozenDeclarations {
        &self.declarations
    }
    pub fn emit_helper(&self, ordinal: u32, limit: usize) -> Result<Function> {
        let recipe = self
            .recipes
            .get(ordinal as usize)
            .context("unknown activation support helper")?;
        let output = match recipe {
            Recipe::Select => self.emit_frame_select(limit)?,
            Recipe::CaptureEnd { signature } => self.capture_end(*signature)?,
            Recipe::Transport { operation } => self.transport(operation, limit)?,
        };
        ensure!(
            output.byte_len() <= limit,
            "activation helper exceeds output budget"
        );
        Ok(output)
    }
    fn emit_frame_address(&self, output: &mut Function) {
        output.instruction(&Instruction::GlobalGet(self.runtime.buf_global));
        output.instruction(&load(
            self.environment.pointer,
            MemArg {
                offset: 0,
                align: if self.environment.pointer == ValType::I64 {
                    3
                } else {
                    2
                },
                memory_index: self.environment.memory.unwrap(),
            },
        ));
    }
    fn emit_call_selector_store(&self, output: &mut Function) {
        self.emit_frame_address(output);
        output.instruction(&Instruction::LocalGet(0));
        output.instruction(&store(
            ValType::I32,
            MemArg {
                offset: FRAME_CALL_OFFSET,
                align: 2,
                memory_index: self.environment.memory.unwrap(),
            },
        ));
    }
    fn emit_frame_select(&self, limit: usize) -> Result<Function> {
        let pointer_type = self.environment.pointer;
        let memory = self.environment.memory.unwrap();
        let runtime = self.runtime;
        let pointer_field = MemArg {
            offset: 0,
            align: if pointer_type == ValType::I64 { 3 } else { 2 },
            memory_index: memory,
        };
        let mut output = Function::new(if runtime.in_place.is_some() {
            vec![(1, pointer_type)]
        } else {
            vec![]
        });
        output.instruction(&Instruction::LocalGet(0));
        output.instruction(&Instruction::GlobalSet(runtime.call_index_global));
        if let Some(library) = runtime.library {
            // A continuation's capture starts in the program, which has no
            // way to tell this module where the frame's address goes.
            output.instruction(&Instruction::GlobalGet(library.kind_global));
            output.instruction(&Instruction::If(BlockType::Empty));
            output.instruction(&Instruction::GlobalGet(library.record_global));
            output.instruction(&Instruction::GlobalSet(runtime.buf_global));
            output.instruction(&Instruction::End);
        }
        output.instruction(&Instruction::GlobalGet(runtime.buf_global));
        output.instruction(&Instruction::LocalGet(1));
        output.instruction(&Instruction::Call(runtime.frame_reserve));
        if let Some(in_place) = runtime.in_place {
            // Bit 0 of the payload says storage has run out and this frame is
            // the capture's last: it resumes in place after saving
            // (`fork_resume_v1::FRAME_RESERVE`).
            let wide = pointer_type == ValType::I64;
            output.instruction(&Instruction::LocalTee(2));
            output.instruction(&ptr_const(pointer_type, -2));
            output.instruction(&if wide { Instruction::I64And } else { Instruction::I32And });
            output.instruction(&store(pointer_type, pointer_field));
            output.instruction(&Instruction::LocalGet(2));
            if wide {
                output.instruction(&Instruction::I32WrapI64);
            }
            output.instruction(&Instruction::I32Const(1));
            output.instruction(&Instruction::I32And);
            output.instruction(&Instruction::GlobalSet(in_place.signal));
        } else {
            output.instruction(&store(pointer_type, pointer_field));
        }
        self.emit_frame_address(&mut output);
        output.instruction(&if pointer_type == ValType::I64 {
            Instruction::I64Eqz
        } else {
            Instruction::I32Eqz
        });
        // Frame storage keeps room for one more frame of any size and never
        // refuses one; running out is signalled above.
        output.instruction(&Instruction::If(BlockType::Empty));
        output.instruction(&Instruction::Unreachable);
        output.instruction(&Instruction::End);
        self.emit_call_selector_store(&mut output);
        output.instruction(&Instruction::End);
        ensure!(
            output.byte_len() <= limit,
            "activation helper exceeds output budget"
        );
        Ok(output)
    }
    /// How a saved activation leaves. The capture ends at the frame
    /// at which storage ran out: resume that frame and those below it in
    /// place, where the fork returns its result (the child's pid, or -ENOMEM),
    /// and return what the activation returns. Otherwise unwind to the caller.
    fn capture_end(&self, signature: u32) -> Result<Function> {
        let runtime = self.runtime;
        let in_place = runtime
            .in_place
            .context("a capture end needs the in-place resume entities")?;
        let mut output = Function::new([]);
        output.instruction(&Instruction::GlobalGet(in_place.signal));
        output.instruction(&Instruction::If(BlockType::Empty));
        in_place.emit(signature, &mut output);
        output.instruction(&Instruction::Return);
        output.instruction(&Instruction::End);
        output.instruction(&Instruction::Throw(runtime.unwind_tag));
        output.instruction(&Instruction::End);
        Ok(output)
    }
    fn transport(
        &self,
        operation: &Transport,
        limit: usize,
    ) -> Result<Function> {
        let extra = usize::from(!matches!(operation.target, ActivationCallTarget::Direct(_)));
        let count = operation.params.len() + extra;
        let runtime = self.runtime;
        if let (Some(combined), ActivationCallTarget::Direct(function)) =
            (runtime.combined, operation.target)
            && combined.forks
            && function == combined.enter
        {
            ensure!(
                count == 4,
                "combined enter transport has an unexpected signature"
            );
            let mut output = Function::new_with_locals_types([ValType::I32, ValType::EXNREF]);
            crate::streaming::combined::emit_enter_transport(&runtime, &mut output);
            return Ok(output);
        }
        let mut output = Function::new([]);
        if let ActivationCallTarget::Indirect { table, .. } = operation.target {
            if let Some(&guard) = self.table_guards.get(&table) {
                output.instruction(&Instruction::Call(guard));
            }
        }
        for argument in 0..u32::try_from(count)? {
            output.instruction(&Instruction::LocalGet(argument));
            ensure!(
                output.byte_len() <= limit,
                "activation helper exceeds output budget"
            );
        }
        match operation.target {
            ActivationCallTarget::Direct(function) => {
                output.instruction(&Instruction::Call(function));
            }
            ActivationCallTarget::Indirect {
                table, signature, ..
            } => {
                output.instruction(&Instruction::CallIndirect {
                    type_index: signature,
                    table_index: table,
                });
            }
            ActivationCallTarget::Reference { signature } => {
                output.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(signature)));
                output.instruction(&Instruction::CallRef(signature));
            }
        }
        output.instruction(&Instruction::GlobalGet(runtime.state_global));
        output.instruction(&Instruction::I32Const(crate::runtime::STATE_UNWINDING));
        output.instruction(&Instruction::I32Eq);
        if let Some(library) = runtime.library {
            // The program's suspend function returns to start an unwind, which
            // sets the program's state and not this module's.
            output.instruction(&Instruction::GlobalGet(library.kind_global));
            output.instruction(&Instruction::I32Or);
        }
        output.instruction(&Instruction::If(BlockType::Empty));
        output.instruction(&Instruction::Throw(runtime.unwind_tag));
        output.instruction(&Instruction::End);
        output.instruction(&Instruction::End);
        ensure!(
            output.byte_len() <= limit,
            "activation helper exceeds output budget"
        );
        Ok(output)
    }
}
