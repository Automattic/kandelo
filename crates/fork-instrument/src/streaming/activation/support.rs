use crate::streaming::{FrameEnvironment, FrozenDeclarations, NativeRuntimeIndices};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, mem::size_of};
use wasm_encoder::{BlockType, FuncType, ValType};

mod emit;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActivationCallTarget {
    Direct(u32),
    Indirect {
        table: u32,
        signature: u32,
        table64: bool,
    },
    Reference {
        signature: u32,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Transport {
    target: ActivationCallTarget,
    params: Vec<ValType>,
    results: Vec<ValType>,
}
#[derive(Clone, Debug)]
enum Recipe {
    Select,
    /// The end of a frame's capture: resume in place, or unwind on.
    CaptureEnd {
        signature: u32,
    },
    Transport {
        operation: Transport,
    },
}

fn recipe_metadata_cost(values: usize) -> Result<usize> {
    // Large C++ tools have many small helpers. A fixed 2 KiB charge per helper
    // rejects their compact catalogs before they reach the metadata ceiling.
    // Count vector growth, map-node slack and up to two interned signatures
    // from the retained Rust records. Keep the conservative per-value charge
    // for their owned buffers; this changes no ceiling or generated Wasm.
    const RECORDS: usize = 2 * size_of::<Recipe>()
        + 2 * size_of::<u32>()
        + 3 * size_of::<(Transport, u32)>()
        + 6 * size_of::<(Vec<ValType>, Vec<ValType>, u32)>()
        + 4 * size_of::<FuncType>()
        + 32 * size_of::<usize>();
    values
        .checked_mul(256)
        .and_then(|bytes| bytes.checked_add(RECORDS))
        .context("activation recipe metadata overflow")
}

/// Frozen final indices are assigned before any function is emitted. The
/// module catalog owns signatures/recipes, never source bodies or local plans.
pub struct ActivationSupportCatalog {
    environment: FrameEnvironment,
    runtime: NativeRuntimeIndices,
    first_type: u32,
    first_function: u32,
    types: Vec<FuncType>,
    functions: Vec<u32>,
    recipes: Vec<Recipe>,
    signatures: BTreeMap<(Vec<ValType>, Vec<ValType>), u32>,
    transports: BTreeMap<Transport, u32>,
    capture_ends: BTreeMap<Vec<ValType>, u32>,
    table_guards: BTreeMap<u32, u32>,
    estimated: usize,
    budget: usize,
}
impl ActivationSupportCatalog {
    /// The continuations' suspend function, by final index.
    pub(super) fn suspend(&self) -> Option<u32> {
        self.runtime.combined.map(|combined| combined.suspend)
    }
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
            "activation support requires the primary linear memory"
        );
        let mut catalog = Self {
            environment,
            runtime,
            first_type,
            first_function,
            types: Vec::new(),
            functions: Vec::new(),
            recipes: Vec::new(),
            signatures: BTreeMap::new(),
            transports: BTreeMap::new(),
            capture_ends: BTreeMap::new(),
            table_guards: BTreeMap::new(),
            estimated: 0,
            budget,
        };
        catalog.charge(2048)?;
        let signature = catalog.intern_type(&[ValType::I32, environment.pointer], &[])?;
        catalog.functions.push(signature);
        catalog.recipes.push(Recipe::Select);
        first_function
            .checked_add(1)
            .context("activation support function index overflow")?;
        Ok(catalog)
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        let total = self
            .estimated
            .checked_add(bytes)
            .context("activation support metadata overflow")?;
        ensure!(
            total <= self.budget,
            "activation support exceeds metadata budget"
        );
        self.estimated = total;
        Ok(())
    }
    fn intern_type(&mut self, params: &[ValType], results: &[ValType]) -> Result<u32> {
        let key = (params.to_vec(), results.to_vec());
        if let Some(&index) = self.signatures.get(&key) {
            return Ok(index);
        }
        let index = self
            .first_type
            .checked_add(u32::try_from(self.types.len())?)
            .context("activation type index overflow")?;
        index
            .checked_add(1)
            .context("activation type index overflow")?;
        self.types.push(FuncType::new(
            params.iter().copied(),
            results.iter().copied(),
        ));
        self.signatures.insert(key, index);
        Ok(index)
    }
    pub fn frame_select(&self) -> u32 {
        self.first_function
    }
    /// Guard generated source-table transports at entry. The private in-place
    /// table remains outside this policy. Bind before freezing helpers.
    pub fn reconcile_table(&mut self, table: u32, guard: u32) -> Result<()> {
        if let Some(&previous) = self.table_guards.get(&table) {
            ensure!(previous == guard, "conflicting transport table guards");
        } else {
            self.charge(128)?;
            self.table_guards.insert(table, guard);
        }
        Ok(())
    }
    pub fn result_block(&mut self, results: &[ValType]) -> Result<BlockType> {
        self.block_type(&[], results)
    }
    /// `() -> results`, the type an activation calls its in-place resume entry
    /// through.
    pub fn nullary_type(&mut self, results: &[ValType]) -> Result<u32> {
        ensure!(
            results.len() <= self.budget / 128,
            "in-place resume type exceeds metadata budget"
        );
        if !self.signatures.contains_key(&(Vec::new(), results.to_vec())) {
            self.charge(
                results
                    .len()
                    .checked_mul(128)
                    .and_then(|bytes| bytes.checked_add(512))
                    .context("in-place resume type metadata overflow")?,
            )?;
        }
        self.intern_type(&[], results)
    }
    /// The `() -> results` helper an activation ends its capture
    /// with once its frame is saved, shared by every activation with those
    /// results. Without fork there is none: the activation only throws.
    pub fn capture_end(&mut self, results: &[ValType]) -> Result<Option<u32>> {
        if self.runtime.in_place.is_none() {
            return Ok(None);
        }
        if let Some(&function) = self.capture_ends.get(results) {
            return Ok(Some(function));
        }
        self.charge(recipe_metadata_cost(results.len())?)?;
        let signature = self.nullary_type(results)?;
        let index = self
            .first_function
            .checked_add(u32::try_from(self.recipes.len())?)
            .context("capture end function index overflow")?;
        index
            .checked_add(1)
            .context("capture end function index overflow")?;
        self.functions.push(signature);
        self.recipes.push(Recipe::CaptureEnd { signature });
        self.capture_ends.insert(results.to_vec(), index);
        Ok(Some(index))
    }
    /// Typed wrappers forward original block parameters without extra locals.
    pub fn block_type(&mut self, parameters: &[ValType], results: &[ValType]) -> Result<BlockType> {
        let values = parameters
            .len()
            .checked_add(results.len())
            .context("activation block signature overflow")?;
        ensure!(
            values <= self.budget / 128,
            "activation block type exceeds metadata budget"
        );
        match (parameters, results) {
            ([], []) => Ok(BlockType::Empty),
            ([], [ty]) => Ok(BlockType::Result(*ty)),
            _ => {
                if !self
                    .signatures
                    .contains_key(&(parameters.to_vec(), results.to_vec()))
                {
                    self.charge(
                        values
                            .checked_mul(128)
                            .and_then(|bytes| bytes.checked_add(512))
                            .context("activation block type metadata overflow")?,
                    )?;
                }
                Ok(BlockType::FunctionType(
                    self.intern_type(parameters, results)?,
                ))
            }
        }
    }
    /// params excludes an indirect selector/reference callee. The catalog adds
    /// that operand to the transport helper's signature, matching the source.
    pub fn transport(
        &mut self,
        target: ActivationCallTarget,
        params: &[ValType],
        results: &[ValType],
    ) -> Result<u32> {
        let values = params
            .len()
            .checked_add(results.len())
            .and_then(|n| n.checked_add(1))
            .context("transport signature overflow")?;
        ensure!(
            values <= self.budget / 256,
            "transport signature exceeds metadata budget"
        );
        let key = Transport {
            target,
            params: params.to_vec(),
            results: results.to_vec(),
        };
        if let Some(&function) = self.transports.get(&key) {
            return Ok(function);
        }
        // Preflight every index/budget before interning either signature.
        let charge = recipe_metadata_cost(values)?;
        let index = self
            .first_function
            .checked_add(u32::try_from(self.recipes.len())?)
            .context("transport function index overflow")?;
        index
            .checked_add(1)
            .context("transport function index overflow")?;
        self.first_type
            .checked_add(u32::try_from(
                self.types
                    .len()
                    .checked_add(1)
                    .context("transport type count overflow")?,
            )?)
            .context("transport type index overflow")?;
        self.charge(charge)?;
        let mut arguments = params.to_vec();
        match target {
            ActivationCallTarget::Direct(_) => {}
            ActivationCallTarget::Indirect { table64, .. } => {
                arguments.push(if table64 { ValType::I64 } else { ValType::I32 })
            }
            ActivationCallTarget::Reference { .. } => arguments.push(ValType::FUNCREF),
        }
        let helper_signature = self.intern_type(&arguments, results)?;
        self.functions.push(helper_signature);
        self.recipes.push(Recipe::Transport {
            operation: key.clone(),
        });
        self.transports.insert(key, index);
        Ok(index)
    }
    pub fn freeze(self) -> Result<FrozenActivationSupport> {
        Ok(FrozenActivationSupport {
            declarations: FrozenDeclarations::new(self.types, self.functions, self.budget)?,
            select_function: self.first_function,
            environment: self.environment,
            runtime: self.runtime,
            recipes: self.recipes,
            transports: self.transports,
            capture_ends: self.capture_ends,
            signatures: self.signatures,
            table_guards: self.table_guards,
            metadata_budget: self.budget,
        })
    }
}

