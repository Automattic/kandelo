//! Reserve import conversions first; then freeze one declaration suffix at a
//! time. No source body or local continuation plan survives these passes.
use super::input::validate_closure;
use super::*;
use anyhow::Context;
use wasm_encoder::EntityType;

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
    let exception_imports =
        NativeExceptionImports::append(scan, &mut inputs, limits.metadata_bytes)?;
    let has_places = crate::objects::has_places(scan)?;
    inputs.helper_codecs.anyref = has_places.then(|| AbsentObjects::codecs(controls));
    let first_exception = controls
        .checked_add(AbsentObjects::helper_count(has_places))
        .context("native pipeline helper count overflow")?;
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
    let mut cursor = Cursor::new(scan, &imports);
    cursor.advance(runtime.function_declarations())?;
    let objects = AbsentObjects::plan(has_places, cursor.ty, limits.metadata_bytes)?;
    cursor.advance(objects.declarations())?;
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
    // Original identities are frozen after the indices of the helpers settle.
    let mut parts = vec![
        runtime.function_declarations(),
        objects.declarations(),
        exception.declarations(),
    ];
    parts.extend(state.declarations());
    parts.push(activations.declarations());
    parts.push(abi_marker.declarations());
    let declarations = FrozenDeclarations::concatenate(&parts, limits.metadata_bytes)?;
    let sinks = super::sinks::descriptor(&options.boundaries, &activations, limits.metadata_bytes)?;
    Ok(Components {
        runtime,
        activations,
        fork: Some(ForkComponents {
            abi_marker,
            sinks,
            objects,
            exception,
            state,
        }),
        declarations,
        module: module.freeze(),
        lookup: None,
    })
}
