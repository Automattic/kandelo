//! Native linked-runtime planning and serial control-body generation.
//!
//! This adds the ABI's state controls and scalar snapshot prefix. It does not
//! rewrite activations, capture reference/module state or mark a fork artifact.

use anyhow::{Context, Result, ensure};
use wasm_encoder::{
    ConstExpr, EntityType, ExportKind, FuncType, Function, GlobalType, Instruction, MemArg,
    RefType, TableType, TagKind, TagType, ValType,
    reencode::{Error, Reencode},
};
use wasmparser::{Parser, Payload, TypeRef};

use super::{
    FrozenDeclarations, FrozenImports, FrozenModuleDeclarations, FunctionAdapter,
    FunctionTransform, ImportIndexError, ModuleDeclarationBuilder, PlannedImport, Scan,
};
use crate::runtime::{
    ABORT_SELECTOR_SIZE, STATE_ABORT_UNWINDING, STATE_NORMAL, STATE_REWINDING, STATE_UNWINDING,
    names,
};

#[derive(Clone, Copy, Debug)]
pub struct CodecPair {
    pub encode: u32,
    pub decode: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct NativeReferenceCodecs {
    pub funcref: CodecPair,
    pub externref: CodecPair,
    pub exnref: CodecPair,
    pub anyref: CodecPair,
}

/// Overrides already name final output helpers. Their declaration and typed
/// implementation belong to module-state/recipe planning, not runtime emit.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeCodecOverrides {
    pub funcref: Option<CodecPair>,
    pub externref: Option<CodecPair>,
    pub exnref: Option<CodecPair>,
    pub anyref: Option<CodecPair>,
    pub cleanup: Option<u32>,
}

/// Other passes may declare their import types/imports before this runtime.
/// Types start after original source types and already use output identities.
#[derive(Debug, Default)]
pub struct RuntimeInputs {
    pub types: Vec<FuncType>,
    pub imports: Vec<PlannedImport>,
    /// Original function imports replaced by reserved local helper ordinals.
    /// Adapter declarations/bodies belong to their owning transform.
    pub function_adapters: Vec<FunctionAdapter>,
    /// A process-memory import reserved by module-state planning when the
    /// original module has no memory. This is an import ordinal, not an index.
    pub staging_memory: Option<u32>,
    pub codecs: NativeCodecOverrides,
    /// Provider functions reserved after the source functions, relative to
    /// `imports.helper_function_base()`. Runtime controls occupy ordinals 0..7;
    /// later catalogs may reserve their helpers before imports are frozen.
    /// This avoids a declaration cycle and unused placeholder codec imports.
    pub helper_codecs: NativeCodecOverrides,
    /// Fork transport plus guest-local continuations, selected
    /// at run time by a capture-kind global.
    pub combined: Option<super::combined::CombinedInputs>,
    /// On-demand resume: frame storage comes from `kandelo.fork-resume.v1`
    /// and the replay imports are not planned.
    pub on_demand: bool,
    /// A side module whose frames the program's continuations may save too
    /// (`library.rs`).
    pub library: bool,
    /// The program has no fork path, so only the continuations of `combined`
    /// save frames: no fork import, control or codec is planned, and the
    /// unwind tag is the module's own.
    pub continuations_alone: bool,
}

#[derive(Clone, Copy)]
enum CodecLocation {
    Final(CodecPair),
    Helper(CodecPair),
    Import(CodecPair),
}

#[derive(Clone, Copy, Debug)]
pub struct NativeRuntimeIndices {
    pub state_global: u32,
    pub buf_global: u32,
    pub call_index_global: u32,
    pub frame_global: u32,
    pub frame_reserve: u32,
    pub frame_commit: u32,
    /// The replay imports. On-demand output has none: generated code
    /// resumes its frames, so nothing in the program reads them back.
    pub frame_next: Option<u32>,
    pub frame_peek: Option<u32>,
    pub resume_peek: Option<u32>,
    /// On-demand output: `kandelo.fork-resume.v1`'s in-place resume import,
    /// and the global `frame_select` sets when frame storage has run out
    /// (bit 0 of the reserved payload), so the frame resumes in place
    /// after saving. The resume table is then the exported in-place table.
    pub resume_in_place: Option<u32>,
    pub in_place_global: Option<u32>,
    pub resume_table: u32,
    pub unwind_tag: u32,
    pub reference_vector_begin: u32,
    pub reference_vector_append: u32,
    pub reference_vector_finish: u32,
    pub reference_vector_get: u32,
    pub codecs: NativeReferenceCodecs,
    pub combined: Option<super::combined::CombinedIndices>,
    /// A side module's imports of the program's continuations.
    pub library: Option<super::library::LibraryIndices>,
}

