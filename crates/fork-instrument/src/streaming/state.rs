//! Function-local port of the oracle's table barriers and segment-drop
//! tracking. Catalog ownership, snapshots and bootstrap planning remain a
//! separate module-wide pass; this module consumes their frozen hook indices.

use super::{FrozenDeclarations, FunctionIr, Scan, SourceInstruction, SourceTypes};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use wasm_encoder::{FuncType, Function, Instruction, reencode::Reencode};
use wasmparser::{Operator, Parser, Payload, ValType};

mod guards;
use guards::GuardAction;
pub use guards::GuardPlan;

#[derive(Clone, Copy, Debug)]
pub struct TableMarkers {
    /// `(first: i64, count: i64) -> ()`, after a successful mutation.
    pub mark: u32,
    /// `(old_size_or_failure: i64, delta: i64) -> ()`.
    pub grow: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct DropBit {
    pub global: u32,
    pub mask: u32,
}

/// The table barrier emitted in place before reads of a synchronized table:
/// `call_indirect`, `return_call_indirect`, `table.get` and `table.size`.
/// Functions never resumed mid-body skip it where `guards.rs` proves an
/// earlier guard already covers the index. Each pthread Worker owns a separate copy of the table, so
/// the reader first compares the process-wide table generation with the last
/// generation this Worker applied:
///
/// ```wat
/// global.get $generation_addr   ;; immutable import, pointer-width address
/// i32.wrap_i64                  ;; wasm32 only
/// i64.load                      ;; plain load, offset 0
/// global.get $last_generation
/// i64.ne
/// if
///   call $reconcile             ;; host import; returns the applied generation
///   global.set $last_generation
/// end
/// ```
///
/// WHY inline: the common case is one load, one compare and one untaken
/// branch. The earlier helper call cost a full call per indirect call.
///
/// WHY a plain load: a thread can only hold a table index for an entry that
/// another thread published after the same synchronization that made the
/// publication's generation store visible (the loader's lock, or the guest's
/// own lock or atomic that hands the pointer over). The Wasm memory model
/// gives a plain load after that synchronization the published value. A
/// stale value can only be observed for an index this thread could not yet
/// have obtained without a data race.
///
/// WHY small indices: every byte of this sequence repeats at every guarded
/// site, and indices are LEB128-encoded, so an index below 128 takes one
/// byte and anything larger takes two or more. The reconcile call is a direct
/// call of the host import, not of a local helper: imports occupy the lowest
/// function indices (source imports, then the instrumenter's appended
/// imports), while local helpers follow every source function and usually
/// need three bytes. The generation address is likewise an appended global
/// import and `$last_generation` a module global, both normally below 128.
/// With all indices below 128 the sequence is 16 bytes on wasm32 and 15 on
/// wasm64. See `docs/fork-instrumentation.md`.
#[derive(Clone, Copy, Debug)]
pub struct InlineTableGuard {
    /// Immutable i64 global import holding the generation word's address.
    pub generation_address: u32,
    /// Process memory that holds the generation word.
    pub memory: u32,
    /// Whether the process memory uses 32-bit addresses.
    pub wasm32: bool,
    /// Instance-local copy of the last applied generation.
    pub last_generation: u32,
    /// Host import `() -> i64` that applies the latest table publication.
    pub reconcile: u32,
}

impl InlineTableGuard {
    pub fn emit(&self, output: &mut Function) {
        output.instruction(&Instruction::GlobalGet(self.generation_address));
        if self.wasm32 {
            output.instruction(&Instruction::I32WrapI64);
        }
        output
            .instruction(&Instruction::I64Load(wasm_encoder::MemArg {
                offset: 0,
                align: 3,
                memory_index: self.memory,
            }))
            .instruction(&Instruction::GlobalGet(self.last_generation))
            .instruction(&Instruction::I64Ne)
            .instruction(&Instruction::If(wasm_encoder::BlockType::Empty))
            .instruction(&Instruction::Call(self.reconcile))
            .instruction(&Instruction::GlobalSet(self.last_generation))
            .instruction(&Instruction::End);
    }
}

/// Hook indices are already final output indices. Original table/segment keys
/// remain in the source index spaces, independent of the output remapping.
#[derive(Clone, Debug)]
pub struct StateHooks {
    pub mutation_begin: u32,
    pub guard: InlineTableGuard,
    pub tables: BTreeMap<u32, TableMarkers>,
    /// Tables no peer shares: changing one only records its dirty pages.
    pub private: BTreeSet<u32>,
    pub data: BTreeMap<u32, DropBit>,
    pub elements: BTreeMap<u32, DropBit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Set(u32),
    Fill(u32),
    Copy { src: u32, dst: u32 },
    Init { table: u32, elem: u32 },
    Grow(u32),
    Get(u32),
    Size(u32),
    Indirect { table: u32, ty: u32 },
    TailIndirect { table: u32, ty: u32 },
}

impl Key {
    fn from_op(
        op: &Operator<'_>,
        synchronized: &BTreeSet<u32>,
        resume_table: Option<u32>,
    ) -> Option<Self> {
        Some(match *op {
            Operator::TableSet { table } => Self::Set(table),
            Operator::TableFill { table } => Self::Fill(table),
            Operator::TableCopy {
                src_table,
                dst_table,
            } => Self::Copy {
                src: src_table,
                dst: dst_table,
            },
            Operator::TableInit { table, elem_index } => Self::Init {
                table,
                elem: elem_index,
            },
            Operator::TableGrow { table } => Self::Grow(table),
            Operator::TableGet { table }
                if synchronized.contains(&table) && Some(table) != resume_table =>
            {
                Self::Get(table)
            }
            Operator::TableSize { table }
                if synchronized.contains(&table) && Some(table) != resume_table =>
            {
                Self::Size(table)
            }
            Operator::CallIndirect {
                type_index,
                table_index,
            } if synchronized.contains(&table_index) && Some(table_index) != resume_table => {
                Self::Indirect {
                    table: table_index,
                    ty: type_index,
                }
            }
            Operator::ReturnCallIndirect {
                type_index,
                table_index,
            } if synchronized.contains(&table_index) && Some(table_index) != resume_table => {
                Self::TailIndirect {
                    table: table_index,
                    ty: type_index,
                }
            }
            _ => return None,
        })
    }

