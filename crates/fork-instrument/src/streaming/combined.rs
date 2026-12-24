//! Instrument a program once for both process fork and the SDK's guest-local
//! continuations. A program that has continuations and cannot fork gets none
//! of the fork parts described here; `pipeline/continuations.rs` plans it.
//!
//! Lowering continuations into a finished module and then fork-instrumenting
//! that output wraps every function on both paths twice, and the fork pass
//! also wraps the continuation pass's transports and resume thunks. Instead,
//! a cheap pre-pass rewrites the SDK provider's trapping placeholders into
//! ordinary code, and the single fork pipeline instruments the union of the
//! fork and suspend closures. A runtime capture-kind global, set by the
//! controls that start an unwind or rewind, routes frames to the host fork
//! transport or to the SDK provider and selects where a capture stops:
//!
//! * The pre-pass turns `dispatch_v2` into code that narrows the shadow-stack
//!   window and calls a new private function `enter_v3(record, entry,
//!   argument, resume)`, which calls `entry(argument)` and returns 0.
//! * `dispatch_v2` is an ordinary activation, so a fork inside a running
//!   continuation saves it like any other frame (its locals hold the parent's
//!   stack pointer and window).
//! * The transport for the one call `dispatch_v2 -> enter_v3` is generated
//!   specially: it starts a local replay when `resume` is set, and its
//!   handler for the private unwind tag stops a local capture (returns 1)
//!   while re-throwing a fork capture. Transports are re-entered on every
//!   rewind, so the stop point exists again in a forked child.
//! * The pre-pass also adds the typed tables that hold references saved by a
//!   suspended continuation, with their codecs, as module state. The fork
//!   pass captures and restores them, so a forked child can resume a
//!   continuation that was suspended holding a reference, but keeps them out
//!   of the table state the process's threads share.
//!
//! See docs/fork-instrumentation.md ("Guest-local continuations").
use super::*;
use crate::{
    Options,
    artifact_io::{ArtifactSpool, MappedArtifact},
    native::Limits,
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;
use wasm_encoder::{
    BlockType, Catch as Handler, ConstExpr, FuncType, Function, GlobalType, Instruction, RefType,
    TableType, ValType,
    reencode::{Reencode, RoundtripReencoder},
};
use wasmparser::ExternalKind;

pub const PREFIX: &str = "__kandelo_local_continuation_";
/// Added by the pre-pass and consumed (and removed) by the fork pass of the
/// same invocation. It never appears in an input or an output.
const ENTER_EXPORT: &str = "enter_v3";
/// Exports of the tables holding suspended continuations' references. A
/// suspended continuation belongs to its thread, whose instance allocates the
/// slots, so these tables are never shared with peers (`tables.rs`).
pub const REFERENCE_TABLE_EXPORT: &str = "__kandelo_local_continuation_references_";
/// Reference codecs the pre-pass adds, in `REFERENCE_TYPES` order.
const CODEC_EXPORTS: [(&str, &str); 4] = [
    ("encode_funcref", "decode_funcref"),
    ("encode_externref", "decode_externref"),
    ("encode_exnref", "decode_exnref"),
    ("encode_anyref", "decode_anyref"),
];
pub const KIND_FORK: i32 = 0;
pub const KIND_LOCAL: i32 = 1;

pub const REFERENCE_TYPES: [RefType; 4] = [
    RefType::FUNCREF,
    RefType::EXTERNREF,
    RefType::EXNREF,
    RefType::ANYREF,
];

/// Lower guest-local continuations, if the input carries any, before fork
/// analysis. The fork pass then instruments the program once, for fork (if it
/// has a fork entry) and continuations together.
///
/// WHY a side module is refused: each instance would need its own provider
/// state and site table, and a suspend could cross modules that do not share
/// them. No side module links the provider.
pub(crate) fn lower(
    input: &[u8],
    options: &Options,
    limits: Limits,
) -> Result<Option<MappedArtifact>> {
    let header = Header::read(input)?;
    if header.link_exports.is_empty() {
        return Ok(None);
    }
    ensure!(
        !header.side_module && options.entry_import != "env.fork",
        "guest-local continuations are not supported in a side module: link \
         sdk/kandelo/continuation into the main program only"
    );
    // The pre-pass adds these; the SDK provider does not export them.
    for name in [ENTER_EXPORT].into_iter().chain(
        CODEC_EXPORTS
            .iter()
            .flat_map(|(encode, decode)| [*encode, *decode]),
    ) {
        ensure!(
            !header.link_exports.contains(name),
            "{PREFIX}{name} is reserved for wasm-fork-instrument; an input must not export it"
        );
    }
    prelower(input, limits)
}

/// What the section headers before the code section say about an input.
struct Header {
    link_exports: BTreeSet<String>,
    side_module: bool,
}

impl Header {
    fn read(input: &[u8]) -> Result<Self> {
        let mut header = Self {
            link_exports: BTreeSet::new(),
            side_module: false,
        };
        for payload in wasmparser::Parser::new(0).parse_all(input) {
            match payload? {
                wasmparser::Payload::CustomSection(section) if section.name() == "dylink.0" => {
                    header.side_module = true;
                }
                wasmparser::Payload::ExportSection(exports) => {
                    for export in exports {
                        if let Some(suffix) = export?.name.strip_prefix(PREFIX) {
                            header.link_exports.insert(suffix.to_owned());
                        }
                    }
                }
                wasmparser::Payload::CodeSectionStart { .. } | wasmparser::Payload::End(_) => {
                    break;
                }
                _ => {}
            }
        }
        Ok(header)
    }
}

fn export(scan: &Scan<'_>, suffix: &str, expected: ExternalKind) -> Result<u32> {
    let (_, kind, index) = scan
        .exports
        .iter()
        .find(|(name, _, _)| name.strip_prefix(PREFIX) == Some(suffix))
        .with_context(|| format!("missing local continuation link symbol {PREFIX}{suffix}"))?;
    ensure!(*kind == expected, "wrong entity kind for {PREFIX}{suffix}");
    Ok(*index)
}

/// A function defined by the module, with the given signature.
///
/// WHY: the instrumenter calls these provider functions from generated code.
/// A provider built for another contract must fail here with its name, not
/// later as an anonymous validation error or a wrong-value call.
fn defined_function(
    scan: &Scan<'_>,
    suffix: &str,
    params: &[wasmparser::ValType],
    results: &[wasmparser::ValType],
) -> Result<u32> {
    let index = export(scan, suffix, ExternalKind::Func)?;
    let function = &scan.functions[index as usize];
    ensure!(function.body.is_some(), "{PREFIX}{suffix} is imported");
    let types = scan.types.as_ref();
    let ty = types
        .get(types.core_type_at_in_module(function.ty))
        .with_context(|| format!("{PREFIX}{suffix} type"))?
        .composite_type
        .unwrap_func();
    ensure!(
        ty.params() == params && ty.results() == results,
        "{PREFIX}{suffix} has type {:?} -> {:?}, expected {params:?} -> {results:?}: rebuild the \
         continuation provider (sdk/kandelo/continuation) with this SDK",
        ty.params(),
        ty.results()
    );
    Ok(index)
}

fn global_export(scan: &Scan<'_>, name: &str) -> Result<Option<u32>> {
    let Some((_, _, index)) = scan
        .exports
        .iter()
        .find(|(export, kind, _)| export == name && *kind == ExternalKind::Global)
    else {
        return Ok(None);
    };
    let ty = scan.types.as_ref().global_at(*index);
    ensure!(
        ty.mutable && ty.content_type == wasmparser::ValType::I32,
        "{name} must be a mutable i32 global"
    );
    Ok(Some(*index))
}

/// The SDK provider's link symbols and their signatures
/// (sdk/kandelo/continuation/src/lib.rs, wasm32).
const SDK_PROVIDER: &[(&str, &[wasmparser::ValType], &[wasmparser::ValType])] = {
    use wasmparser::ValType::I32;
    &[
        ("dispatch_v2", &[I32; 6], &[I32]),
        ("dispatch_finish", &[I32], &[]),
        ("suspend", &[], &[]),
        ("reserve", &[I32], &[I32]),
        ("reserve_library", &[I32, I32], &[I32]),
        ("commit", &[I32], &[]),
        ("next", &[I32], &[I32]),
        ("peek", &[I32], &[I32]),
        ("resume_peek", &[I32], &[I32]),
        ("vector_begin", &[I32], &[I32]),
        ("vector_append", &[I32, I32], &[]),
        ("vector_finish", &[I32], &[I32]),
        ("vector_get", &[I32, I32], &[I32]),
        ("track_reference", &[I32, I32], &[]),
        ("clear_reference", &[I32, I32], &[]),
        ("unwind_begin", &[I32], &[]),
        ("unwind_end", &[], &[]),
        ("rewind_begin", &[I32], &[]),
        ("rewind_end", &[], &[]),
        ("resume_sites", &[], &[I32]),
        ("restored", &[], &[]),
        ("leave", &[], &[I32]),
        ("resolve_sites", &[I32; 3], &[I32]),
        ("sites_map", &[], &[I32]),
        ("set_sites_map", &[I32], &[]),
    ]
};

/// The function index of SDK provider link symbol `suffix`, once its
/// signature is checked.
pub(crate) fn sdk_function(scan: &Scan<'_>, suffix: &str) -> Result<u32> {
    let (_, params, results) = SDK_PROVIDER
        .iter()
        .find(|(name, _, _)| *name == suffix)
        .with_context(|| format!("{suffix} is not an SDK continuation link symbol"))?;
    defined_function(scan, suffix, params, results)
}

pub(crate) fn check_sdk_provider(scan: &Scan<'_>) -> Result<()> {
    for (suffix, _, _) in SDK_PROVIDER {
        sdk_function(scan, suffix)?;
    }
    Ok(())
}

/// Source indices of the SDK provider in a pre-lowered module.
#[derive(Clone, Debug)]
pub struct CombinedSource {
    pub suspend: u32,
    pub dispatch: u32,
    pub enter: u32,
    pub reserve: u32,
    pub reserve_library: u32,
    pub commit: u32,
    pub next: u32,
    pub peek: u32,
    pub resume_peek: u32,
    pub vector_begin: u32,
    pub vector_append: u32,
    pub vector_finish: u32,
    pub vector_get: u32,
    /// encode/decode pairs in `REFERENCE_TYPES` order, added by the pre-pass.
    pub codecs: [(u32, u32); 4],
    /// unwind_begin, unwind_end, rewind_begin, rewind_end placeholders.
    pub aliases: [u32; 4],
    /// On-demand resume: the provider function that finds or requests the
    /// resume code of the active continuation's saved frames, and the three
    /// placeholders it calls. Replay output never reaches them.
    pub resume_sites: u32,
    /// The provider functions behind the `RESTORED` and `LEAVE` helpers.
    pub restored: u32,
    pub leave: u32,
    pub resolve_sites: u32,
    pub sites_map: u32,
    pub set_sites_map: u32,
    /// `__stack_base`, when the program checks its shadow stack.
    pub stack_base: Option<u32>,
    /// The program can load side modules.
    pub loads_libraries: bool,
    /// Provider callbacks run outside a local capture: their call edges do
    /// not extend the suspend closure.
    pub boundaries: BTreeSet<u32>,
}

impl CombinedSource {
    /// The provider of a module this invocation's pre-pass produced.
    pub fn discover(scan: &Scan<'_>) -> Result<Option<Self>> {
        if !scan
            .exports
            .iter()
            .any(|(name, _, _)| name.strip_prefix(PREFIX) == Some(ENTER_EXPORT))
        {
            return Ok(None);
        }
        use wasmparser::ValType::I32;
        check_sdk_provider(scan)?;
        let f = |suffix| sdk_function(scan, suffix);
        let enter = defined_function(scan, ENTER_EXPORT, &[I32; 4], &[I32])?;
        let boundaries = scan
            .exports
            .iter()
            .filter(|(name, kind, index)| {
                name.starts_with(PREFIX) && *kind == ExternalKind::Func && *index != enter
            })
            .map(|(_, _, index)| *index)
            .collect();
        let mut codecs = [(0, 0); 4];
        for (codec, (ty, (encode, decode))) in codecs
            .iter_mut()
            .zip(REFERENCE_TYPES.into_iter().zip(CODEC_EXPORTS))
        {
            let reference = wasmparser::ValType::Ref(source_ref_type(ty));
            *codec = (
                defined_function(scan, encode, &[reference], &[I32])?,
                defined_function(scan, decode, &[I32], &[reference])?,
            );
        }
        Ok(Some(Self {
            suspend: f("suspend")?,
            dispatch: f("dispatch_v2")?,
            enter,
            reserve: f("reserve")?,
            reserve_library: f("reserve_library")?,
            commit: f("commit")?,
            next: f("next")?,
            peek: f("peek")?,
            resume_peek: f("resume_peek")?,
            vector_begin: f("vector_begin")?,
            vector_append: f("vector_append")?,
            vector_finish: f("vector_finish")?,
            vector_get: f("vector_get")?,
            codecs,
            aliases: [
                f("unwind_begin")?,
                f("unwind_end")?,
                f("rewind_begin")?,
                f("rewind_end")?,
            ],
            resume_sites: f("resume_sites")?,
            restored: f("restored")?,
            leave: f("leave")?,
            resolve_sites: f("resolve_sites")?,
            sites_map: f("sites_map")?,
            set_sites_map: f("set_sites_map")?,
            stack_base: global_export(scan, "__stack_base")?,
            loads_libraries: scan.functions.iter().any(|function| {
                function.import.as_ref().is_some_and(|(module, name)| {
                    crate::call_graph::is_dynamic_linker_function_import(module, name)
                })
            }),
            boundaries,
        }))
    }

    /// The suspend closure, up to the provider callbacks and `dispatch_v2`.
    ///
    /// A side module's function can call back into the program and suspend,
    /// so an indirect call the program's own functions cannot satisfy is in
    /// the closure of a program that loads side modules.
    pub fn reaching(&self, scan: &Scan<'_>) -> Result<ReachingPlan> {
        let mut reaching =
            scan.reaching_until([self.suspend], self.loads_libraries, &self.boundaries)?;
        // The suspend function starts or ends replay. It is the callee of
        // the innermost saved activation and must execute normally on replay.
        reaching.activations.remove(&self.suspend);
        Ok(reaching)
    }
}

fn source_ref_type(ty: RefType) -> wasmparser::RefType {
    match ty {
        RefType::FUNCREF => wasmparser::RefType::FUNCREF,
        RefType::EXTERNREF => wasmparser::RefType::EXTERNREF,
        RefType::EXNREF => wasmparser::RefType::EXNREF,
        RefType::ANYREF => wasmparser::RefType::ANYREF,
        _ => unreachable!("continuation reference class"),
    }
}

// ---------------------------------------------------------------------------
// Pre-pass: replace the provider's trapping placeholders with ordinary code.

struct Prelower {
    declarations: FrozenDeclarations,
    module: FrozenModuleDeclarations,
    dispatch: u32,
    dispatch_body: Function,
    clear_reference: u32,
    clear_body: Function,
    /// enter_v3, then the reference codecs.
    helpers: Vec<Function>,
    /// The unwind and rewind placeholders. The fork pass aliases them to its
    /// local controls; until then they return normally so the fork sink
    /// analysis does not treat a suspend as the end of a fork child.
    placeholders: [u32; 4],
}

impl Reencode for Prelower {
    type Error = std::convert::Infallible;
}

impl FunctionTransform for Prelower {
    fn declarations(&self) -> Option<&FrozenDeclarations> {
        Some(&self.declarations)
    }
    fn module_declarations(&self) -> Option<&FrozenModuleDeclarations> {
        Some(&self.module)
    }
    fn emit_helper(&mut self, helper: u32, _limit: usize) -> Result<Function> {
        self.helpers
            .get(helper as usize)
            .cloned()
            .context("unknown continuation pre-lowering helper")
    }
    fn transform_body(
        &mut self,
        original_function: u32,
        body: wasmparser::FunctionBody<'_>,
        limit: usize,
    ) -> Result<Function> {
        if original_function == self.dispatch {
            return Ok(self.dispatch_body.clone());
        }
        if original_function == self.clear_reference {
            return Ok(self.clear_body.clone());
        }
        if self.placeholders.contains(&original_function) {
            let mut function = Function::new([]);
            function.instruction(&Instruction::End);
            return Ok(function);
        }
        let mut function = self.new_function_with_parsed_locals(&body)?;
        let mut reader = body.get_operators_reader()?;
        while !reader.eof() {
            let op = reader.read()?;
            function.instruction(&self.instruction(op)?);
            ensure!(
                function.byte_len() <= limit,
                "encoded function exceeds streaming output budget"
            );
        }
        Ok(function)
    }
}

// dispatch_v2(record, bottom, top, entry, argument, resume) and its locals.
const RECORD: u32 = 0;
const BOTTOM: u32 = 1;
const TOP: u32 = 2;
const ENTRY: u32 = 3;
const ARGUMENT: u32 = 4;
const RESUME: u32 = 5;
const PARENT_STACK: u32 = 6;
const PARENT_LIMIT: u32 = 7;
const PARENT_BASE: u32 = 8;
const RESULT: u32 = 9;

/// A typed table of references held by suspended continuations, and the
/// lowest index that may be free.
#[derive(Clone, Copy)]
struct ReferenceTable {
    table: u32,
    next: u32,
    ty: RefType,
}

pub(crate) fn prelower(input: &[u8], limits: Limits) -> Result<Option<MappedArtifact>> {
    let scan = scan(input)?;
    crate::native::reject_instrumented_input(input)?;
    ensure!(
        !scan
            .exports
            .iter()
            .any(|(name, _, _)| name.strip_prefix(PREFIX) == Some("dispatch_v1")),
        "{PREFIX}dispatch_v1 is no longer supported: rebuild the continuation provider \
         (sdk/kandelo/continuation) for dispatch_v2"
    );
    check_sdk_provider(&scan)?;
    let f = |suffix| sdk_function(&scan, suffix);
    let dispatch = f("dispatch_v2")?;
    let finish = f("dispatch_finish")?;
    let track_reference = f("track_reference")?;
    let clear_reference = f("clear_reference")?;
    let placeholders = [
        f("unwind_begin")?,
        f("unwind_end")?,
        f("rewind_begin")?,
        f("rewind_end")?,
    ];
    let budget = limits.pipeline.metadata_bytes;
    let stack_pointer = FrameEnvironment::discover(&scan, &mut RoundtripReencoder, budget)?
        .stack_pointer
        .context("SDK local continuations require a mutable stack pointer")?;
    ensure!(
        scan.types.as_ref().global_at(stack_pointer).content_type == wasmparser::ValType::I32,
        "SDK local continuations require a wasm32 shadow stack"
    );
    // The stack check (`stack-check`) bounds every `__stack_pointer`
    // assignment by the running thread's window, so the switch onto a
    // continuation's stack must move the window with the pointer.
    let window = match (
        global_export(&scan, "__stack_limit")?,
        global_export(&scan, "__stack_base")?,
    ) {
        (Some(limit), Some(base)) => Some((limit, base)),
        (None, None) => None,
        _ => bail!("a program must export both __stack_limit and __stack_base or neither"),
    };
    let function_table = scan
        .exports
        .iter()
        .find(|(name, kind, _)| name == "__indirect_function_table" && *kind == ExternalKind::Table)
        .map(|(_, _, index)| *index)
        .context("SDK local continuations require the LLD function table")?;
    let types = scan.types.as_ref();
    let source_types = types.core_type_count_in_module();
    let mut declared = Vec::new();
    let mut declare = |ty: FuncType| {
        declared.push(ty);
        source_types + declared.len() as u32 - 1
    };
    // Reuse a source `(i32) -> ()` for the entry call when one exists.
    let entry_type = (0..source_types)
        .find(|&index| {
            let ty = types.get(types.core_type_at_in_module(index)).unwrap();
            ty.is_final
                && ty.supertype_idx.is_none()
                && matches!(&ty.composite_type.inner,
                    wasmparser::CompositeInnerType::Func(f)
                        if f.params() == [wasmparser::ValType::I32] && f.results().is_empty())
        })
        .unwrap_or_else(|| declare(FuncType::new([ValType::I32], [])));
    let mut functions = vec![declare(FuncType::new([ValType::I32; 4], [ValType::I32]))];
    for ty in REFERENCE_TYPES {
        functions.push(declare(FuncType::new([ValType::Ref(ty)], [ValType::I32])));
        functions.push(declare(FuncType::new([ValType::I32], [ValType::Ref(ty)])));
    }
    let declarations = FrozenDeclarations::new(declared, functions, budget)?;
    let first_helper = u32::try_from(scan.functions.len())?;
    let mut module = ModuleDeclarationBuilder::new(&scan, None, budget)?;
    module.export(
        &format!("{PREFIX}{ENTER_EXPORT}"),
        wasm_encoder::ExportKind::Func,
        first_helper,
    )?;
    let mut references = Vec::new();
    for (class, (ty, (encode, decode))) in
        REFERENCE_TYPES.into_iter().zip(CODEC_EXPORTS).enumerate()
    {
        let table = module.table(
            TableType {
                element_type: ty,
                minimum: 1, // index zero is the null reference
                maximum: None,
                table64: false,
                shared: false,
            },
            None,
        )?;
        module.export(
            &format!("{REFERENCE_TABLE_EXPORT}{class}"),
            wasm_encoder::ExportKind::Table,
            table,
        )?;
        let next = module.global(
            GlobalType {
                val_type: ValType::I32,
                mutable: true,
                shared: false,
            },
            ConstExpr::i32_const(1),
        )?;
        references.push(ReferenceTable { table, next, ty });
        let encode_function = first_helper + 1 + 2 * class as u32;
        for (name, function) in [(encode, encode_function), (decode, encode_function + 1)] {
            module.export(
                &format!("{PREFIX}{name}"),
                wasm_encoder::ExportKind::Func,
                function,
            )?;
        }
    }

    let mut helpers = vec![enter_body(entry_type, function_table)];
    for (class, reference) in references.iter().enumerate() {
        helpers.push(encode_body(*reference, class as u32, track_reference));
        helpers.push(decode_body(*reference));
    }
    let mut transform = Prelower {
        declarations,
        module: module.freeze(),
        dispatch,
        dispatch_body: dispatch_body(first_helper, finish, stack_pointer, window),
        clear_reference,
        clear_body: clear_body(&references),
        helpers,
        placeholders,
    };
    let mut raw = ArtifactSpool::new(limits.output_bytes)?;
    emit_remapped(&scan, &mut transform, &mut raw, limits.pipeline.emission)?;
    let raw = raw.freeze()?;
    let mut declared = ArtifactSpool::new(limits.output_bytes)?;
    crate::target_features::write_declared_features(
        raw.bytes(),
        &mut declared,
        limits.pipeline.emission.max_metadata_section_bytes,
    )?;
    let artifact = declared.freeze()?;
    crate::native::validate(artifact.bytes()).context("validate continuation pre-lowering")?;
    Ok(Some(artifact))
}

/// `enter_v3(record, entry, argument, resume)`: run the continuation's entry.
fn enter_body(entry_type: u32, function_table: u32) -> Function {
    use Instruction::*;
    let mut body = Function::new([]);
    for op in [
        LocalGet(2),
        LocalGet(1),
        CallIndirect {
            type_index: entry_type,
            table_index: function_table,
        },
        I32Const(0),
        End,
    ] {
        body.instruction(&op);
    }
    body
}

fn dispatch_body(
    enter: u32,
    finish: u32,
    stack_pointer: u32,
    window: Option<(u32, u32)>,
) -> Function {
    use Instruction::*;
    let mut d = Function::new_with_locals_types([ValType::I32; 4]);
    let mut emit = |op: Instruction<'_>| {
        d.instruction(&op);
    };
    let leave = |emit: &mut dyn FnMut(Instruction<'static>)| {
        if let Some((limit, base)) = window {
            emit(LocalGet(PARENT_LIMIT));
            emit(GlobalSet(limit));
            emit(LocalGet(PARENT_BASE));
            emit(GlobalSet(base));
        }
        emit(LocalGet(PARENT_STACK));
        emit(GlobalSet(stack_pointer));
    };
    emit(GlobalGet(stack_pointer));
    emit(LocalSet(PARENT_STACK));
    if let Some((limit, base)) = window {
        emit(GlobalGet(limit));
        emit(LocalSet(PARENT_LIMIT));
        emit(GlobalGet(base));
        emit(LocalSet(PARENT_BASE));
    }
    emit(Block(BlockType::Result(ValType::EXNREF)));
    emit(TryTable(
        BlockType::Empty,
        std::borrow::Cow::Owned(vec![Handler::AllRef { label: 0 }]),
    ));
    // Narrow the window before the first assignment onto the continuation's
    // stack. A replay restores its saved pointer in the enter transport.
    if let Some((limit, base)) = window {
        emit(LocalGet(BOTTOM));
        emit(GlobalSet(limit));
        emit(LocalGet(TOP));
        emit(GlobalSet(base));
    }
    emit(LocalGet(RESUME));
    emit(I32Eqz);
    emit(If(BlockType::Empty));
    emit(LocalGet(TOP));
    emit(GlobalSet(stack_pointer));
    emit(End);
    emit(LocalGet(RECORD));
    emit(LocalGet(ENTRY));
    emit(LocalGet(ARGUMENT));
    emit(LocalGet(RESUME));
    emit(Call(enter));
    emit(LocalSet(RESULT));
    emit(End);
    leave(&mut emit);
    emit(LocalGet(RESULT));
    emit(Call(finish));
    emit(LocalGet(RESULT));
    emit(Return);
    emit(End);
    // An ordinary exception may escape the user's callback. Releasing TLS
    // ownership on the restored caller stack precedes rethrow.
    leave(&mut emit);
    emit(I32Const(0));
    emit(Call(finish));
    emit(ThrowRef);
    emit(End);
    d
}