impl NativeRuntimeIndices {
    /// The global that is non-zero while a guest-local continuation's frames
    /// are saved or read, and not a fork's.
    pub fn local_kind(&self) -> Option<u32> {
        self.combined
            .map(|combined| combined.kind_global)
            .or(self.library.map(|library| library.kind_global))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SavedScalar {
    pub global: u32,
    pub ty: ValType,
    pub offset: u32,
}

pub struct NativeRuntime {
    imports: FrozenImports,
    functions: FrozenDeclarations,
    module: FrozenModuleDeclarations,
    indices: NativeRuntimeIndices,
    saved: Vec<SavedScalar>,
    pointer: ValType,
    memory: Option<u32>,
    frames_start: u32,
    fixed_prefix: u32,
    cleanup: Option<u32>,
    combined: Option<super::combined::CombinedRuntime>,
    library: Option<super::library::LibraryRuntime>,
    /// On-demand output: the final indices of the memory accessors.
    accessors: Option<[u32; RESUME_ACCESSORS as usize]>,
    /// How many fork controls come before the other helpers.
    controls: u32,
}

/// How many helpers the runtime declares: the controls, then those of the
/// SDK's guest-local continuations or a side module's part in them, then
/// on-demand output's accessors.
pub fn helper_count(combined: bool, library: bool, on_demand: bool) -> u32 {
    let mut count = CONTROLS;
    if combined {
        count += super::combined::helpers(on_demand);
    }
    if library {
        count += super::library::HELPERS;
    }
    if on_demand {
        count += RESUME_ACCESSORS;
    }
    count
}

/// The public runtime controls, the first helper ordinals.
pub const CONTROLS: u32 = 7;
/// Memory accessors after the other helpers in on-demand output. Generated
/// resume code calls them instead of addressing program memory itself, so
/// a later rewrite of the program's accesses (shared-memory translation)
/// rewrites them too.
pub const RESUME_ACCESSORS: u32 = wasm_posix_program_abi::abi::WPK_FORK_RESUME_MAP_ACCESSORS as u32;

/// An index nothing may use. One that escapes fails validation.
const UNPLANNED: u32 = u32::MAX;

fn add_type(
    types: &mut Vec<FuncType>,
    base: u32,
    params: &[ValType],
    results: &[ValType],
    budget: usize,
) -> Result<u32> {
    if let Some(i) = types
        .iter()
        .position(|ty| ty.params() == params && ty.results() == results)
    {
        return base
            .checked_add(u32::try_from(i)?)
            .context("runtime type index overflow");
    }
    ensure!(
        types.len() < budget / 128,
        "runtime types exceed metadata budget"
    );
    let index = base
        .checked_add(u32::try_from(types.len())?)
        .context("runtime type index overflow")?;
    types.push(FuncType::new(
        params.iter().copied(),
        results.iter().copied(),
    ));
    Ok(index)
}
fn add_import(
    imports: &mut Vec<PlannedImport>,
    module: &str,
    name: &str,
    ty: EntityType,
    budget: usize,
) -> Result<u32> {
    ensure!(
        imports.len() < budget / 128,
        "runtime imports exceed metadata budget"
    );
    let ordinal = u32::try_from(imports.len())?;
    imports.push(PlannedImport {
        module: module.into(),
        name: name.into(),
        ty,
    });
    Ok(ordinal)
}

impl NativeRuntime {
    pub fn plan(scan: &Scan<'_>, mut inputs: RuntimeInputs, budget: usize) -> Result<Self> {
        let types = scan.types.as_ref();
        let process_memory = inputs.process_memory_binding(scan)?;
        let pointer = process_memory.map_or(ValType::I32, |memory| memory.pointer);
        let width = if pointer == ValType::I64 { 8 } else { 4 };
        ensure!(
            types.global_count() as usize <= budget / 128,
            "runtime scalar catalog exceeds metadata budget"
        );
        let base = types.core_type_count_in_module();
        // Validate caller-owned type/import metadata before adding or copying it.
        FrozenDeclarations::validate_parts(&inputs.types, &[], budget)?;
        let pp = add_type(&mut inputs.types, base, &[pointer], &[pointer], budget)?;
        let pv = add_type(&mut inputs.types, base, &[pointer], &[], budget)?;
        let ii = add_type(
            &mut inputs.types,
            base,
            &[ValType::I32],
            &[ValType::I32],
            budget,
        )?;
        let iiv = add_type(
            &mut inputs.types,
            base,
            &[ValType::I32, ValType::I32],
            &[],
            budget,
        )?;
        let iii = add_type(
            &mut inputs.types,
            base,
            &[ValType::I32, ValType::I32],
            &[ValType::I32],
            budget,
        )?;
        let vv = add_type(&mut inputs.types, base, &[], &[], budget)?;
        let sites_type = (inputs.on_demand && inputs.combined.is_some())
            .then(|| {
                let params = [ValType::I32, pointer, ValType::I32];
                add_type(&mut inputs.types, base, &params, &[ValType::I32], budget)
            })
            .transpose()?;
        let vi = add_type(&mut inputs.types, base, &[], &[ValType::I32], budget)?;
        // The type of a saved frame's site function when its call returns
        // nothing (`crates/fork-resume/src/peel.rs`, `Shape::Saved`).
        let run_type = add_type(&mut inputs.types, base, &[ValType::EXNREF], &[ValType::I32], budget)?;
        let module = wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_MODULE;
        let on_demand = inputs.on_demand;
        let forks = !inputs.continuations_alone;
        ensure!(
            forks || inputs.combined.is_some(),
            "a runtime without fork needs guest-local continuations"
        );
        ensure!(
            !inputs.library
                || on_demand
                    && forks
                    && inputs.combined.is_none()
                    && pointer == ValType::I32
                    && process_memory.is_some(),
            "only an on-demand wasm32 side module joins the program's continuations"
        );
        // WHY: an on-demand program declares `kandelo.fork-resume.v1` through
        // the frame storage it calls. Its frames are resumed by generated
        // code, never read back through the replay imports.
        let (storage, reserve_name, commit_name) = if on_demand {
            use wasm_posix_program_abi::program_extensions::fork_resume_v1 as v1;
            (v1::MODULE, v1::FRAME_RESERVE, v1::FRAME_COMMIT)
        } else {
            (module, names::IMPORT_FRAME_RESERVE, names::IMPORT_FRAME_COMMIT)
        };
        let mut function = |module, name, ty| {
            add_import(
                &mut inputs.imports,
                module,
                name,
                EntityType::Function(ty),
                budget,
            )
        };
        let mut fork_function = |module, name, ty| -> Result<Option<u32>> {
            forks.then(|| function(module, name, ty)).transpose()
        };
        let reserve = fork_function(storage, reserve_name, pp)?;
        let commit = fork_function(storage, commit_name, pv)?;
        let in_place = (on_demand && forks)
            .then(|| {
                use wasm_posix_program_abi::program_extensions::fork_resume_v1 as v1;
                function(v1::MODULE, v1::RESUME_IN_PLACE, vv)
            })
            .transpose()?;
        // The map which `crate::resume_map` appends has the newer layout.
        if on_demand {
            use wasm_posix_program_abi::program_extensions::resume_map_v1 as map;
            function(map::MODULE, map::DECLARATION, vv)?;
            use wasm_posix_program_abi::program_extensions::fork_functions_v1 as functions;
            function(functions::MODULE, functions::DECLARATION, vv)?;
        }
        // The SDK provider asks the host for the resume code of saved frames.
        // WHY its own extension: `kandelo.fork-resume.v1` requires the fork
        // surface, which a program that cannot fork does not have.
        let continuation_sites = sites_type
            .map(|ty| {
                use wasm_posix_program_abi::program_extensions::continuation_resume_v3 as resume;
                function(resume::MODULE, resume::SITES, ty)
            })
            .transpose()?;
        let mut replay = |module, name, ty| -> Result<Option<u32>> {
            (!on_demand && forks)
                .then(|| function(module, name, ty))
                .transpose()
        };
        let next = replay(module, names::IMPORT_FRAME_NEXT, pp)?;
        let peek = replay(module, names::IMPORT_FRAME_PEEK, pp)?;
        // WHY: the resume slot indexes this module's own exported table, so
        // the peek comes from the interface that defines that contract rather
        // than the ABI-56 `env` import paired with an imported table.
        let resume_peek = replay(
            names::IMPORT_FORK_TABLES_MODULE,
            names::IMPORT_RESUME_PEEK,
            ii,
        )?;
        let mut fork_function = |module, name, ty| -> Result<Option<u32>> {
            forks.then(|| function(module, name, ty)).transpose()
        };
        let vector_begin = fork_function(module, names::IMPORT_REFERENCE_VECTOR_BEGIN, ii)?;
        let vector_append = fork_function(module, names::IMPORT_REFERENCE_VECTOR_APPEND, iiv)?;
        let vector_finish = fork_function(module, names::IMPORT_REFERENCE_VECTOR_FINISH, ii)?;
        let vector_get = fork_function(module, names::IMPORT_REFERENCE_VECTOR_GET, iii)?;
        let unwind_tag_type = TagType {
            kind: TagKind::Exception,
            func_type_idx: vv,
        };
        let unwind_tag = forks
            .then(|| {
                add_import(
                    &mut inputs.imports,
                    names::IMPORT_UNWIND_TAG_MODULE,
                    names::IMPORT_UNWIND_TAG,
                    EntityType::Tag(unwind_tag_type),
                    budget,
                )
            })
            .transpose()?;
        let mut codecs = [None; 4];
        for (i, reference, encode, decode, override_pair, helper_pair) in [
            (
                0,
                RefType::FUNCREF,
                names::IMPORT_REF_ENCODE_FUNCREF,
                names::IMPORT_REF_DECODE_FUNCREF,
                inputs.codecs.funcref,
                inputs.helper_codecs.funcref,
            ),
            (
                1,
                RefType::EXTERNREF,
                names::IMPORT_REF_ENCODE_EXTERNREF,
                names::IMPORT_REF_DECODE_EXTERNREF,
                inputs.codecs.externref,
                inputs.helper_codecs.externref,
            ),
            (
                2,
                RefType::EXNREF,
                names::IMPORT_REF_ENCODE_EXNREF,
                names::IMPORT_REF_DECODE_EXNREF,
                inputs.codecs.exnref,
                inputs.helper_codecs.exnref,
            ),
            (
                3,
                RefType::ANYREF,
                names::IMPORT_REF_ENCODE_ANYREF,
                names::IMPORT_REF_DECODE_ANYREF,
                inputs.codecs.anyref,
                inputs.helper_codecs.anyref,
            ),
        ] {
            if !forks {
                // The pre-pass added the provider's codecs.
                continue;
            }
            ensure!(
                override_pair.is_none() || helper_pair.is_none(),
                "runtime codec has both final and relative helper overrides"
            );
            if let Some(pair) = override_pair {
                codecs[i] = Some(CodecLocation::Final(pair));
                continue;
            }
            if let Some(pair) = helper_pair {
                codecs[i] = Some(CodecLocation::Helper(pair));
                continue;
            }
            let encode_ty = add_type(
                &mut inputs.types,
                base,
                &[ValType::Ref(reference)],
                &[ValType::I32],
                budget,
            )?;
            let decode_ty = add_type(
                &mut inputs.types,
                base,
                &[ValType::I32],
                &[ValType::Ref(reference)],
                budget,
            )?;
            let encode = add_import(
                &mut inputs.imports,
                names::IMPORT_REFERENCE_CODEC_MODULE,
                encode,
                EntityType::Function(encode_ty),
                budget,
            )?;
            let decode = add_import(
                &mut inputs.imports,
                names::IMPORT_REFERENCE_CODEC_MODULE,
                decode,
                EntityType::Function(decode_ty),
                budget,
            )?;
            codecs[i] = Some(CodecLocation::Import(CodecPair { encode, decode }));
        }
        let library_imports = inputs
            .library
            .then(|| {
                let (types, imports) = (&mut inputs.types, &mut inputs.imports);
                super::library::LibraryImports::plan(
                    &mut |params, results| add_type(types, base, params, results, budget),
                    &mut |module, name, ty| add_import(imports, module, name, ty, budget),
                )
            })
            .transpose()?;
        let mut imports = FrozenImports::with_function_adapters(
            scan,
            inputs.imports,
            inputs.function_adapters,
            budget,
        )?;
        let index = |ordinal| {
            imports
                .index(ordinal)
                .expect("frozen runtime import ordinal")
        };
        let helper = imports.helper_function_base();
        let helper_index = |ordinal: u32| {
            helper
                .checked_add(ordinal)
                .context("runtime provider index overflow")
        };
        let pair = |i: usize| -> Result<CodecPair> {
            Ok(match codecs[i].context("a fork codec is not planned")? {
                CodecLocation::Final(pair) => pair,
                CodecLocation::Helper(pair) => CodecPair {
                    encode: helper_index(pair.encode)?,
                    decode: helper_index(pair.decode)?,
                },
                CodecLocation::Import(p) => CodecPair {
                    encode: index(p.encode),
                    decode: index(p.decode),
                },
            })
        };
        let fork_codecs = forks
            .then(|| -> Result<_> {
                Ok(NativeReferenceCodecs {
                    funcref: pair(0)?,
                    externref: pair(1)?,
                    exnref: pair(2)?,
                    anyref: pair(3)?,
                })
            })
            .transpose()?;
        ensure!(
            inputs.codecs.cleanup.is_none() || inputs.helper_codecs.cleanup.is_none(),
            "runtime cleanup has both final and relative helper overrides"
        );
        let cleanup = inputs.codecs.cleanup.or(inputs
            .helper_codecs
            .cleanup
            .map(helper_index)
            .transpose()?);
        ensure!(
            helper.checked_add(7).is_some(),
            "runtime helper function index overflow"
        );
        let mut runtime_functions = if forks {
            vec![pv, vv, pv, vv, pv, vv, vi]
        } else {
            Vec::new()
        };
        let controls = runtime_functions.len() as u32;
        if inputs.combined.is_some() {
            let mut add = |params: &[ValType], results: &[ValType]| {
                add_type(&mut inputs.types, base, params, results, budget)
            };
            runtime_functions.extend(super::combined::CombinedRuntime::plan_types(
                &mut add, pointer, on_demand,
            )?);
        }
        if inputs.library {
            runtime_functions.extend(super::library::plan_types(&mut |params, results| {
                add_type(&mut inputs.types, base, params, results, budget)
            })?);
        }
        let accessor_base = runtime_functions.len() as u32;
        // The memory accessors generated resume code calls, in the order of
        // `WPK_FORK_RESUME_MAP_SECTION`'s header (load i32, load i64, copy),
        // taking addresses and lengths of the memory's pointer type.
        let accessors = if on_demand {
            let p = pointer;
            let mut add = |params: &[ValType], results: &[ValType]| {
                add_type(&mut inputs.types, base, params, results, budget)
            };
            runtime_functions.extend([
                add(&[p], &[ValType::I32])?,
                add(&[p], &[ValType::I64])?,
                add(&[p, p, p], &[])?,
            ]);
            Some(core::array::from_fn(|k| helper + accessor_base + k as u32))
        } else {
            None
        };
        let functions = FrozenDeclarations::new(inputs.types, runtime_functions, budget)?;
        let mut declarations = ModuleDeclarationBuilder::new(scan, Some(&imports), budget)?;
        let mut global = |ty, zero| {
            declarations.global(
                GlobalType {
                    val_type: ty,
                    mutable: true,
                    shared: false,
                },
                zero,
            )
        };
        let state_global = global(ValType::I32, ConstExpr::i32_const(STATE_NORMAL))?;
        let zero = || {
            if pointer == ValType::I64 {
                ConstExpr::i64_const(0)
            } else {
                ConstExpr::i32_const(0)
            }
        };
        let buf_global = global(pointer, zero())?;
        let call_index_global = global(ValType::I32, ConstExpr::i32_const(0))?;
        let frame_global = global(pointer, zero())?;
        let in_place_global = (on_demand && forks)
            .then(|| global(ValType::I32, ConstExpr::i32_const(0)))
            .transpose()?;
        let combined_entities = inputs
            .combined
            .as_ref()
            .map(|c| {
                super::combined::CombinedRuntime::declare(
                    &mut declarations,
                    (!on_demand).then_some(c.resume_slots),
                )
            })
            .transpose()?;
        for (i, name) in [
            names::EXPORT_UNWIND_BEGIN,
            names::EXPORT_UNWIND_END,
            names::EXPORT_REWIND_BEGIN,
            names::EXPORT_REWIND_END,
            names::EXPORT_ABORT_BEGIN,
            names::EXPORT_ABORT_END,
            names::EXPORT_STATE,
        ]
        .into_iter()
        .take(controls as usize)
        .enumerate()
        {
            declarations.export(name, ExportKind::Func, helper + i as u32)?;
        }
        // The host grows this table and mirrors every activation's resume
        // slots into it, so it has no maximum. It is defined after any source
        // tables, so the program's function table keeps its index.
        let resume_table = if forks {
            declarations.table(
                TableType {
                    element_type: RefType::FUNCREF,
                    minimum: 1,
                    maximum: None,
                    table64: false,
                    shared: false,
                },
                None,
            )?
        } else {
            // Its frames resume through the continuations' own table.
            combined_entities.context("continuations declare a table")?.table
        };
        // On-demand output has no resume peek, so no host slot indexes this
        // table for replay. It holds the in-place resume entry instead, which
        // a frame whose storage ran out calls through it.
        if forks {
            declarations.export(
                if on_demand {
                    wasm_posix_program_abi::program_extensions::fork_resume_v1::IN_PLACE_TABLE
                } else {
                    names::EXPORT_RESUME_TABLE
                },
                ExportKind::Table,
                resume_table,
            )?;
        }
        let imported =
            |ordinal: u32| imports.index(ordinal).context("unfrozen runtime provider");
        let unwind_tag = match unwind_tag {
            Some(import) => imported(import)?,
            None => declarations.tag(unwind_tag_type)?,
        };
        // Without fork these are the provider's transport, set below.
        let forked = |import: Option<u32>| import.map_or(Ok(UNPLANNED), imported);
        let unplanned = CodecPair {
            encode: UNPLANNED,
            decode: UNPLANNED,
        };
        let indices = NativeRuntimeIndices {
            state_global,
            buf_global,
            call_index_global,
            frame_global,
            frame_reserve: forked(reserve)?,
            frame_commit: forked(commit)?,
            frame_next: next.map(imported).transpose()?,
            frame_peek: peek.map(imported).transpose()?,
            resume_peek: resume_peek.map(imported).transpose()?,
            resume_in_place: in_place.map(imported).transpose()?,
            in_place_global,
            resume_table,
            unwind_tag,
            reference_vector_begin: forked(vector_begin)?,
            reference_vector_append: forked(vector_append)?,
            reference_vector_finish: forked(vector_finish)?,
            reference_vector_get: forked(vector_get)?,
            codecs: fork_codecs.unwrap_or(NativeReferenceCodecs {
                funcref: unplanned,
                externref: unplanned,
                exnref: unplanned,
                anyref: unplanned,
            }),
            combined: None,
            library: None,
        };
        let mut indices = indices;
        let mut excluded = std::collections::BTreeSet::new();
        let mut source_global = 0;
        for payload in Parser::new(0).parse_all(scan.input()) {
            if let Payload::ImportSection(section) = payload? {
                for import in section.into_imports() {
                    let import = import?;
                    if matches!(import.ty, TypeRef::Global(_)) {
                        if import.module == "env" && import.name == "__channel_base" {
                            excluded.insert(source_global);
                        }
                        source_global += 1;
                    }
                }
            }
        }
        let map = &mut imports;
        let mut saved = Vec::with_capacity(types.global_count() as usize);
        let mut frames_start = 2 * width;
        for source_global in 0..types.global_count() {
            let ty = types.global_at(source_global);
            if !ty.mutable
                || matches!(ty.content_type, wasmparser::ValType::Ref(_))
                || excluded.contains(&source_global)
            {
                continue;
            }
            let global = map.global_index(source_global)?;
            let ty = map.val_type(ty.content_type)?;
            let bytes = scalar_size(ty);
            saved.push(SavedScalar {
                global,
                ty,
                offset: frames_start,
            });
            frames_start = frames_start
                .checked_add(bytes)
                .context("runtime scalar prefix overflow")?;
        }
        let fixed_prefix = frames_start
            .checked_add(ABORT_SELECTOR_SIZE)
            .context("runtime prefix overflow")?;
        let memory = process_memory
            .map(|memory| memory.resolve(map))
            .transpose()?;
        let combined = if let Some(inputs) = &inputs.combined {
            use super::combined::*;
            let entities = combined_entities.unwrap();
            ensure!(
                pointer == ValType::I32,
                "combined continuations require wasm32"
            );
            let stack_pointer = super::FrameEnvironment::discover(scan, map, budget)?
                .stack_pointer
                .context("combined continuations require a mutable stack pointer")?;
            let source = &inputs.source;
            let first = helper + controls;
            let h = |ordinal: u32| first + ordinal;
            let mut f = |index| -> Result<u32> { Ok(Reencode::function_index(map, index)?) };
            let local = [
                f(source.reserve)?,
                f(source.commit)?,
                f(source.next)?,
                f(source.peek)?,
                f(source.resume_peek)?,
                f(source.vector_begin)?,
                f(source.vector_append)?,
                f(source.vector_finish)?,
                f(source.vector_get)?,
            ];
            let mut local_codecs = [0; 8];
            for (i, &(encode, decode)) in source.codecs.iter().enumerate() {
                local_codecs[2 * i] = f(encode)?;
                local_codecs[2 * i + 1] = f(decode)?;
            }
            let enter = f(source.enter)?;
            let suspend = f(source.suspend)?;
            let reserve_library = f(source.reserve_library)?;
            // Matched against source bodies during emission.
            let mut aliases = vec![
                Alias::control(source.aliases[0], h(LOCAL_UNWIND_BEGIN), 1),
                Alias::control(source.aliases[1], h(LOCAL_UNWIND_END), 0),
                Alias::control(source.aliases[2], h(LOCAL_REWIND_BEGIN), 1),
                Alias::control(source.aliases[3], h(LOCAL_REWIND_END), 0),
            ];
            let fork = fork_codecs.map(|_| ForkTransport::of(&indices));
            indices.frame_reserve = h(TRANSPORT);
            indices.frame_commit = h(TRANSPORT + 1);
            // On-demand output reads no frame back.
            let read = |ordinal: u32| (!on_demand).then(|| h(TRANSPORT + ordinal));
            indices.frame_next = read(2);
            indices.frame_peek = read(3);
            indices.resume_peek = read(4);
            indices.reference_vector_begin = h(TRANSPORT + 5);
            indices.reference_vector_append = h(TRANSPORT + 6);
            indices.reference_vector_finish = h(TRANSPORT + 7);
            indices.reference_vector_get = h(TRANSPORT + 8);
            let pair = |i: u32| CodecPair {
                encode: h(CODECS + 2 * i),
                decode: h(CODECS + 2 * i + 1),
            };
            indices.codecs = NativeReferenceCodecs {
                funcref: pair(0),
                externref: pair(1),
                exnref: pair(2),
                anyref: pair(3),
            };
            let on_demand = if let Some(sites) = continuation_sites {
                let import = map.index(sites).context("unfrozen runtime provider")?;
                aliases.push(Alias::control(source.resolve_sites, import, 3));
                aliases.push(Alias::control(source.sites_map, h(SITES_MAP), 0));
                aliases.push(Alias::control(source.set_sites_map, h(SET_SITES_MAP), 1));
                Some(OnDemandIndices {
                    cursor_global: entities.cursor.context("on-demand continuation cursor")?,
                    sites_map_global: entities.sites_map.context("on-demand continuation state")?,
                    resume_sites: Reencode::function_index(map, source.resume_sites)?,
                    provider_restored: Reencode::function_index(map, source.restored)?,
                    provider_leave: Reencode::function_index(map, source.leave)?,
                    run: h(RUN_SITE),
                    restored: h(RESTORED),
                    leave: h(LEAVE),
                    run_type,
                    load_i32: accessors.context("on-demand accessors")?[0],
                })
            } else {
                None
            };
            let combined_indices = CombinedIndices {
                kind_global: entities.kind,
                local_resume_table: entities.table,
                on_demand,
                local_resume_slots: inputs.resume_slots,
                // The SDK provider's capture prefix: frame pointer, reserved
                // word, saved stack pointer, then the frames.
                local_frames_start: 2 * width + 4,
                enter,
                enter_source: source.enter,
                local_rewind_begin: h(LOCAL_REWIND_BEGIN),
                local_unwind_end: h(LOCAL_UNWIND_END),
                suspend,
                forks,
                stack_base: source
                    .stack_base
                    .map(|global| Reencode::global_index(map, global))
                    .transpose()?,
            };
            indices.combined = Some(combined_indices);
            if source.loads_libraries {
                super::library::export(&mut declarations, &indices, h(RESERVE_LIBRARY))?;
            }
            Some(CombinedRuntime {
                indices: combined_indices,
                fork,
                local,
                local_codecs,
                reserve_library,
                stack_pointer,
                memory: memory.context("combined continuations require linear memory")?,
                unwind_tag: indices.unwind_tag,
                aliases,
            })
        } else {
            None
        };
        let library = library_imports
            .map(|library| -> Result<_> {
                let fork = super::combined::ForkTransport::of(&indices);
                let library = library.freeze(&imports, fork)?;
                library.route(&mut indices, helper + controls);
                Ok(library)
            })
            .transpose()?;
        Ok(Self {
            imports,
            functions,
            module: declarations.freeze(),
            indices,
            saved,
            pointer,
            memory,
            frames_start,
            fixed_prefix,
            cleanup,
            combined,
            library,
            accessors,
            controls,
        })
    }
    /// The memory accessors' final indices, in on-demand output.
    pub fn resume_accessors(&self) -> Option<[u32; RESUME_ACCESSORS as usize]> {
        self.accessors
    }
    /// Indices with the fork transport and codecs, for fork-only helpers
    /// (GC and exception codecs) that must not route through the mux.
    pub fn fork_indices(&self) -> NativeRuntimeIndices {
        let mut indices = self.indices;
        let combined = self.combined.as_ref().and_then(|c| c.fork.as_ref());
        if let Some(fork) = combined.or(self.library.as_ref().map(|library| &library.fork)) {
            let [r, c, n, p, rp, vb, va, vf, vg] = fork.frames;
            let planned = |index: Option<u32>| index.expect("every program plans this import");
            indices.frame_reserve = planned(r);
            indices.frame_commit = planned(c);
            indices.frame_next = n;
            indices.frame_peek = p;
            indices.resume_peek = rp;
            indices.reference_vector_begin = planned(vb);
            indices.reference_vector_append = planned(va);
            indices.reference_vector_finish = planned(vf);
            indices.reference_vector_get = planned(vg);
            let k = fork.codecs;
            let pair = |i: usize| CodecPair {
                encode: k[2 * i],
                decode: k[2 * i + 1],
            };
            indices.codecs = NativeReferenceCodecs {
                funcref: pair(0),
                externref: pair(1),
                exnref: pair(2),
                anyref: pair(3),
            };
            indices.combined = None;
            indices.library = None;
        }
        indices
    }
    pub fn combined(&self) -> Option<&super::combined::CombinedRuntime> {
        self.combined.as_ref()
    }
    pub fn indices(&self) -> NativeRuntimeIndices {
        self.indices
    }
    pub fn imports_plan(&self) -> &FrozenImports {
        &self.imports
    }
    pub fn function_declarations(&self) -> &FrozenDeclarations {
        &self.functions
    }
    pub fn local_declarations(&self) -> &FrozenModuleDeclarations {
        &self.module
    }
    pub fn saved_globals(&self) -> &[SavedScalar] {
        &self.saved
    }
    pub fn pointer_type(&self) -> ValType {
        self.pointer
    }
    pub fn process_memory(&self) -> Option<u32> {
        self.memory
    }
    pub fn frame_environment(
        &mut self,
        scan: &Scan<'_>,
        budget: usize,
    ) -> Result<super::FrameEnvironment> {
        self.imports.validate_source(scan)?;
        let mut environment = super::FrameEnvironment::discover(scan, self, budget)?;
        environment.replays = self.indices.frame_next.is_some();
        if scan.types.as_ref().memory_count() == 0 {
            environment.pointer = self.pointer;
            environment.memory = self.memory;
            // No source memory establishes what a named stack pointer owns.
            // Keep spills in Wasm locals instead of borrowing an address space.
            environment.stack_pointer = None;
        }
        Ok(environment)
    }
    pub fn frames_start_offset(&self) -> u32 {
        self.frames_start
    }
    pub fn fixed_prefix_size(&self) -> u32 {
        self.fixed_prefix
    }
    pub fn emit_control(&self, helper: u32, limit: usize) -> Result<Function> {
        let first = self.functions.function_count() - RESUME_ACCESSORS;
        if self.accessors.is_some() && helper >= first {
            return self.emit_accessor(helper - first);
        }
        if helper >= self.controls {
            let helper = helper - self.controls;
            let f = if let Some(library) =
                self.library.as_ref().filter(|_| helper < super::library::HELPERS)
            {
                library.emit(helper)
            } else {
                let combined = self
                    .combined
                    .as_ref()
                    .filter(|_| helper < super::combined::HELPERS)
                    .context("unknown runtime control helper")?;
                combined.emit(helper, self.indices.state_global, self.indices.buf_global)
            };
            ensure!(
                f.byte_len() <= limit,
                "runtime helper exceeds output budget"
            );
            return Ok(f);
        }
        let mut f = Function::new([]);
        let r = self.indices;
        if let (Some(combined), 0 | 2 | 4) = (&self.combined, helper) {
            f.instruction(&Instruction::I32Const(super::combined::KIND_FORK));
            f.instruction(&Instruction::GlobalSet(combined.indices.kind_global));
        }
        if matches!(helper, 1 | 3 | 5) {
            if let Some(cleanup) = self.cleanup {
                f.instruction(&Instruction::Call(cleanup));
            }
            f.instruction(&ptr_const(self.pointer, 0));
            f.instruction(&Instruction::GlobalSet(r.buf_global));
            f.instruction(&Instruction::I32Const(STATE_NORMAL));
            f.instruction(&Instruction::GlobalSet(r.state_global));
        } else if helper == 6 {
            f.instruction(&Instruction::GlobalGet(r.state_global));
        } else {
            f.instruction(&Instruction::I32Const(match helper {
                0 => STATE_UNWINDING,
                2 => STATE_REWINDING,
                4 => STATE_ABORT_UNWINDING,
                _ => unreachable!(),
            }));
            f.instruction(&Instruction::GlobalSet(r.state_global));
            f.instruction(&Instruction::LocalGet(0));
            f.instruction(&Instruction::GlobalSet(r.buf_global));
            if let Some(memory) = self.memory {
                if helper == 0 {
                    f.instruction(&Instruction::LocalGet(0));
                    f.instruction(&Instruction::LocalGet(0));
                    f.instruction(&ptr_const(self.pointer, i64::from(self.frames_start)));
                    f.instruction(&if self.pointer == ValType::I64 {
                        Instruction::I64Add
                    } else {
                        Instruction::I32Add
                    });
                    f.instruction(&store(
                        self.pointer,
                        MemArg {
                            offset: 0,
                            align: if self.pointer == ValType::I64 { 3 } else { 2 },
                            memory_index: memory,
                        },
                    ));
                }
                for saved in &self.saved {
                    f.instruction(&Instruction::GlobalGet(r.buf_global));
                    let arg = MemArg {
                        offset: u64::from(saved.offset),
                        align: scalar_size(saved.ty).trailing_zeros(),
                        memory_index: memory,
                    };
                    if helper == 0 {
                        f.instruction(&Instruction::GlobalGet(saved.global));
                        f.instruction(&store(saved.ty, arg));
                    } else {
                        f.instruction(&load(saved.ty, arg));
                        f.instruction(&Instruction::GlobalSet(saved.global));
                    }
                    ensure!(
                        f.byte_len() <= limit,
                        "runtime helper exceeds output budget"
                    );
                }
            }
        }
        f.instruction(&Instruction::End);
        ensure!(
            f.byte_len() <= limit,
            "runtime helper exceeds output budget"
        );
        Ok(f)
    }
}

impl NativeRuntime {
    /// Accessor `k` in the resume map's order. Each is the plain access, so
    /// it means what the same access in a source body means.
    fn emit_accessor(&self, k: u32) -> Result<Function> {
        let memory_index = self
            .memory
            .context("on-demand resume needs the program's memory")?;
        let arg = |align| MemArg {
            offset: 0,
            align,
            memory_index,
        };
        let mut f = Function::new([]);
        let params = [1, 1, 3][k as usize];
        for local in 0..params {
            f.instruction(&Instruction::LocalGet(local));
        }
        f.instruction(&match k {
            0 => Instruction::I32Load(arg(2)),
            1 => Instruction::I64Load(arg(3)),
            _ => Instruction::MemoryCopy {
                src_mem: memory_index,
                dst_mem: memory_index,
            },
        });
        f.instruction(&Instruction::End);
        Ok(f)
    }
}

fn scalar_size(ty: ValType) -> u32 {
    match ty {
        ValType::I32 | ValType::F32 => 4,
        ValType::I64 | ValType::F64 => 8,
        ValType::V128 => 16,
        _ => unreachable!("scalar runtime type"),
    }
}
pub(super) fn ptr_const(ty: ValType, value: i64) -> Instruction<'static> {
    if ty == ValType::I64 {
        Instruction::I64Const(value)
    } else {
        Instruction::I32Const(value as i32)
    }
}
pub(super) fn store(ty: ValType, arg: MemArg) -> Instruction<'static> {
    match ty {
        ValType::I32 => Instruction::I32Store(arg),
        ValType::I64 => Instruction::I64Store(arg),
        ValType::F32 => Instruction::F32Store(arg),
        ValType::F64 => Instruction::F64Store(arg),
        ValType::V128 => Instruction::V128Store(arg),
        _ => unreachable!(),
    }
}
pub(super) fn load(ty: ValType, arg: MemArg) -> Instruction<'static> {
    match ty {
        ValType::I32 => Instruction::I32Load(arg),
        ValType::I64 => Instruction::I64Load(arg),
        ValType::F32 => Instruction::F32Load(arg),
        ValType::F64 => Instruction::F64Load(arg),
        ValType::V128 => Instruction::V128Load(arg),
        _ => unreachable!(),
    }
}

impl Reencode for NativeRuntime {
    type Error = ImportIndexError;
    fn function_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.imports.function_index(i)
    }
    fn table_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.imports.table_index(i)
    }
    fn memory_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.imports.memory_index(i)
    }
    fn global_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.imports.global_index(i)
    }
    fn tag_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.imports.tag_index(i)
    }
}
impl FunctionTransform for NativeRuntime {
    fn imports(&self) -> Option<&FrozenImports> {
        Some(&self.imports)
    }
    fn declarations(&self) -> Option<&FrozenDeclarations> {
        Some(&self.functions)
    }
    fn module_declarations(&self) -> Option<&FrozenModuleDeclarations> {
        Some(&self.module)
    }
    fn emit_helper(&mut self, helper: u32, limit: usize) -> Result<Function> {
        self.emit_control(helper, limit)
    }
}