pub struct FrozenActivationSupport {
    select_function: u32,
    declarations: FrozenDeclarations,
    environment: FrameEnvironment,
    runtime: NativeRuntimeIndices,
    recipes: Vec<Recipe>,
    transports: BTreeMap<Transport, u32>,
    capture_ends: BTreeMap<Vec<ValType>, u32>,
    signatures: BTreeMap<(Vec<ValType>, Vec<ValType>), u32>,
    metadata_budget: usize,
    table_guards: BTreeMap<u32, u32>,
}

impl FrozenActivationSupport {
    /// The continuations' suspend function, by final index.
    pub(super) fn suspend(&self) -> Option<u32> {
        self.runtime.combined.map(|combined| combined.suspend)
    }
    pub fn frame_select(&self) -> u32 {
        self.select_function
    }

    pub fn lookup_block_type(
        &self,
        parameters: &[ValType],
        results: &[ValType],
    ) -> Result<BlockType> {
        let values = parameters
            .len()
            .checked_add(results.len())
            .context("activation block signature overflow")?;
        ensure!(
            values <= self.metadata_budget / 128,
            "block lookup exceeds metadata budget"
        );
        Ok(match (parameters, results) {
            ([], []) => BlockType::Empty,
            ([], [ty]) => BlockType::Result(*ty),
            _ => BlockType::FunctionType(
                *self
                    .signatures
                    .get(&(parameters.to_vec(), results.to_vec()))
                    .context("block type was not declared before freezing")?,
            ),
        })
    }
    pub fn lookup_nullary_type(&self, results: &[ValType]) -> Result<u32> {
        ensure!(
            results.len() <= self.metadata_budget / 128,
            "in-place resume type lookup exceeds metadata budget"
        );
        self.signatures
            .get(&(Vec::new(), results.to_vec()))
            .copied()
            .context("in-place resume type was not declared before freezing")
    }
    /// The helper [`ActivationSupportCatalog::capture_end`] declared, if the
    /// program can fork.
    pub fn lookup_capture_end(&self, results: &[ValType]) -> Result<Option<u32>> {
        if self.runtime.in_place.is_none() {
            return Ok(None);
        }
        ensure!(
            results.len() <= self.metadata_budget / 128,
            "capture end lookup exceeds metadata budget"
        );
        self.capture_ends
            .get(results)
            .copied()
            .map(Some)
            .context("capture end was not declared before freezing")
    }
    /// Resolve a previously declared transport while rebuilding one local
    /// emission plan. Unknown shapes fail; emission cannot add declarations.
    pub fn lookup_transport(
        &self,
        target: ActivationCallTarget,
        parameters: &[ValType],
        results: &[ValType],
    ) -> Result<u32> {
        let values = parameters
            .len()
            .checked_add(results.len())
            .and_then(|count| count.checked_add(1))
            .context("transport signature overflow")?;
        ensure!(
            values <= self.metadata_budget / 256,
            "transport lookup exceeds metadata budget"
        );
        self.transports
            .get(&Transport {
                target,
                params: parameters.to_vec(),
                results: results.to_vec(),
            })
            .copied()
            .context("transport was not declared before freezing")
    }
}