/// Store a reference at the first free index at or above the hint, record
/// the index in the frame being saved, and return it. Null encodes as 0.
fn encode_body(r: ReferenceTable, class: u32, track_reference: u32) -> Function {
    use Instruction::*;
    let mut body = Function::new_with_locals_types([ValType::I32]);
    let slot = 1;
    for op in [
        LocalGet(0),
        RefIsNull,
        If(BlockType::Empty),
        I32Const(0),
        Return,
        End,
        GlobalGet(r.next),
        LocalSet(slot),
        Block(BlockType::Empty),
        Loop(BlockType::Empty),
        LocalGet(slot),
        TableSize(r.table),
        I32Eq,
        If(BlockType::Empty),
        RefNull(r.ty.heap_type),
        I32Const(1),
        TableGrow(r.table),
        I32Const(-1),
        I32Eq,
        If(BlockType::Empty),
        Unreachable,
        End,
        Br(2),
        End,
        LocalGet(slot),
        TableGet(r.table),
        RefIsNull,
        BrIf(1),
        LocalGet(slot),
        I32Const(1),
        I32Add,
        LocalSet(slot),
        Br(0),
        End,
        End,
        I32Const(class as i32),
        LocalGet(slot),
        Call(track_reference),
        LocalGet(slot),
        LocalGet(0),
        TableSet(r.table),
        LocalGet(slot),
        I32Const(1),
        I32Add,
        GlobalSet(r.next),
        LocalGet(slot),
        End,
    ] {
        body.instruction(&op);
    }
    body
}

