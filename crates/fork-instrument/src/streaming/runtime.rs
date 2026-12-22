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
    /// Use guest-local providers, private controls, and a stack-only snapshot.
    pub local_frames: Option<LocalFrameTransport>,
    /// Fork transport plus guest-local continuations, selected
    /// at run time by a capture-kind global.
    pub combined: Option<super::combined::CombinedInputs>,
    /// On-demand resume: frame storage comes from `kandelo.fork-resume.v1`
    /// and the replay imports are not planned.
    pub on_demand: bool,
}

/// Source indices for frame providers linked into the instrumented module.
/// Hosts remain responsible for the default process-fork transport.
#[derive(Clone, Copy, Debug)]
pub struct LocalFrameTransport {
    pub reserve: u32,
    pub commit: u32,
    pub next: u32,
    pub peek: u32,
    pub resume_peek: u32,
    pub vector_begin: u32,
    pub vector_append: u32,
    pub vector_finish: u32,
    pub vector_get: u32,
    pub entities: LocalContinuationEntities,
}

#[derive(Clone, Copy, Debug)]
pub enum LocalContinuationEntities {
    Linked { resume_table: u32, unwind_tag: u32 },
    Generated { resume_slots: u32 },
}

#[derive(Clone, Copy)]
enum Provider {
    Import(u32),
    Source(u32),
}

impl Provider {
    fn resolve(
        self,
        imports: &mut FrozenImports,
        remap: impl FnOnce(&mut FrozenImports, u32) -> Result<u32, Error<ImportIndexError>>,
    ) -> Result<u32> {
        match self {
            Self::Import(ordinal) => imports.index(ordinal).context("unfrozen runtime provider"),
            Self::Source(index) => Ok(remap(imports, index)?),
        }
    }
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
    pub unwind_begin: u32,
    pub unwind_end: u32,
    pub rewind_begin: u32,
    pub rewind_end: u32,
    pub abort_begin: u32,
    pub abort_end: u32,
    pub state: u32,
    pub codecs: NativeReferenceCodecs,
    pub combined: Option<super::combined::CombinedIndices>,
    pub sdk_local_only: bool,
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
    /// On-demand output: the final indices of the memory accessors.
    accessors: Option<[u32; RESUME_ACCESSORS as usize]>,
}

/// How many helpers the runtime declares: the controls, then those of the
/// SDK's guest-local continuations, then on-demand output's accessors.
pub fn helper_count(combined: bool, on_demand: bool) -> u32 {
    if on_demand {
        accessor_base(combined) + RESUME_ACCESSORS
    } else if combined {
        super::combined::helpers(false)
    } else {
        CONTROLS
    }
}
/// The first memory accessor's ordinal.
fn accessor_base(combined: bool) -> u32 {
    if combined { super::combined::HELPERS } else { CONTROLS }
}