    /// Reads are guarded in place; only mutations use a generated helper.
    fn reads(self) -> bool {
        matches!(
            self,
            Self::Get(_) | Self::Size(_) | Self::Indirect { .. } | Self::TailIndirect { .. }
        )
    }

    fn mutation_table(self) -> Option<u32> {
        match self {
            Self::Set(t) | Self::Fill(t) | Self::Grow(t) => Some(t),
            Self::Copy { dst, .. } => Some(dst),
            Self::Init { table, .. } => Some(table),
            _ => None,
        }
    }
}

/// Discover all source operation shapes before assigning any helper indices.
/// No activation filter is accepted: functions outside the fork closure need
/// exactly the same table/segment tracking as functions inside it.
pub struct StateRewrites {
    keys: BTreeSet<Key>,
    synchronized: BTreeSet<u32>,
    resume_table: Option<u32>,
}

impl StateRewrites {
    pub fn discover(
        scan: &Scan<'_>,
        synchronized: BTreeSet<u32>,
        resume_table: Option<u32>,
        helper_limit: crate::limits::Work,
    ) -> Result<Self> {
        let tables = scan.types.as_ref().table_count();
        ensure!(
            synchronized.iter().all(|&t| t < tables) && resume_table.is_none_or(|t| t < tables),
            "unknown table in state plan"
        );
        let mut keys = BTreeSet::new();
        for payload in Parser::new(0).parse_all(scan.input()) {
            if let Payload::CodeSectionEntry(body) = payload? {
                let mut reader = body.get_operators_reader()?;
                while !reader.eof() {
                    if let Some(key) = Key::from_op(&reader.read()?, &synchronized, resume_table) {
                        if !key.reads() && !keys.contains(&key) {
                            ensure!(
                                crate::limits::units(keys.len()) < helper_limit,
                                "state rewrite exceeds helper budget"
                            );
                            keys.insert(key);
                        }
                    }
                }
            }
        }
        Ok(Self {
            keys,
            synchronized,
            resume_table,
        })
    }