fn decode_body(r: ReferenceTable) -> Function {
    let mut body = Function::new([]);
    body.instruction(&Instruction::LocalGet(0));
    body.instruction(&Instruction::TableGet(r.table));
    body.instruction(&Instruction::End);
    body
}

/// `clear_reference(class, index)`: release a discarded capture's reference.
fn clear_body(references: &[ReferenceTable]) -> Function {
    use Instruction::*;
    let mut body = Function::new([]);
    for (class, r) in references.iter().enumerate() {
        for op in [
            LocalGet(0),
            I32Const(class as i32),
            I32Eq,
            If(BlockType::Empty),
            LocalGet(1),
            RefNull(r.ty.heap_type),
            TableSet(r.table),
            LocalGet(1),
            GlobalGet(r.next),
            I32LtU,
            If(BlockType::Empty),
            LocalGet(1),
            GlobalSet(r.next),
            End,
            Return,
            End,
        ] {
            body.instruction(&op);
        }
    }
    body.instruction(&Unreachable);
    body.instruction(&End);
    body
}

// ---------------------------------------------------------------------------
// Runtime helpers. In a program that can fork they follow the fork controls.

/// Helper ordinals, relative to the first continuation helper.
pub const LOCAL_UNWIND_BEGIN: u32 = 0;
pub const LOCAL_UNWIND_END: u32 = 1;
pub const LOCAL_REWIND_BEGIN: u32 = 2;
pub const LOCAL_REWIND_END: u32 = 3;
/// reserve, commit, next, peek, resume_peek, vector_{begin,append,finish,get}
pub const TRANSPORT: u32 = 4;
/// encode/decode for funcref, externref, exnref, anyref
pub const CODECS: u32 = 13;
/// On demand: call a site table slot under the local capture's stop point.
pub const RUN_SITE: u32 = 21;
/// On demand: read and write the address of this instance's site map.
pub const SITES_MAP: u32 = 22;
pub const SET_SITES_MAP: u32 = 23;
/// On demand: a saved frame's function has restored it.
pub const RESTORED: u32 = 24;
/// On demand: a resumed function is done. Returns the site table slot of its
/// saved caller, with the cursor at that caller's frame, or zero.
pub const LEAVE: u32 = 25;
/// On demand: `reserve` for a frame of the side module whose ID comes first.
pub const RESERVE_LIBRARY: u32 = 26;
pub const HELPERS: u32 = 27;

