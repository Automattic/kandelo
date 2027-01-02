//! Interned helpers that save a frame's scalars; recipes retain no source
//! instructions. Generated code restores them.
use super::{
    FRAME_CATCH_OFFSET, FRAME_FUNCTION_OFFSET, FRAME_HEADER_SIZE, FRAME_REFERENCE_OFFSET,
    FrameCodecShape, FrameEnvironment, scalar_size,
};
use crate::streaming::{
    FrozenDeclarations, NativeRuntimeIndices,
    runtime::{load, store},
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use wasm_encoder::{FuncType, Function, Instruction, MemArg, ValType};


pub struct FrameCodecCatalog {
    environment: FrameEnvironment,
    runtime: NativeRuntimeIndices,
    first_type: u32,
    first_function: u32,
    types: Vec<FuncType>,
    functions: Vec<u32>,
    recipes: Vec<FrameCodecShape>,
    helpers: BTreeMap<FrameCodecShape, u32>,
    signatures: BTreeMap<Vec<ValType>, u32>,
    estimated: usize,
    budget: usize,
}

impl FrameCodecCatalog {
    pub fn new(
        environment: FrameEnvironment,
        runtime: NativeRuntimeIndices,
        first_type: u32,
        first_function: u32,
        budget: usize,
    ) -> Result<Self> {
        ensure!(
            environment.memory.is_some()
                && matches!(environment.pointer, ValType::I32 | ValType::I64),
            "frame codecs require the primary linear memory"
        );
        Ok(Self {
            environment,
            runtime,
            first_type,
            first_function,
            types: Vec::new(),
            functions: Vec::new(),
            recipes: Vec::new(),
            helpers: BTreeMap::new(),
            signatures: BTreeMap::new(),
            estimated: 0,
            budget,
        })
    }
    /// The helper that saves frames of `shape`, by final function index.
    pub fn request(&mut self, shape: &FrameCodecShape) -> Result<u32> {
        if let Some(&index) = self.helpers.get(shape) {
            return Ok(index);
        }
        ensure!(
            shape.scalars.len() <= 900
                && shape
                    .scalars
                    .iter()
                    .all(|ty| !matches!(ty, ValType::Ref(_))),
            "invalid scalar frame codec shape"
        );
        let estimated = shape
            .scalars
            .len()
            .checked_mul(std::mem::size_of::<ValType>().saturating_mul(16).max(128))
            .and_then(|n| n.checked_add(512))
            .and_then(|n| n.checked_add(self.estimated))
            .context("frame codec metadata overflow")?;
        ensure!(
            estimated <= self.budget,
            "frame codecs exceed metadata budget"
        );
        let next = |first: u32, count: usize| {
            u32::try_from(count)
                .ok()
                .and_then(|count| first.checked_add(count))
                .filter(|&index| index != u32::MAX)
                .context("frame codec index overflow")
        };
        let index = next(self.first_function, self.recipes.len())?;
        let mut params = vec![ValType::I32];
        if shape.catch_selector {
            params.push(ValType::I32);
        }
        params.extend_from_slice(&shape.scalars);
        let ty = if let Some(&index) = self.signatures.get(&params) {
            index
        } else {
            let index = next(self.first_type, self.types.len())?;
            self.types.push(FuncType::new(params.iter().copied(), []));
            self.signatures.insert(params, index);
            index
        };
        self.estimated = estimated;
        self.functions.push(ty);
        self.recipes.push(shape.clone());
        self.helpers.insert(shape.clone(), index);
        Ok(index)
    }
    pub fn freeze(self) -> Result<FrozenFrameCodecs> {
        Ok(FrozenFrameCodecs {
            declarations: FrozenDeclarations::new(self.types, self.functions, self.budget)?,
            recipes: self.recipes,
            environment: self.environment,
            runtime: self.runtime,
            helpers: self.helpers,
        })
    }
}

pub struct FrozenFrameCodecs {
    declarations: FrozenDeclarations,
    recipes: Vec<FrameCodecShape>,
    environment: FrameEnvironment,
    runtime: NativeRuntimeIndices,
    helpers: BTreeMap<FrameCodecShape, u32>,
}
impl FrozenFrameCodecs {
    /// Resolve a shape while rebuilding one activation during emission.
    /// This lookup cannot extend the frozen declaration catalog.
    pub fn lookup(&self, shape: &FrameCodecShape) -> Result<u32> {
        self.helpers
            .get(shape)
            .copied()
            .context("frame save shape was not frozen")
    }
    pub fn declarations(&self) -> &FrozenDeclarations {
        &self.declarations
    }
    pub fn emit_helper(&self, ordinal: u32, limit: usize) -> Result<Function> {
        let FrameCodecShape {
            scalars,
            catch_selector: selector,
            commits,
        } = self
            .recipes
            .get(ordinal as usize)
            .context("unknown scalar frame codec helper")?;
        let memory = self.environment.memory.unwrap();
        let pointer = self.environment.pointer;
        let r = self.runtime;
        let arg = |ty, offset| MemArg {
            offset,
            align: scalar_size(ty).trailing_zeros(),
            memory_index: memory,
        };
        let mut f = Function::new([(1, pointer)]);
        let first_scalar = if *selector { 2 } else { 1 };
        let frame = first_scalar + scalars.len() as u32;
        f.instruction(&Instruction::GlobalGet(r.buf_global));
        f.instruction(&load(pointer, arg(pointer, 0)));
        f.instruction(&Instruction::LocalSet(frame));
        f.instruction(&Instruction::LocalGet(frame));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&store(
            ValType::I32,
            arg(ValType::I32, FRAME_FUNCTION_OFFSET),
        ));
        f.instruction(&Instruction::LocalGet(frame));
        f.instruction(&if *selector {
            Instruction::LocalGet(1)
        } else {
            Instruction::I32Const(0)
        });
        f.instruction(&store(ValType::I32, arg(ValType::I32, FRAME_CATCH_OFFSET)));
        f.instruction(&Instruction::LocalGet(frame));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&store(
            ValType::I32,
            arg(ValType::I32, FRAME_REFERENCE_OFFSET),
        ));
        let mut offset = FRAME_HEADER_SIZE;
        for (i, &ty) in scalars.iter().enumerate() {
            f.instruction(&Instruction::LocalGet(frame));
            f.instruction(&Instruction::LocalGet(first_scalar + i as u32));
            f.instruction(&store(ty, arg(ty, u64::from(offset))));
            offset += scalar_size(ty);
            ensure!(
                f.byte_len() <= limit,
                "scalar frame codec exceeds output budget"
            );
        }
        if *commits {
            f.instruction(&Instruction::LocalGet(frame));
            f.instruction(&Instruction::Call(r.frame_commit));
        }
        f.instruction(&Instruction::End);
        ensure!(
            f.byte_len() <= limit,
            "scalar frame codec exceeds output budget"
        );
        Ok(f)
    }
}
