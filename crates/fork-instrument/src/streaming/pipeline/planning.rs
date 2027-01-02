//! Reserve import conversions first; then freeze one declaration suffix at a
//! time. No source body or local continuation plan survives these passes.
use super::input::validate_closure;
use super::*;
use anyhow::Context;
use wasm_encoder::{EntityType, reencode::RoundtripReencoder};

// NativeRuntime's public controls occupy the first helper ordinals.
// Guest-local continuations append their own runtime helpers after them, and
// the memory accessors come last.
use super::super::runtime::helper_count;

pub(super) fn plan<'a>(
    scan: &Scan<'a>,
    reaching: ReachingPlan,
    options: PipelineOptions,
    limits: PipelineLimits,
) -> Result<Components<'a>> {
    validate_closure(scan, &reaching, &options, limits.metadata_bytes)?;
    let source_types = SourceTypes::new(scan);
    let gc_plan =
        NativeGcPlan::discover(scan, &source_types, &mut RoundtripReencoder, limits.gc_plan)?;
    let mut inputs = RuntimeInputs {
        combined: options.combined.clone(),
        ..RuntimeInputs::default()
    };
    if let Some(memory) = options.staging_memory {
        ensure!(
            scan.types.as_ref().memory_count() == 0,
            "native pipeline staging memory cannot replace source memory"
        );
        inputs.staging_memory = Some(0);
        inputs.imports.push(PlannedImport {
            module: "env".into(),
            name: "memory".into(),
            ty: EntityType::Memory(memory),
        });
    }
    inputs.library = options.side_module
        && inputs
            .process_memory_binding(scan)?
            .is_some_and(|memory| memory.pointer == wasm_encoder::ValType::I32);
    let controls = helper_count(inputs.combined.is_some(), inputs.library);
    let root_imports = RootStateImports::append(scan, &mut inputs, limits.metadata_bytes)?;
    let table_imports = TableStateImports::append(scan, &mut inputs, limits.metadata_bytes)?;
    let constructors = GcConstructorPlan::reserve(
        scan,
        &gc_plan,
        &mut inputs,
        controls,
        limits.constructors,
    )?;
    let exception_imports =
        NativeExceptionImports::append(scan, &mut inputs, limits.metadata_bytes)?;
    let first_gc = controls
        .checked_add(constructors.helper_count())
        .context("native pipeline constructor count overflow")?;
    let gc = GcCodecPlan::reserve(scan, &gc_plan, &mut inputs, first_gc, limits.gc_codec)?;
    inputs.helper_codecs.anyref = Some(gc.anyref_codecs());
    inputs.helper_codecs.externref = Some(gc.externref_codecs());
    let first_exception = first_gc
        .checked_add(gc.helper_count())
        .context("native pipeline GC count overflow")?;
    inputs.helper_codecs.exnref = Some(CodecPair {
        encode: first_exception,
        decode: first_exception
            .checked_add(1)
            .context("native pipeline codec index overflow")?,
    });
    inputs.helper_codecs.cleanup = Some(
        first_exception
            .checked_add(6)
            .context("native pipeline cleanup index overflow")?,
    );
    let mut runtime = NativeRuntime::plan(scan, inputs, limits.metadata_bytes)?;
    let imports = runtime.imports_plan().clone();
    let mut module = ModuleDeclarationBuilder::from_frozen(
        scan,
        Some(&imports),
        runtime.local_declarations().clone(),
        limits.metadata_bytes,
    )?;
    let constructors = constructors.freeze(&imports)?;
    let gc = gc.freeze(
        scan,
        &gc_plan,
        &imports,
        runtime.fork_indices(),
        &mut module,
    )?;
    let mut cursor = Cursor::new(scan, &imports);
    for declarations in [
        runtime.function_declarations(),
        constructors.declarations(),
        gc.declarations(),
    ] {
        cursor.advance(declarations)?;
    }
    let references = runtime.fork_indices().codecs;
    let exception = NativeExceptionCodec::plan(
        scan,
        &source_types,
        &mut runtime,
        &exception_imports,
        &imports,
        references,
        &mut module,
        cursor.ty,
        cursor.function,
        limits.exceptions,
    )?;
    cursor.advance(exception.declarations())?;
    let state = ModuleState::plan(
        scan,
        &mut runtime,
        &root_imports,
        &table_imports,
        &mut module,
        &mut cursor,
        limits,
        options.side_module,
        !options.continuations_only
            && reaching
                .activations
                .iter()
                .any(|&function| function >= scan.imported_functions),
    )?;
    let activations = NativeActivations::plan(
        scan,
        &mut runtime,
        reaching,
        cursor.ty,
        cursor.function,
        ActivationModuleOptions {
            shared_codecs: options.shared_codecs,
            table_guards: state
                .guarded
                .iter()
                .copied()
                .map(|table| (table, state.tables.reconcile))
                .collect(),
            boundaries: options.boundaries.clone(),
        },
        limits.activations,
    )?;
    cursor.advance(activations.declarations())?;
    let abi_marker = AbiMarker::plan(
        scan,
        options.side_module,
        &mut module,
        &mut cursor,
        limits.metadata_bytes,
    )?;
    let catalogs = Catalogs::plan(
        scan,
        &mut runtime,
        &state.bootstrap,
        &mut module,
        &mut cursor,
        limits,
    )?;
    let mut parts = vec![
        runtime.function_declarations(),
        constructors.declarations(),
        gc.declarations(),
        exception.declarations(),
    ];
    parts.extend(state.declarations());
    parts.push(activations.declarations());
    parts.push(abi_marker.declarations());
    parts.push(catalogs.roots.declarations());
    let declarations = FrozenDeclarations::concatenate(&parts, limits.metadata_bytes)?;
    let sinks = super::sinks::descriptor(&options.boundaries, &activations, limits.metadata_bytes)?;
    Ok(Components {
        runtime,
        activations,
        fork: Some(ForkComponents {
            abi_marker,
            sinks,
            gc_plan,
            constructors,
            gc,
            exception,
            state,
            catalogs,
        }),
        declarations,
        module: module.freeze(),
        lookup: None,
    })
}