/// How many continuation helpers the runtime declares.
pub(super) fn helpers(on_demand: bool) -> u32 {
    if on_demand { HELPERS } else { RUN_SITE }
}

/// Inputs resolved by the pipeline before the runtime is planned.
#[derive(Clone, Debug)]
pub struct CombinedInputs {
    pub source: CombinedSource,
    pub resume_slots: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct CombinedIndices {
    pub kind_global: u32,
    pub local_resume_table: u32,
    pub local_resume_slots: u32,
    pub local_frames_start: u32,
    pub enter: u32,
    /// Source index of `enter_v3`, whose one call always uses a transport.
    pub enter_source: u32,
    pub local_rewind_begin: u32,
    pub local_unwind_end: u32,
    /// `suspend`, which ends a replay when no frame is left to return into.
    pub suspend: u32,
    /// Without a fork path there is one kind of capture, and `enter_v3`
    /// saves no frame (`emit_enter`).
    pub forks: bool,
    /// `__stack_base`, when the program checks its shadow stack.
    pub stack_base: Option<u32>,
    /// On-demand output: how a suspended continuation resumes. Its
    /// `local_resume_table` is then the site table, which holds one
    /// generated function per saved call site instead of a resume thunk
    /// per activation.
    pub on_demand: Option<OnDemandIndices>,
}

#[derive(Clone, Copy, Debug)]
pub struct OnDemandIndices {
    /// The node of the saved frame that generated code restores next.
    pub cursor_global: u32,
    /// The address of the provider's map from site to site table slot. Zero in
    /// a new instance, whose site table is empty.
    ///
    /// WHY a global, which no capture saves: the map describes this instance's
    /// table, and a vfork child is another instance in the same memory.
    pub sites_map_global: u32,
    /// The provider function returning the innermost saved node, with every
    /// saved frame's site table slot filled in.
    pub resume_sites: u32,
    /// The provider functions behind `RESTORED` and `LEAVE`.
    pub provider_restored: u32,
    pub provider_leave: u32,
    pub run: u32,
    pub restored: u32,
    pub leave: u32,
    /// `(exnref) -> i32`, the type of the innermost saved frame's site
    /// function: the suspend function it called returns nothing.
    pub run_type: u32,
    pub load_i32: u32,
}

/// A provider placeholder, and the function its body forwards to.
#[derive(Clone, Copy, Debug)]
pub struct Alias {
    source: u32,
    target: u32,
    params: u32,
}

impl Alias {
    pub(super) fn control(source: u32, target: u32, params: u32) -> Self {
        Self { source, target, params }
    }
}

/// What the module declares for continuations.
#[derive(Clone, Copy, Debug)]
pub(super) struct Entities {
    pub kind: u32,
    pub table: u32,
    pub cursor: Option<u32>,
    pub sites_map: Option<u32>,
}

/// Where a fork capture's frames and references go.
#[derive(Clone, Debug)]
pub(super) struct ForkTransport {
    /// Absent entries are the replay imports of on-demand output.
    pub frames: [Option<u32>; 9],
    pub codecs: [u32; 8],
}

impl ForkTransport {
    /// The transport of `indices`, before a helper replaces any of it.
    pub fn of(indices: &NativeRuntimeIndices) -> Self {
        let c = indices.codecs;
        Self {
            frames: [
                Some(indices.frame_reserve),
                Some(indices.frame_commit),
                indices.frame_next,
                indices.frame_peek,
                indices.resume_peek,
                Some(indices.reference_vector_begin),
                Some(indices.reference_vector_append),
                Some(indices.reference_vector_finish),
                Some(indices.reference_vector_get),
            ],
            codecs: [
                c.funcref.encode,
                c.funcref.decode,
                c.externref.encode,
                c.externref.decode,
                c.exnref.encode,
                c.exnref.decode,
                c.anyref.encode,
                c.anyref.decode,
            ],
        }
    }
}

/// Final indices of the provider's transport and, in a program that can
/// fork, of the fork transport `kind_global` selects instead.
#[derive(Clone, Debug)]
pub struct CombinedRuntime {
    pub indices: CombinedIndices,
    pub(super) fork: Option<ForkTransport>,
    pub(super) local: [u32; 9],
    pub(super) local_codecs: [u32; 8],
    pub(super) reserve_library: u32,
    pub(super) unwind_tag: u32,
    pub(super) stack_pointer: u32,
    pub(super) memory: u32,
    pub(super) aliases: Vec<Alias>,
}

impl CombinedRuntime {
    pub(super) fn plan_types(
        add_type: &mut dyn FnMut(&[ValType], &[ValType]) -> Result<u32>,
        pointer: ValType,
        on_demand: bool,
    ) -> Result<Vec<u32>> {
        let pp = add_type(&[pointer], &[pointer])?;
        let pv = add_type(&[pointer], &[])?;
        let vv = add_type(&[], &[])?;
        let ii = add_type(&[ValType::I32], &[ValType::I32])?;
        let iiv = add_type(&[ValType::I32, ValType::I32], &[])?;
        let iii = add_type(&[ValType::I32, ValType::I32], &[ValType::I32])?;
        let mut functions = vec![pv, vv, pv, vv, pp, pv, pp, pp, ii, ii, iiv, ii, iii];
        for ty in REFERENCE_TYPES {
            functions.push(add_type(&[ValType::Ref(ty)], &[ValType::I32])?);
            functions.push(add_type(&[ValType::I32], &[ValType::Ref(ty)])?);
        }
        if on_demand {
            functions.push(ii);
            functions.push(add_type(&[], &[ValType::I32])?);
            functions.push(add_type(&[ValType::I32], &[])?);
            functions.push(vv);
            functions.push(add_type(&[], &[ValType::I32])?);
            functions.push(iii);
        }
        debug_assert_eq!(functions.len() as u32, helpers(on_demand));
        Ok(functions)
    }

