//! The codecs of a module that has places for Wasm GC objects.
//!
//! No object is ever in them when a fork saves them: a module that can fork
//! and can get one is refused (`crate::objects`). The SDK's runtime for fibers
//! has such places, and so may a program that loads libraries, which is
//! prepared even if it cannot fork. So these save and restore `null` alone.
use super::*;
use wasm_encoder::{BlockType, FuncType, Function, HeapType, Instruction, RefType, ValType};

pub(super) struct AbsentObjects {
    declarations: FrozenDeclarations,
}
impl AbsentObjects {
    pub fn helper_count(needed: bool) -> u32 {
        if needed { 2 } else { 0 }
    }
    /// The two helpers, from the ordinal `first`.
    pub fn codecs(first: u32) -> CodecPair {
        CodecPair { encode: first, decode: first + 1 }
    }
    pub fn plan(needed: bool, first_type: u32, budget: usize) -> Result<Self> {
        let (types, functions) = if needed {
            let object = ValType::Ref(RefType::ANYREF);
            let next = first_type.checked_add(1).context("object codec type overflow")?;
            (vec![FuncType::new([object], [ValType::I32]), FuncType::new([ValType::I32], [object])], vec![first_type, next])
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(Self { declarations: FrozenDeclarations::new(types, functions, budget)? })
    }
    pub fn declarations(&self) -> &FrozenDeclarations {
        &self.declarations
    }
    pub fn emit_helper(ordinal: u32) -> Function {
        let mut body = Function::new([]);
        if ordinal == 0 {
            body.instruction(&Instruction::LocalGet(0));
            body.instruction(&Instruction::RefIsNull);
        } else {
            body.instruction(&Instruction::LocalGet(0));
            body.instruction(&Instruction::I32Eqz);
        }
        body.instruction(&Instruction::If(BlockType::Empty));
        body.instruction(&Instruction::Else);
        body.instruction(&Instruction::Unreachable);
        body.instruction(&Instruction::End);
        body.instruction(&if ordinal == 0 {
            Instruction::I32Const(0)
        } else {
            Instruction::RefNull(HeapType::ANY)
        });
        body.instruction(&Instruction::End);
        body
    }
}
