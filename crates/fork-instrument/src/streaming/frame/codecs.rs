//! Interned helpers that save a frame's scalars; recipes retain no source
//! instructions. Generated code restores them.
//!
//! WHY groups: a call's arguments are on the operand stack all at once, and
//! baseline compilers make room in every engine frame of a function for the
//! most operands it ever has, also when it never saves a frame. See
//! docs/fork-instrumentation.md, "Engine stack depth".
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

/// A helper's most parameters: as many as engines pass in registers on arm64.
/// Of groups of 3, 4, 5, 7 and 12 scalars, 7 also made bash smallest.
const MAX_PARAMETERS: usize = 8;

/// The calls that save one activation's scalars. The groups come first,
/// because the last call may commit the frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSave {
    /// How many scalars, from the first, the last call saves with the header.
    pub with_header: usize,
    /// `(function ordinal, catch selector if any, scalars...)`.
    pub header: u32,
    pub groups: Vec<FrameGroup>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameGroup {
    /// Where in the payload the group starts.
    pub offset: u32,
    pub scalars: usize,
    /// `(offset, scalars...)`.
    pub function: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Recipe {
    Header(FrameCodecShape),
    Group(Vec<ValType>),
}
impl Recipe {
    fn parameters(&self) -> Vec<ValType> {
        let (selector, scalars) = match self {
            Self::Header(shape) => (shape.catch_selector, &shape.scalars),
            Self::Group(scalars) => (false, scalars),
        };
        let mut parameters = vec![ValType::I32; 1 + usize::from(selector)];
        parameters.extend_from_slice(scalars);
        parameters
    }
}

/// Split `shape` into helpers and find the function of each with `function`.
fn split(
    shape: &FrameCodecShape,
    mut function: impl FnMut(Recipe) -> Result<u32>,
) -> Result<FrameSave> {
    ensure!(
        shape
            .scalars
            .iter()
            .all(|ty| !matches!(ty, ValType::Ref(_))),
        "invalid scalar frame codec shape"
    );
    let size = |scalars: &[ValType]| scalars.iter().map(|&ty| scalar_size(ty)).sum::<u32>();
    let with_header =
        (MAX_PARAMETERS - 1 - usize::from(shape.catch_selector)).min(shape.scalars.len());
    let (first, rest) = shape.scalars.split_at(with_header);
    let mut offset = FRAME_HEADER_SIZE + size(first);
    let mut groups = Vec::new();
    for group in rest.chunks(MAX_PARAMETERS - 1) {
        groups.push(FrameGroup {
            offset,
            scalars: group.len(),
            function: function(Recipe::Group(group.to_vec()))?,
        });
        offset += size(group);
    }
    Ok(FrameSave {
        with_header,
        header: function(Recipe::Header(FrameCodecShape {
            scalars: first.to_vec(),
            ..shape.clone()
        }))?,
        groups,
    })
}

pub struct FrameCodecCatalog {
    environment: FrameEnvironment,
    runtime: NativeRuntimeIndices,
    first_type: u32,
    first_function: u32,
    types: Vec<FuncType>,
    functions: Vec<u32>,
    recipes: Vec<Recipe>,
    helpers: BTreeMap<Recipe, u32>,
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
    /// The helpers that save frames of `shape`, by final function index.
    pub fn request(&mut self, shape: &FrameCodecShape) -> Result<FrameSave> {
        split(shape, |recipe| self.intern(recipe))
    }
    fn intern(&mut self, recipe: Recipe) -> Result<u32> {
        if let Some(&index) = self.helpers.get(&recipe) {
            return Ok(index);
        }
        let parameters = recipe.parameters();
        let estimated = parameters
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
        let ty = if let Some(&index) = self.signatures.get(&parameters) {
            index
        } else {
            let index = next(self.first_type, self.types.len())?;
            self.types
                .push(FuncType::new(parameters.iter().copied(), []));
            self.signatures.insert(parameters, index);
            index
        };
        self.estimated = estimated;
        self.functions.push(ty);
        self.recipes.push(recipe.clone());
        self.helpers.insert(recipe, index);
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
    recipes: Vec<Recipe>,
    environment: FrameEnvironment,
    runtime: NativeRuntimeIndices,
    helpers: BTreeMap<Recipe, u32>,
}
impl FrozenFrameCodecs {
    /// Resolve a shape while rebuilding one activation during emission.
    /// This lookup cannot extend the frozen declaration catalog.
    pub fn lookup(&self, shape: &FrameCodecShape) -> Result<FrameSave> {
        split(shape, |recipe| {
            self.helpers
                .get(&recipe)
                .copied()
                .context("frame save shape was not frozen")
        })
    }
    pub fn declarations(&self) -> &FrozenDeclarations {
        &self.declarations
    }
    pub fn emit_helper(&self, ordinal: u32, limit: usize) -> Result<Function> {
        let recipe = self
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
        // The scalars go to `base`, from `offset` on.
        let base = recipe.parameters().len() as u32;
        f.instruction(&Instruction::GlobalGet(r.buf_global));
        f.instruction(&load(pointer, arg(pointer, 0)));
        let (scalars, mut offset, commits) = match recipe {
            Recipe::Group(scalars) => {
                f.instruction(&Instruction::LocalGet(0));
                if pointer == ValType::I64 {
                    f.instruction(&Instruction::I64ExtendI32U);
                    f.instruction(&Instruction::I64Add);
                } else {
                    f.instruction(&Instruction::I32Add);
                }
                f.instruction(&Instruction::LocalSet(base));
                (scalars, 0, false)
            }
            Recipe::Header(shape) => {
                f.instruction(&Instruction::LocalSet(base));
                let selector = if shape.catch_selector {
                    Instruction::LocalGet(1)
                } else {
                    Instruction::I32Const(0)
                };
                for (offset, value) in [
                    (FRAME_FUNCTION_OFFSET, Instruction::LocalGet(0)),
                    (FRAME_CATCH_OFFSET, selector),
                    (FRAME_REFERENCE_OFFSET, Instruction::I32Const(0)),
                ] {
                    f.instruction(&Instruction::LocalGet(base));
                    f.instruction(&value);
                    f.instruction(&store(ValType::I32, arg(ValType::I32, offset)));
                }
                (&shape.scalars, FRAME_HEADER_SIZE, shape.commits)
            }
        };
        let first_scalar = base - scalars.len() as u32;
        for (i, &ty) in scalars.iter().enumerate() {
            f.instruction(&Instruction::LocalGet(base));
            f.instruction(&Instruction::LocalGet(first_scalar + i as u32));
            f.instruction(&store(ty, arg(ty, u64::from(offset))));
            offset += scalar_size(ty);
        }
        if commits {
            f.instruction(&Instruction::LocalGet(base));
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