/// The public runtime controls, the first helper ordinals.
pub const CONTROLS: u32 = 7;
/// Memory accessors after the other helpers in on-demand output. Generated
/// resume code calls them instead of addressing program memory itself, so
/// a later rewrite of the program's accesses (shared-memory translation)
/// rewrites them too.
pub const RESUME_ACCESSORS: u32 = wasm_posix_program_abi::abi::WPK_FORK_RESUME_MAP_ACCESSORS as u32;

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
                let params = [pointer, ValType::I32];
                add_type(&mut inputs.types, base, &params, &[ValType::I32], budget)
            })
            .transpose()?;
        let vi = add_type(&mut inputs.types, base, &[], &[ValType::I32], budget)?;
        let module = wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_MODULE;
        let local = inputs.local_frames;
        let on_demand = inputs.on_demand;
        ensure!(
            !on_demand || local.is_none(),
            "on-demand resume has no local-only continuation transport"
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
        let mut provider = |source, module, name, ty| -> Result<Provider> {
            if let Some(source) = source {
                return Ok(Provider::Source(source));
            }
            Ok(Provider::Import(add_import(
                &mut inputs.imports,
                module,
                name,
                ty,
                budget,
            )?))
        };
        let mut function_in =
            |source, module, name, ty| provider(source, module, name, EntityType::Function(ty));
        let reserve = function_in(local.map(|p| p.reserve), storage, reserve_name, pp)?;
        let commit = function_in(local.map(|p| p.commit), storage, commit_name, pv)?;
        let in_place = on_demand
            .then(|| {
                use wasm_posix_program_abi::program_extensions::fork_resume_v1 as v1;
                function_in(None, v1::MODULE, v1::RESUME_IN_PLACE, vv)
            })
            .transpose()?;
        // The SDK provider asks the host for the resume code of saved frames.
        let continuation_sites = sites_type
            .map(|ty| {
                use wasm_posix_program_abi::program_extensions::fork_resume_v1 as v1;
                function_in(None, v1::MODULE, v1::CONTINUATION_SITES, ty)
            })
            .transpose()?;
        let mut replay = |source, module, name, ty| -> Result<Option<Provider>> {
            (!on_demand)
                .then(|| function_in(source, module, name, ty))
                .transpose()
        };
        let next = replay(local.map(|p| p.next), module, names::IMPORT_FRAME_NEXT, pp)?;
        let peek = replay(local.map(|p| p.peek), module, names::IMPORT_FRAME_PEEK, pp)?;
        // WHY: the resume slot indexes this module's own exported table, so
        // the peek comes from the interface that defines that contract rather
        // than the ABI-56 `env` import paired with an imported table.
        let resume_peek = replay(
            local.map(|p| p.resume_peek),
            names::IMPORT_FORK_TABLES_MODULE,
            names::IMPORT_RESUME_PEEK,
            ii,
        )?;
        let mut function = |source, name, ty| function_in(source, module, name, ty);
        let vector_begin = function(
            local.map(|p| p.vector_begin),
            names::IMPORT_REFERENCE_VECTOR_BEGIN,
            ii,
        )?;
        let vector_append = function(
            local.map(|p| p.vector_append),
            names::IMPORT_REFERENCE_VECTOR_APPEND,
            iiv,
        )?;
        let vector_finish = function(
            local.map(|p| p.vector_finish),
            names::IMPORT_REFERENCE_VECTOR_FINISH,
            ii,
        )?;
        let vector_get = function(
            local.map(|p| p.vector_get),
            names::IMPORT_REFERENCE_VECTOR_GET,
            iii,
        )?;
        let tag_type = TagType {
            kind: TagKind::Exception,
            func_type_idx: vv,
        };
        let table_type = |minimum, maximum| TableType {
            element_type: RefType::FUNCREF,
            minimum,
            maximum,
            table64: false,
            shared: false,
        };
        let linked = match local.map(|p| p.entities) {
            Some(LocalContinuationEntities::Linked {
                resume_table,
                unwind_tag,
            }) => Some((
                Some(Provider::Source(resume_table)),
                Provider::Source(unwind_tag),
            )),
            Some(LocalContinuationEntities::Generated { .. }) => None,
            // The resume table is defined below, after any source tables, so
            // the program's function table keeps its index.
            None => Some((
                None,
                provider(
                    None,
                    names::IMPORT_UNWIND_TAG_MODULE,
                    names::IMPORT_UNWIND_TAG,
                    EntityType::Tag(tag_type),
                )?,
            )),
        };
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
            Ok(match codecs[i].unwrap() {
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
        let reference_codecs = NativeReferenceCodecs {
            funcref: pair(0)?,
            externref: pair(1)?,
            exnref: pair(2)?,
            anyref: pair(3)?,
        };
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
        let mut runtime_functions = vec![pv, vv, pv, vv, pv, vv, vi];
        if inputs.combined.is_some() {
            ensure!(
                local.is_none(),
                "combined and local-only continuation runtimes"
            );
            let mut add = |params: &[ValType], results: &[ValType]| {
                add_type(&mut inputs.types, base, params, results, budget)
            };
            runtime_functions.extend(super::combined::CombinedRuntime::plan_types(
                &mut add, pointer, on_demand,
            )?);
        }
        let accessor_base = accessor_base(inputs.combined.is_some());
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
        let in_place_global = on_demand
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
        if local.is_none() {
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
            .enumerate()
            {
                declarations.export(name, ExportKind::Func, helper + i as u32)?;
            }
        }
        let (resume_table, unwind_tag) = if let Some((table, tag)) = linked {
            let table = match table {
                Some(table) => table.resolve(&mut imports, Reencode::table_index)?,
                None => {
                    // The host grows this table and mirrors every activation's
                    // resume slots into it, so it has no maximum.
                    let table = declarations.table(table_type(1, None), None)?;
                    // On-demand output has no resume peek, so no host slot
                    // indexes this table for replay. It holds the in-place
                    // resume entry instead, which a frame whose storage ran
                    // out calls through it.
                    declarations.export(
                        if on_demand {
                            wasm_posix_program_abi::program_extensions::fork_resume_v1::IN_PLACE_TABLE
                        } else {
                            names::EXPORT_RESUME_TABLE
                        },
                        ExportKind::Table,
                        table,
                    )?;
                    table
                }
            };
            (table, tag.resolve(&mut imports, Reencode::tag_index)?)
        } else {
            let Some(LocalContinuationEntities::Generated { resume_slots }) =
                local.map(|p| p.entities)
            else {
                unreachable!("missing local continuation entities")
            };
            let slots = u64::from(resume_slots);
            (
                declarations.table(table_type(slots, Some(slots)), None)?,
                declarations.tag(tag_type)?,
            )
        };
        let indices = NativeRuntimeIndices {
            state_global,
            buf_global,
            call_index_global,
            frame_global,
            frame_reserve: reserve.resolve(&mut imports, Reencode::function_index)?,
            frame_commit: commit.resolve(&mut imports, Reencode::function_index)?,
            frame_next: next
                .map(|p| p.resolve(&mut imports, Reencode::function_index))
                .transpose()?,
            frame_peek: peek
                .map(|p| p.resolve(&mut imports, Reencode::function_index))
                .transpose()?,
            resume_peek: resume_peek
                .map(|p| p.resolve(&mut imports, Reencode::function_index))
                .transpose()?,
            resume_in_place: in_place
                .map(|p| p.resolve(&mut imports, Reencode::function_index))
                .transpose()?,
            in_place_global,
            resume_table,
            unwind_tag,
            reference_vector_begin: vector_begin.resolve(&mut imports, Reencode::function_index)?,
            reference_vector_append: vector_append
                .resolve(&mut imports, Reencode::function_index)?,
            reference_vector_finish: vector_finish
                .resolve(&mut imports, Reencode::function_index)?,
            reference_vector_get: vector_get.resolve(&mut imports, Reencode::function_index)?,
            unwind_begin: helper,
            unwind_end: helper + 1,
            rewind_begin: helper + 2,
            rewind_end: helper + 3,
            abort_begin: helper + 4,
            abort_end: helper + 5,
            state: helper + 6,
            codecs: reference_codecs,
            combined: None,
            sdk_local_only: matches!(
                local.map(|transport| transport.entities),
                Some(LocalContinuationEntities::Generated { .. })
            ),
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
        let stack_pointer = if local.is_some() {
            ensure!(
                types.memory_count() != 0,
                "local continuation requires primary memory"
            );
            Some(
                super::FrameEnvironment::discover(scan, map, budget)?
                    .stack_pointer
                    .context("local continuation requires a mutable stack pointer")?,
            )
        } else {
            None
        };
        let mut saved = Vec::with_capacity(if stack_pointer.is_some() {
            1
        } else {
            types.global_count() as usize
        });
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
            if stack_pointer.is_some_and(|stack| stack != global) {
                continue;
            }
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
            // Matched against source bodies during emission.
            let mut aliases = vec![
                Alias::control(source.aliases[0], helper + LOCAL_UNWIND_BEGIN, 1),
                Alias::control(source.aliases[1], helper + LOCAL_UNWIND_END, 0),
                Alias::control(source.aliases[2], helper + LOCAL_REWIND_BEGIN, 1),
                Alias::control(source.aliases[3], helper + LOCAL_REWIND_END, 0),
            ];
            let fork = [
                Some(indices.frame_reserve),
                Some(indices.frame_commit),
                indices.frame_next,
                indices.frame_peek,
                indices.resume_peek,
                Some(indices.reference_vector_begin),
                Some(indices.reference_vector_append),
                Some(indices.reference_vector_finish),
                Some(indices.reference_vector_get),
            ];
            let c = indices.codecs;
            let fork_codecs = [
                c.funcref.encode,
                c.funcref.decode,
                c.externref.encode,
                c.externref.decode,
                c.exnref.encode,
                c.exnref.decode,
                c.anyref.encode,
                c.anyref.decode,
            ];
            let h = |ordinal: u32| helper + ordinal;
            indices.frame_reserve = h(MUX_TRANSPORT);
            indices.frame_commit = h(MUX_TRANSPORT + 1);
            // On-demand output reads no frame back, so these stay absent.
            indices.frame_next = indices.frame_next.map(|_| h(MUX_TRANSPORT + 2));
            indices.frame_peek = indices.frame_peek.map(|_| h(MUX_TRANSPORT + 3));
            indices.resume_peek = indices.resume_peek.map(|_| h(MUX_TRANSPORT + 4));
            indices.reference_vector_begin = h(MUX_TRANSPORT + 5);
            indices.reference_vector_append = h(MUX_TRANSPORT + 6);
            indices.reference_vector_finish = h(MUX_TRANSPORT + 7);
            indices.reference_vector_get = h(MUX_TRANSPORT + 8);
            let pair = |i: u32| CodecPair {
                encode: h(MUX_CODECS + 2 * i),
                decode: h(MUX_CODECS + 2 * i + 1),
            };
            indices.codecs = NativeReferenceCodecs {
                funcref: pair(0),
                externref: pair(1),
                exnref: pair(2),
                anyref: pair(3),
            };
            let on_demand = if let Some(sites) = continuation_sites {
                let import = sites.resolve(map, Reencode::function_index)?;
                aliases.push(Alias::control(source.resolve_sites, import, 2));
                aliases.push(Alias::control(source.sites_map, h(SITES_MAP), 0));
                aliases.push(Alias::control(source.set_sites_map, h(SET_SITES_MAP), 1));
                Some(OnDemandIndices {
                    cursor_global: entities.cursor.context("on-demand continuation cursor")?,
                    sites_map_global: entities.sites_map.context("on-demand continuation state")?,
                    resume_sites: Reencode::function_index(map, source.resume_sites)?,
                    suspend: Reencode::function_index(map, source.suspend)?,
                    run: h(RUN_SITE),
                    run_type: vi,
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
                stack_base: source
                    .stack_base
                    .map(|global| Reencode::global_index(map, global))
                    .transpose()?,
            };
            indices.combined = Some(combined_indices);
            Some(CombinedRuntime {
                indices: combined_indices,
                fork,
                local,
                fork_codecs,
                local_codecs,
                stack_pointer,
                memory: memory.context("combined continuations require linear memory")?,
                unwind_tag,
                aliases,
            })
        } else {
            None
        };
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
            accessors,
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
        if let Some(combined) = &self.combined {
            let [r, c, n, p, rp, vb, va, vf, vg] = combined.fork;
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
            let k = combined.fork_codecs;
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
        let first = accessor_base(self.combined.is_some());
        if self.accessors.is_some() && (first..first + RESUME_ACCESSORS).contains(&helper) {
            return self.emit_accessor(helper - first);
        }
        if helper >= CONTROLS {
            let combined = self
                .combined
                .as_ref()
                .context("unknown runtime control helper")?;
            ensure!(
                helper < super::combined::HELPERS,
                "unknown runtime control helper"
            );
            let f = combined.emit(helper, self.indices.state_global, self.indices.buf_global);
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