    pub fn helper_count(&self) -> usize {
        self.keys.len()
    }

    /// First indices follow all source/private declarations already planned
    /// by the caller. This consumes discovery, making subsequent declaration
    /// changes unavailable to the body rewrite API.
    pub fn freeze<T: Reencode + ?Sized>(
        self,
        scan: &Scan<'_>,
        map: &mut T,
        first_type: u32,
        first_function: u32,
        hooks: StateHooks,
        metadata_budget: usize,
    ) -> Result<FrozenStateRewrites>
    where
        T::Error: std::error::Error + Send + Sync + 'static,
    {
        for bit in hooks.data.values().chain(hooks.elements.values()) {
            ensure!(
                bit.mask.is_power_of_two(),
                "segment tracker mask must name one bit"
            );
        }
        let types = scan.types.as_ref();
        let source_types = SourceTypes::new(scan);
        let index_type = |t| {
            if types.table_at(t).table64 {
                ValType::I64
            } else {
                ValType::I32
            }
        };
        let reference = |t| ValType::Ref(types.table_at(t).element_type);
        let mut signatures = Vec::new();
        let mut functions = Vec::new();
        let mut helpers = Vec::new();
        let mut calls = BTreeMap::new();
        let mut values = 0usize;
        for (ordinal, &key) in self.keys.iter().enumerate() {
            let (params, results) = match key {
                Key::Set(t) => (vec![index_type(t), reference(t)], vec![]),
                Key::Fill(t) => (vec![index_type(t), reference(t), index_type(t)], vec![]),
                Key::Copy { src, dst } => {
                    let count = if types.table_at(src).table64 && types.table_at(dst).table64 {
                        ValType::I64
                    } else {
                        ValType::I32
                    };
                    (vec![index_type(dst), index_type(src), count], vec![])
                }
                Key::Init { table, .. } => {
                    (vec![index_type(table), ValType::I32, ValType::I32], vec![])
                }
                Key::Grow(t) => (vec![reference(t), index_type(t)], vec![index_type(t)]),
                Key::Get(_) | Key::Size(_) | Key::Indirect { .. } | Key::TailIndirect { .. } => {
                    unreachable!("table reads are guarded in place")
                }
            };
            values = values
                .checked_add(params.len() + results.len())
                .context("state helper signature overflow")?;
            ensure!(
                values <= metadata_budget / 16,
                "state helpers exceed metadata budget"
            );
            let mapped_params = params
                .iter()
                .map(|&ty| source_types.value_type(map, ty))
                .collect::<Result<Vec<_>>>()?;
            let mapped_results = results
                .iter()
                .map(|&ty| source_types.value_type(map, ty))
                .collect::<Result<Vec<_>>>()?;
            signatures.push(FuncType::new(mapped_params, mapped_results));
            let ordinal = u32::try_from(ordinal)?;
            functions.push(
                first_type
                    .checked_add(ordinal)
                    .context("state helper type index overflow")?,
            );
            calls.insert(
                key,
                first_function
                    .checked_add(ordinal)
                    .context("state helper function index overflow")?,
            );
            let operation = match key {
                Key::Set(t) => Instruction::TableSet(map.table_index(t)?),
                Key::Fill(t) => Instruction::TableFill(map.table_index(t)?),
                Key::Copy { src, dst } => Instruction::TableCopy {
                    src_table: map.table_index(src)?,
                    dst_table: map.table_index(dst)?,
                },
                Key::Init { table, elem } => Instruction::TableInit {
                    table: map.table_index(table)?,
                    elem_index: map.element_index(elem)?,
                },
                Key::Grow(t) => Instruction::TableGrow(map.table_index(t)?),
                Key::Get(_) | Key::Size(_) | Key::Indirect { .. } | Key::TailIndirect { .. } => {
                    unreachable!("table reads are guarded in place")
                }
            };
            let marker = key
                .mutation_table()
                .map(|t| {
                    hooks
                        .tables
                        .get(&t)
                        .copied()
                        .context("missing source table dirty marker")
                })
                .transpose()?;
            helpers.push(Helper {
                key,
                params,
                operation,
                marker,
            });
        }
        let declarations = FrozenDeclarations::new(signatures, functions, metadata_budget)?;
        Ok(FrozenStateRewrites {
            declarations,
            helpers,
            calls,
            synchronized: self.synchronized,
            resume_table: self.resume_table,
            hooks,
        })
    }
}

struct Helper {
    key: Key,
    params: Vec<ValType>,
    operation: Instruction<'static>,
    marker: Option<TableMarkers>,
}

pub struct FrozenStateRewrites {
    declarations: FrozenDeclarations,
    helpers: Vec<Helper>,
    calls: BTreeMap<Key, u32>,
    synchronized: BTreeSet<u32>,
    resume_table: Option<u32>,
    hooks: StateHooks,
}

impl FrozenStateRewrites {
    pub fn declarations(&self) -> &FrozenDeclarations {
        &self.declarations
    }