    /// The capture-kind global and the local resume table of
    /// `resume_slots`, or on demand (`None`) the site table and its state.
    pub(super) fn declare(
        module: &mut ModuleDeclarationBuilder<'_, '_>,
        resume_slots: Option<u32>,
    ) -> Result<Entities> {
        let mut global = || {
            module.global(
                GlobalType {
                    val_type: ValType::I32,
                    mutable: true,
                    shared: false,
                },
                ConstExpr::i32_const(0),
            )
        };
        const { assert!(KIND_FORK == 0) };
        let kind = global()?;
        let on_demand = resume_slots.is_none();
        let cursor = on_demand.then(&mut global).transpose()?;
        let sites_map = on_demand.then(&mut global).transpose()?;
        // Slot zero of the site table belongs to generated code that
        // resumes a dispatcher frame; the host appends the others.
        let table = module.table(
            TableType {
                element_type: RefType::FUNCREF,
                minimum: u64::from(resume_slots.unwrap_or(1)),
                maximum: resume_slots.map(u64::from),
                table64: false,
                shared: false,
            },
            None,
        )?;
        if on_demand {
            module.export(
                wasm_posix_program_abi::program_extensions::fork_resume_v1::CONTINUATION_SITES_TABLE,
                wasm_encoder::ExportKind::Table,
                table,
            )?;
        }
        Ok(Entities { kind, table, cursor, sites_map })
    }

