//! The parts of an on-demand fork program the generator reads, indexed once
//! per program and reused for every resume.
use crate::map::{self, Activation};
use alloc::{collections::BTreeMap, vec::Vec};
use anyhow::{Context, Result, bail, ensure};
use wasm_posix_program_abi::abi;
use wasmparser::{
    CompositeInnerType, FuncToValidate, FuncType, FunctionBody, GlobalType, MemoryType, Parser,
    Payload, TableType, TypeRef, ValidPayload, Validator, ValidatorResources, WasmFeatures,
};

pub(crate) struct Body<'a> {
    pub body: FunctionBody<'a>,
    pub validator: FuncToValidate<ValidatorResources>,
}

/// A parsed on-demand program: its index spaces, function bodies and resume
/// map. Borrowing the bytes keeps parsing to one pass with no copies.
pub struct Program<'a> {
    pub(crate) bytes: &'a [u8],
    /// Function type of each type index; `None` for struct and array types.
    pub(crate) types: Vec<Option<FuncType>>,
    pub(crate) type_section: Option<core::ops::Range<usize>>,
    /// Type index of each function, imports included.
    pub(crate) functions: Vec<u32>,
    pub(crate) imported_functions: u32,
    pub(crate) bodies: Vec<Body<'a>>,
    pub(crate) globals: Vec<GlobalType>,
    pub(crate) tables: Vec<TableType>,
    pub(crate) memories: Vec<MemoryType>,
    /// Type index of each tag.
    pub(crate) tags: Vec<u32>,
    pub(crate) activations: BTreeMap<u32, Activation>,
}

impl<'a> Program<'a> {
    /// Parse and validate `bytes`, which must be an on-demand fork artifact.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let features = WasmFeatures::all();
        let mut validator = Validator::new_with_features(features);
        let mut program = Program {
            bytes,
            types: Vec::new(),
            type_section: None,
            functions: Vec::new(),
            imported_functions: 0,
            bodies: Vec::new(),
            globals: Vec::new(),
            tables: Vec::new(),
            memories: Vec::new(),
            tags: Vec::new(),
            activations: BTreeMap::new(),
        };
        let mut capabilities = None;
        let mut resume_map = None;
        for payload in Parser::new(0).parse_all(bytes) {
            let payload = payload?;
            if let ValidPayload::Func(validator, body) = validator.payload(&payload)? {
                program.bodies.push(Body { body, validator });
                continue;
            }
            match payload {
                Payload::TypeSection(reader) => {
                    program.type_section = Some(reader.range());
                    for group in reader {
                        for sub in group?.into_types() {
                            program.types.push(match sub.composite_type.inner {
                                CompositeInnerType::Func(func) => Some(func),
                                _ => None,
                            });
                        }
                    }
                }
                Payload::ImportSection(reader) => {
                    for import in reader.into_imports() {
                        match import?.ty {
                            TypeRef::Func(ty) | TypeRef::FuncExact(ty) => {
                                program.functions.push(ty);
                                program.imported_functions += 1;
                            }
                            TypeRef::Table(ty) => program.tables.push(ty),
                            TypeRef::Memory(ty) => program.memories.push(ty),
                            TypeRef::Global(ty) => program.globals.push(ty),
                            TypeRef::Tag(tag) => program.tags.push(tag.func_type_idx),
                        }
                    }
                }
                Payload::FunctionSection(reader) => {
                    for ty in reader {
                        program.functions.push(ty?);
                    }
                }
                Payload::TableSection(reader) => {
                    for table in reader {
                        program.tables.push(table?.ty);
                    }
                }
                Payload::MemorySection(reader) => {
                    for memory in reader {
                        program.memories.push(memory?);
                    }
                }
                Payload::GlobalSection(reader) => {
                    for global in reader {
                        program.globals.push(global?.ty);
                    }
                }
                Payload::TagSection(reader) => {
                    for tag in reader {
                        program.tags.push(tag?.func_type_idx);
                    }
                }
                Payload::CustomSection(section) => match section.name() {
                    abi::WPK_FORK_CAPABILITIES_SECTION => capabilities = Some(section.data()),
                    abi::WPK_FORK_RESUME_MAP_SECTION => {
                        ensure!(resume_map.is_none(), "duplicate resume map");
                        resume_map = Some(section.data());
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        match capabilities {
            Some([abi::WPK_FORK_CAPABILITIES_VERSION, flags])
                if flags & abi::WPK_FORK_CAP_ON_DEMAND_RESUME != 0 => {}
            Some(_) => bail!("program was not instrumented for on-demand resume"),
            None => bail!("program has no fork capabilities section"),
        }
        let map = resume_map.context("on-demand program has no resume map")?;
        for activation in map::decode(map)? {
            let index = activation
                .function
                .checked_sub(program.imported_functions)
                .context("resume map names an imported function")?;
            let body = program
                .bodies
                .get(index as usize)
                .context("resume map names a function without a body")?;
            let length = body.body.range().len();
            ensure!(
                activation
                    .calls
                    .iter()
                    .all(|call| call[2] as usize <= length)
                    && activation
                        .regions
                        .iter()
                        .all(|region| (region[1] as usize) < length),
                "resume map offsets lie outside their function body"
            );
            program.activations.insert(activation.ordinal, activation);
        }
        Ok(program)
    }

    /// The function type at `index`.
    pub(crate) fn func_type(&self, index: u32) -> Result<&FuncType> {
        self.types
            .get(index as usize)
            .and_then(Option::as_ref)
            .context("type index is not a function type")
    }

    /// The type of function `index`.
    pub(crate) fn function_type(&self, function: u32) -> Result<&FuncType> {
        let ty = *self
            .functions
            .get(function as usize)
            .context("function index out of range")?;
        self.func_type(ty)
    }

    pub(crate) fn activation(&self, ordinal: u32) -> Result<&Activation> {
        self.activations
            .get(&ordinal)
            .with_context(|| alloc::format!("no on-demand activation has ordinal {ordinal}"))
    }

    pub(crate) fn body(&self, function: u32) -> Result<&Body<'a>> {
        self.bodies
            .get(
                function
                    .checked_sub(self.imported_functions)
                    .context("imported function has no body")? as usize,
            )
            .context("function index out of range")
    }

    /// Every (activation, call) pair this program can save, in order.
    pub fn sites(&self) -> impl Iterator<Item = crate::Site> + '_ {
        self.activations.values().flat_map(|activation| {
            (0..activation.calls.len() as u32).map(move |call| crate::Site {
                ordinal: activation.ordinal,
                call,
            })
        })
    }

    /// Number of on-demand activations.
    pub fn activation_count(&self) -> usize {
        self.activations.len()
    }
}