    pub fn emit_function<T: Reencode + ?Sized>(
        &self,
        source: &FunctionIr<'_>,
        map: &mut T,
        limit: usize,
    ) -> Result<Function>
    where
        T::Error: std::error::Error + Send + Sync + 'static,
    {
        let mut output = map.new_function_with_parsed_locals(&source.source)?;
        for instruction in &source.instructions {
            let operation = map.instruction(instruction.operation.clone())?;
            self.emit_source(instruction, operation, &mut output, limit)?;
        }
        Ok(output)
    }

    /// Whether `source` reads a synchronized table and so needs the inline
    /// guard. The guard leaves the operand stack unchanged.
    fn guards(&self, source: &Operator<'_>) -> bool {
        Key::from_op(source, &self.synchronized, self.resume_table).is_some_and(Key::reads)
    }

    /// Decide which inline guards a body that is never resumed mid-way can
    /// skip or move in front of a loop. See `guards.rs`.
    pub fn plan_guards(&self, body: &FunctionIr<'_>) -> GuardPlan {
        guards::plan(&body.instructions, body.locals.len(), &|op| {
            Key::from_op(op, &self.synchronized, self.resume_table).filter(|k| k.reads())
        })
    }

    /// Compose with constructor and continuation hooks. Branch depths and
    /// locals in `operation` already name their final physical destinations.
    pub fn emit_source(
        &self,
        source: &SourceInstruction<'_>,
        operation: Instruction<'_>,
        output: &mut Function,
        limit: usize,
    ) -> Result<()> {
        self.emit_source_range(source, operation, output, limit)
            .map(|_| ())
    }

    /// Return only the source operation (or its semantic helper call),
    /// excluding table guards and segment bookkeeping emitted around it.
    pub(crate) fn emit_source_range(
        &self,
        source: &SourceInstruction<'_>,
        operation: Instruction<'_>,
        output: &mut Function,
        limit: usize,
    ) -> Result<std::ops::Range<usize>> {
        self.emit_planned_source_range(source, operation, output, limit, None)
    }