    /// The function a provider placeholder stands for, and its arity.
    pub fn alias(&self, function: u32) -> Option<(u32, u32)> {
        self.aliases
            .iter()
            .find(|alias| alias.source == function)
            .map(|alias| (alias.target, alias.params))
    }

    /// A placeholder body that forwards its parameters to `target`.
    pub fn emit_alias(target: u32, params: u32) -> Function {
        let mut function = Function::new([]);
        for i in 0..params {
            function.instruction(&Instruction::LocalGet(i));
        }
        function.instruction(&Instruction::Call(target));
        function.instruction(&Instruction::End);
        function
    }

    /// The helper at `ordinal`, below `HELPERS`.
    pub(super) fn emit(&self, ordinal: u32, state_global: u32, buf_global: u32) -> Function {
        use Instruction::*;
        let kind = self.indices.kind_global;
        let mut f;
        match ordinal {
            RUN_SITE => {
                f = Function::new([(1, ValType::EXNREF)]);
                let on_demand = self.indices.on_demand.expect("on-demand helper");
                f.instruction(&Block(BlockType::Result(ValType::EXNREF)));
                f.instruction(&TryTable(
                    BlockType::Empty,
                    std::borrow::Cow::Owned(vec![Handler::OneRef {
                        tag: self.unwind_tag,
                        label: 0,
                    }]),
                ));
                // The call the function continues did not throw.
                f.instruction(&RefNull(RefType::EXNREF.heap_type));
                f.instruction(&LocalGet(0));
                f.instruction(&CallIndirect {
                    type_index: on_demand.run_type,
                    table_index: self.indices.local_resume_table,
                });
                f.instruction(&Return);
                f.instruction(&End);
                f.instruction(&Unreachable);
                f.instruction(&End);
                end_local_capture(&self.indices, 1, &mut f);
            }
            SITES_MAP | SET_SITES_MAP => {
                f = Function::new([]);
                let map = self.indices.on_demand.expect("on-demand helper").sites_map_global;
                if ordinal == SITES_MAP {
                    f.instruction(&GlobalGet(map));
                } else {
                    f.instruction(&LocalGet(0));
                    f.instruction(&GlobalSet(map));
                }
            }
            RESTORED => {
                f = Function::new([]);
                let on_demand = self.indices.on_demand.expect("on-demand helper");
                f.instruction(&I32Const(KIND_FORK));
                f.instruction(&GlobalSet(kind));
                f.instruction(&Call(on_demand.provider_restored));
            }
            LEAVE => {
                f = Function::new([]);
                let on_demand = self.indices.on_demand.expect("on-demand helper");
                f.instruction(&Call(on_demand.provider_leave));
                emit_next_slot(kind, &on_demand, &mut f);
            }
            RESERVE_LIBRARY => {
                // Only a side module in a local capture calls it.
                let result = Some(ValType::I32);
                f = mux(kind, state_global, 2, result, self.reserve_library, None);
            }
            LOCAL_REWIND_BEGIN if self.indices.on_demand.is_some() => {
                // Generated code restores the frames, so nothing rewinds:
                // only the stack pointer moves, to where the provider can
                // run below the saved frames.
                f = Function::new([]);
                f.instruction(&LocalGet(0));
                f.instruction(&I32Load(wasm_encoder::MemArg {
                    offset: 8,
                    align: 2,
                    memory_index: self.memory,
                }));
                f.instruction(&GlobalSet(self.stack_pointer));
            }
            LOCAL_UNWIND_BEGIN | LOCAL_REWIND_BEGIN => {
                f = Function::new([]);
                let unwind = ordinal == LOCAL_UNWIND_BEGIN;
                f.instruction(&I32Const(if unwind {
                    crate::runtime::STATE_UNWINDING
                } else {
                    crate::runtime::STATE_REWINDING
                }));
                f.instruction(&GlobalSet(state_global));
                f.instruction(&I32Const(KIND_LOCAL));
                f.instruction(&GlobalSet(kind));
                f.instruction(&LocalGet(0));
                f.instruction(&GlobalSet(buf_global));
                // The SDK provider's `CapturePrefix`: the active
                // frame pointer at offset 0 and the saved stack pointer at
                // offset 8 (sdk/kandelo/continuation/src/lib.rs).
                let arg = |offset| wasm_encoder::MemArg {
                    offset,
                    align: 2,
                    memory_index: self.memory,
                };
                if unwind {
                    f.instruction(&LocalGet(0));
                    f.instruction(&LocalGet(0));
                    f.instruction(&I32Const(self.indices.local_frames_start as i32));
                    f.instruction(&I32Add);
                    f.instruction(&I32Store(arg(0)));
                    f.instruction(&LocalGet(0));
                    f.instruction(&GlobalGet(self.stack_pointer));
                    f.instruction(&I32Store(arg(8)));
                } else {
                    f.instruction(&LocalGet(0));
                    f.instruction(&I32Load(arg(8)));
                    f.instruction(&GlobalSet(self.stack_pointer));
                }
            }
            LOCAL_UNWIND_END | LOCAL_REWIND_END => {
                f = Function::new([]);
                f.instruction(&I32Const(0));
                f.instruction(&GlobalSet(buf_global));
                f.instruction(&I32Const(crate::runtime::STATE_NORMAL));
                f.instruction(&GlobalSet(state_global));
                f.instruction(&I32Const(KIND_FORK));
                f.instruction(&GlobalSet(kind));
            }
            o if (TRANSPORT..CODECS).contains(&o) => {
                let i = (o - TRANSPORT) as usize;
                // reserve, commit, next, peek, resume_peek, begin, append, finish, get
                let (params, result): (u32, Option<ValType>) = match i {
                    0 | 2 | 3 => (1, Some(ValType::I32)),
                    1 => (1, None),
                    4 | 5 | 7 => (1, Some(ValType::I32)),
                    6 => (2, None),
                    8 => (2, Some(ValType::I32)),
                    _ => unreachable!(),
                };
                let fork = self.fork.as_ref().map(|fork| fork.frames[i]);
                f = mux(kind, state_global, params, result, self.local[i], fork);
            }
            o if (CODECS..RUN_SITE).contains(&o) => {
                let i = (o - CODECS) as usize;
                let ty = REFERENCE_TYPES[i / 2];
                let result = if i % 2 == 0 {
                    ValType::I32
                } else {
                    ValType::Ref(ty)
                };
                let fork = self.fork.as_ref().map(|fork| Some(fork.codecs[i]));
                f = mux(kind, state_global, 1, Some(result), self.local_codecs[i], fork);
            }
            _ => unreachable!("unknown combined runtime helper"),
        }
        f.instruction(&End);
        f
    }
}

/// Call the provider's `local` function, or `fork`'s in a fork capture. A
/// program that cannot fork has no `fork`, and on-demand output that can has
/// none for a frame reader.
fn mux(
    kind: u32,
    state: u32,
    params: u32,
    result: Option<ValType>,
    local: u32,
    fork: Option<Option<u32>>,
) -> Function {
    use Instruction::*;
    let mut f = Function::new([(1, ValType::I32)]);
    let Some(fork) = fork else {
        for i in 0..params {
            f.instruction(&LocalGet(i));
        }
        call_normal(&mut f, state, params, local);
        return f;
    };
    f.instruction(&GlobalGet(kind));
    f.instruction(&If(result.map_or(BlockType::Empty, BlockType::Result)));
    let arguments = |f: &mut Function| {
        for i in 0..params {
            f.instruction(&LocalGet(i));
        }
    };
    arguments(&mut f);
    call_normal(&mut f, state, params, local);
    f.instruction(&Else);
    if let Some(fork) = fork {
        arguments(&mut f);
        f.instruction(&Call(fork));
    } else {
        // On-demand output imports no frame reader, and nothing calls one.
        f.instruction(&Unreachable);
    }
    f.instruction(&End);
    f
}

/// Call guest code (the provider or a pre-lowered codec) with the shared
/// state global reset to NORMAL. That code may itself be a fork activation,
/// and must not see the local capture's unwind or rewind state.
fn call_normal(f: &mut Function, state: u32, saved: u32, target: u32) {
    use Instruction::*;
    f.instruction(&GlobalGet(state));
    f.instruction(&LocalSet(saved));
    f.instruction(&I32Const(crate::runtime::STATE_NORMAL));
    f.instruction(&GlobalSet(state));
    f.instruction(&Call(target));
    f.instruction(&LocalGet(saved));
    f.instruction(&GlobalSet(state));
}

/// Emit `call_indirect` through the resume table that matches the current
/// capture kind. `resume_signature` is `[] -> results`.
pub fn emit_resume_call(
    runtime: &NativeRuntimeIndices,
    resume_signature: u32,
    slot_local: u32,
    output: &mut Function,
) {
    use Instruction::*;
    let Some(combined) = runtime.combined else {
        output.instruction(&LocalGet(slot_local));
        output.instruction(&CallIndirect {
            type_index: resume_signature,
            table_index: runtime.resume_table,
        });
        return;
    };
    output.instruction(&GlobalGet(combined.kind_global));
    output.instruction(&If(BlockType::FunctionType(resume_signature)));
    output.instruction(&LocalGet(slot_local));
    output.instruction(&CallIndirect {
        type_index: resume_signature,
        table_index: combined.local_resume_table,
    });
    output.instruction(&Else);
    output.instruction(&LocalGet(slot_local));
    output.instruction(&CallIndirect {
        type_index: resume_signature,
        table_index: runtime.resume_table,
    });
    output.instruction(&End);
}

/// `enter_v3(record, entry, argument, resume)` in a program that cannot fork.
///
/// WHY a body of its own: nothing saves the dispatcher's frame there, so this
/// function needs none either. It calls the entry where a local capture
/// stops, and the entry's frame is the outermost one a suspend saves. In a
/// program that can fork, `enter_v3` is an ordinary activation instead, and
/// each suspend saves its frame too.
///
/// `entry_type` and `function_table` are those of the pre-lowered body's one
/// indirect call; `nullary` is `() -> ()`, the type of the entry's resume.
pub fn emit_enter(
    runtime: &NativeRuntimeIndices,
    entry_type: u32,
    function_table: u32,
    nullary: u32,
) -> Function {
    use Instruction::*;
    const SLOT: u32 = 4;
    const EXCEPTION: u32 = 5;
    let combined = runtime.combined.expect("continuation runtime");
    let mut output = Function::new_with_locals_types([ValType::I32, ValType::EXNREF]);
    if combined.on_demand.is_some() {
        emit_on_demand_resume(&combined, &mut output);
    }
    output.instruction(&Block(BlockType::Result(ValType::EXNREF)));
    output.instruction(&TryTable(
        BlockType::Empty,
        std::borrow::Cow::Owned(vec![Handler::OneRef {
            tag: runtime.unwind_tag,
            label: 0,
        }]),
    ));
    if let Some(resume_peek) = runtime.resume_peek {
        output.instruction(&LocalGet(3)); // resume
        output.instruction(&If(BlockType::Empty));
        output.instruction(&LocalGet(0)); // record
        output.instruction(&Call(combined.local_rewind_begin));
        output.instruction(&I32Const(nullary as i32));
        output.instruction(&Call(resume_peek));
        output.instruction(&LocalTee(SLOT));
        output.instruction(&I32Eqz);
        output.instruction(&If(BlockType::Empty));
        // The entry can suspend in a tail call, which leaves no frame: what
        // is left of the continuation is the suspend's return.
        output.instruction(&Call(combined.suspend));
        output.instruction(&I32Const(0));
        output.instruction(&Return);
        output.instruction(&End);
        output.instruction(&LocalGet(SLOT));
        output.instruction(&CallIndirect {
            type_index: nullary,
            table_index: combined.local_resume_table,
        });
        output.instruction(&Else);
    }
    output.instruction(&LocalGet(2));
    output.instruction(&LocalGet(1));
    output.instruction(&CallIndirect {
        type_index: entry_type,
        table_index: function_table,
    });
    if runtime.resume_peek.is_some() {
        output.instruction(&End);
    }
    output.instruction(&I32Const(0));
    output.instruction(&Return);
    output.instruction(&End); // try_table
    output.instruction(&Unreachable);
    output.instruction(&End); // caught
    end_local_capture(&combined, EXCEPTION, &mut output);
    output.instruction(&End);
    output
}

/// With a node on the operand stack: point the cursor at it and leave its site
/// table slot, or zero for a null node, which no site has.
fn emit_next_slot(kind: u32, on_demand: &OnDemandIndices, output: &mut Function) {
    use Instruction::*;
    output.instruction(&GlobalSet(on_demand.cursor_global));
    output.instruction(&GlobalGet(on_demand.cursor_global));
    output.instruction(&If(BlockType::Result(ValType::I32)));
    // Restoring a frame reads its references from the provider.
    output.instruction(&I32Const(KIND_LOCAL));
    output.instruction(&GlobalSet(kind));
    output.instruction(&GlobalGet(on_demand.cursor_global));
    const { assert!(wasm_posix_program_abi::abi::WPK_FORK_RESUME_NODE_SLOT_OFFSET == 0) };
    output.instruction(&Call(on_demand.load_i32));
    output.instruction(&Else);
    output.instruction(&I32Const(0));
    output.instruction(&End);
}

/// On demand, resume the record in local 0 if local 3 asks for it, and return
/// what the dispatcher gets. Uses local 4.
fn emit_on_demand_resume(combined: &CombinedIndices, output: &mut Function) {
    use Instruction::*;
    const SLOT: u32 = 4;
    let on_demand = combined.on_demand.expect("on-demand continuations");
    output.instruction(&LocalGet(3)); // resume
    output.instruction(&If(BlockType::Empty));
    output.instruction(&LocalGet(0)); // record
    output.instruction(&Call(combined.local_rewind_begin));
    output.instruction(&Call(on_demand.resume_sites));
    emit_next_slot(combined.kind_global, &on_demand, output);
    output.instruction(&LocalTee(SLOT));
    output.instruction(&I32Eqz);
    output.instruction(&If(BlockType::Empty));
    // The entry suspended in a tail call, so nothing is left to run.
    output.instruction(&I32Const(0));
    output.instruction(&Return);
    output.instruction(&End);
    output.instruction(&LocalGet(SLOT));
    output.instruction(&Call(on_demand.run));
    output.instruction(&Return);
    output.instruction(&End);
}

/// The transport for `dispatch_v2 -> enter_v3` in a program that can fork.
///
/// Rewinds (fork, abort or sink replay) re-enter the saved frames below as
/// any transport does. A fresh `resume` starts a local replay first. The
/// private unwind tag stops here for a local capture and continues for a
/// fork capture.
pub fn emit_enter_transport(
    runtime: &NativeRuntimeIndices,
    helper_signature: u32,
    resume_signature: u32,
    slot_local: u32,
    output: &mut Function,
) {
    use Instruction::*;
    let combined = runtime.combined.expect("combined runtime");
    let exception = slot_local + 1;
    if combined.on_demand.is_some() {
        debug_assert_eq!(slot_local, 4);
        emit_on_demand_resume(&combined, output);
    }
    // Labels: 0 caught(exnref) / 1 done(i32)
    output.instruction(&Block(BlockType::Result(ValType::EXNREF)));
    output.instruction(&Block(BlockType::Result(ValType::I32)));
    output.instruction(&TryTable(
        BlockType::Result(ValType::I32),
        std::borrow::Cow::Owned(vec![Handler::OneRef {
            tag: runtime.unwind_tag,
            label: 1,
        }]),
    ));
    if combined.on_demand.is_none() {
        output.instruction(&LocalGet(3)); // resume
        output.instruction(&If(BlockType::Empty));
        // WHY: only a fresh resume starts a local replay. While a fork, abort or
        // sink replay rewinds through this transport, `resume` still holds the
        // value of the enter that was running when the process forked.
        output.instruction(&GlobalGet(runtime.state_global));
        output.instruction(&I32Eqz);
        output.instruction(&If(BlockType::Empty));
        output.instruction(&LocalGet(0)); // record
        output.instruction(&Call(combined.local_rewind_begin));
        output.instruction(&End);
        output.instruction(&End);
        output.instruction(&GlobalGet(runtime.state_global));
        output.instruction(&I32Const(crate::runtime::STATE_REWINDING));
        output.instruction(&I32GeU);
        output.instruction(&If(BlockType::Empty));
        output.instruction(&I32Const(helper_signature as i32));
        output.instruction(&Call(
            runtime
                .resume_peek
                .expect("combined continuations always plan the replay peek"),
        ));
        output.instruction(&LocalTee(slot_local));
        output.instruction(&If(BlockType::Empty));
        emit_resume_call(runtime, resume_signature, slot_local, output);
        output.instruction(&Br(3)); // out of if/if/try_table to `done`
        output.instruction(&End);
        output.instruction(&End);
    }
    for argument in 0..4 {
        output.instruction(&LocalGet(argument));
    }
    output.instruction(&Call(combined.enter));
    output.instruction(&GlobalGet(runtime.state_global));
    output.instruction(&I32Const(crate::runtime::STATE_UNWINDING));
    output.instruction(&I32Eq);
    output.instruction(&If(BlockType::Empty));
    output.instruction(&Throw(runtime.unwind_tag));
    output.instruction(&End);
    output.instruction(&End); // try_table
    output.instruction(&End); // done
    output.instruction(&Return);
    output.instruction(&End); // caught
    end_local_capture(&combined, exception, output);
    output.instruction(&End);
}

/// With the caught unwind on the operand stack: a local capture stops here
/// and the function returns 1, and a fork capture continues.
fn end_local_capture(combined: &CombinedIndices, exception: u32, output: &mut Function) {
    use Instruction::*;
    output.instruction(&LocalSet(exception));
    if !combined.forks {
        output.instruction(&Call(combined.local_unwind_end));
        output.instruction(&I32Const(1));
        return;
    }
    output.instruction(&GlobalGet(combined.kind_global));
    output.instruction(&If(BlockType::Empty));
    output.instruction(&Call(combined.local_unwind_end));
    output.instruction(&I32Const(1));
    output.instruction(&Return);
    output.instruction(&End);
    // WHY: the fork capture goes on to frames on another stack, and saving one
    // can assign its own stack pointer (a frame's scratch region), which the
    // stack check would refuse against the continuation's window. A zero base
    // is no window. The controls that began the capture saved the window, and
    // the ones that rewind it restore it with the other globals.
    if let Some(stack_base) = combined.stack_base {
        output.instruction(&I32Const(0));
        output.instruction(&GlobalSet(stack_base));
    }
    output.instruction(&LocalGet(exception));
    output.instruction(&ThrowRef);
}
