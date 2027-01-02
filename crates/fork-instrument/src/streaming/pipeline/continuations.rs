//! The whole plan of a program that has nothing to lower but the SDK's
//! guest-local continuations.
use super::input::validate_closure;
use super::*;

/// Plan a program that cannot fork or load a side module: the continuation
/// runtime and the functions a continuation can suspend in.
///
/// WHY: everything else the full plan adds (module state, reference and
/// exception recipes, the function catalog) copies an instance into a forked
/// child or keeps threads' tables alike when one loads a library. Such a
/// program does neither.
pub(super) fn plan<'a>(
    scan: &Scan<'a>,
    reaching: ReachingPlan,
    options: PipelineOptions,
    limits: PipelineLimits,
) -> Result<Components<'a>> {
    validate_closure(scan, &reaching, &options, limits.metadata_bytes)?;
    ensure!(
        !options.side_module && options.boundaries.is_empty() && options.staging_memory.is_none(),
        "a program with only guest-local continuations has no fork options"
    );
    let source = options
        .combined
        .as_ref()
        .context("no guest-local continuations to lower")?;
    let mut runtime = NativeRuntime::plan(
        scan,
        RuntimeInputs {
            continuations_alone: true,
            combined: Some(source.clone()),
            ..RuntimeInputs::default()
        },
        limits.metadata_bytes,
    )?;
    let imports = runtime.imports_plan().clone();
    let module = ModuleDeclarationBuilder::from_frozen(
        scan,
        Some(&imports),
        runtime.local_declarations().clone(),
        limits.metadata_bytes,
    )?;
    let mut cursor = Cursor::new(scan, &imports);
    cursor.advance(runtime.function_declarations())?;
    let activations = NativeActivations::plan(
        scan,
        &mut runtime,
        reaching,
        cursor.ty,
        cursor.function,
        ActivationModuleOptions {
            shared_codecs: options.shared_codecs,
            ..ActivationModuleOptions::default()
        },
        limits.activations,
    )?;
    let declarations = FrozenDeclarations::concatenate(
        &[
            runtime.function_declarations(),
            activations.declarations(),
        ],
        limits.metadata_bytes,
    )?;
    Ok(Components {
        runtime,
        activations,
        fork: None,
        declarations,
        module: module.freeze(),
        lookup: None,
    })
}