    /// As `emit_source_range`, applying `plan` from `plan_guards` for the
    /// same body. Without a plan every synchronized-table read is guarded.
    pub(crate) fn emit_planned_source_range(
        &self,
        source: &SourceInstruction<'_>,
        operation: Instruction<'_>,
        output: &mut Function,
        limit: usize,
        plan: Option<&GuardPlan>,
    ) -> Result<std::ops::Range<usize>> {
        let op = &source.operation;
        let action = plan.and_then(|plan| plan.action(source.point.offset));
        if action == Some(GuardAction::Hoist) {
            self.hooks.guard.emit(output);
        }
        let guard = self.guards(op) && action != Some(GuardAction::Skip);
        let range = if matches!(
            op,
            Operator::CallIndirect { .. } | Operator::ReturnCallIndirect { .. }
        ) && matches!(operation, Instruction::Call(_) | Instruction::ReturnCall(_))
        {
            // The continuation/tail plan already selected its transport.
            // Retain that route rather than replacing it with a raw call.
            if guard {
                self.hooks.guard.emit(output);
            }
            let start = output.byte_len();
            output.instruction(&operation);
            start..output.byte_len()
        } else if self.guards(op) {
            if guard {
                self.hooks.guard.emit(output);
            }
            let start = output.byte_len();
            output.instruction(&operation);
            start..output.byte_len()
        } else if let Some(key) = Key::from_op(op, &self.synchronized, self.resume_table) {
            let function = *self
                .calls
                .get(&key)
                .context("state operation was not discovered before freezing")?;
            let start = output.byte_len();
            if matches!(key, Key::TailIndirect { .. }) {
                output.instruction(&Instruction::ReturnCall(function));
            } else {
                output.instruction(&Instruction::Call(function));
            }
            start..output.byte_len()
        } else {
            let start = output.byte_len();
            output.instruction(&operation);
            let range = start..output.byte_len();
            let bit = match *op {
                Operator::DataDrop { data_index } => self.hooks.data.get(&data_index),
                Operator::ElemDrop { elem_index } => self.hooks.elements.get(&elem_index),
                _ => None,
            };
            if let Some(bit) = bit {
                output
                    .instruction(&Instruction::GlobalGet(bit.global))
                    .instruction(&Instruction::I32Const(bit.mask as i32))
                    .instruction(&Instruction::I32Or)
                    .instruction(&Instruction::GlobalSet(bit.global));
            }
            range
        };
        ensure!(
            output.byte_len() <= limit,
            "state rewrite exceeds function output budget"
        );
        Ok(range)
    }

    pub fn emit_helper(&self, ordinal: u32, limit: usize) -> Result<Function> {
        let helper = self
            .helpers
            .get(ordinal as usize)
            .context("unknown frozen state helper")?;
        let grow_type = if let Key::Grow(_) = helper.key {
            Some(helper.params[1])
        } else {
            None
        };
        let locals = grow_type.map(|t| {
            (
                1,
                if t == ValType::I64 {
                    wasm_encoder::ValType::I64
                } else {
                    wasm_encoder::ValType::I32
                },
            )
        });
        let mut output = Function::new(locals.into_iter());
        // Every remaining helper mutates a table (reads are guarded in place).
        // A mutation of an instance's private table has no peers to exclude.
        let private = helper
            .key
            .mutation_table()
            .is_some_and(|table| self.hooks.private.contains(&table));
        if !private {
            output.instruction(&Instruction::Call(self.hooks.mutation_begin));
        }
        for i in 0..helper.params.len() as u32 {
            output.instruction(&Instruction::LocalGet(i));
        }
        output.instruction(&helper.operation);
        if let Some(marker) = helper.marker {
            if let Some(index_type) = grow_type {
                let result = helper.params.len() as u32;
                output.instruction(&Instruction::LocalSet(result));
                as_i64(&mut output, result, index_type);
                as_i64(&mut output, 1, index_type);
                output
                    .instruction(&Instruction::Call(marker.grow))
                    .instruction(&Instruction::LocalGet(result));
            } else {
                as_i64(&mut output, 0, helper.params[0]);
                if matches!(helper.key, Key::Set(_)) {
                    output.instruction(&Instruction::I64Const(1));
                } else {
                    as_i64(&mut output, 2, helper.params[2]);
                }
                output.instruction(&Instruction::Call(marker.mark));
            }
        }
        output.instruction(&Instruction::End);
        ensure!(
            output.byte_len() <= limit,
            "state helper exceeds function output budget"
        );
        Ok(output)
    }
}

fn as_i64(output: &mut Function, local: u32, ty: ValType) {
    output.instruction(&Instruction::LocalGet(local));
    if ty == ValType::I32 {
        output.instruction(&Instruction::I64ExtendI32U);
    }
}
