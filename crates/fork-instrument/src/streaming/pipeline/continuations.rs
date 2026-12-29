//! The SDK's guest-local continuations: their part of a full plan, and the
//! whole plan of a program that has nothing else to lower.
use super::super::combined::{CombinedInputs, CombinedSource};
use super::input::validate_closure;
use super::*;
use wasm_encoder::{ConstExpr, FuncType};

pub(super) fn inputs(source: &CombinedSource, reaching: &ReachingPlan) -> Result<CombinedInputs> {
    // Slot zero means "no saved frame"; activation ordinals start at 1.
    let resume_slots = u32::try_from(reaching.activations.len())?
        .checked_add(1)
        .context("local continuation resume table overflow")?;
    Ok(CombinedInputs {
        source: source.clone(),
        resume_slots,
    })
}

/// Replay output's resume thunks, by ordinal. On demand, generated functions
/// fill the site table instead.
pub(super) fn fill_resume_table(
    runtime: &NativeRuntime,
    activations: &NativeActivations<'_>,
    module: &mut ModuleDeclarationBuilder<'_, '_>,
) -> Result<()> {
    let Some(combined) = runtime.indices().combined.filter(|c| c.on_demand.is_none()) else {
        return Ok(());
    };
    // Local resume slots are activation ordinal + 1, as the SDK provider's
    // `resume_peek` reports them from a frame's first word.
    let mut resumes = vec![None; activations.entries().count()];
    for (_, entry) in activations.entries() {
        let slot = resumes
            .get_mut(entry.ordinal as usize)
            .context("activation ordinal outside the local resume table")?;
        ensure!(slot.is_none(), "duplicate activation ordinal");
        *slot = Some(
            entry
                .resume
                .context("a local continuation activation has no resume thunk")?,
        );
    }
    let resumes = resumes
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .context("activation ordinals are not dense")?;
    ensure!(
        u32::try_from(resumes.len())? < combined.local_resume_slots,
        "local continuation resume table is too small"
    );
    module.element(
        ElementMode::Active {
            table: combined.local_resume_table,
            offset: ConstExpr::i32_const(1),
        },
        ElementValues::Functions(resumes),
    )?;
    Ok(())
}

/// Plan a program that cannot fork or load a side module: the continuation
/// runtime and the functions a continuation can suspend in.
///
/// WHY: everything else the full plan adds (module state, reference and
/// exception recipes, start and thread entries, the function catalog) copies
/// an instance into a forked child or keeps threads' tables alike when one
/// loads a library. Such a program does neither.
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
            on_demand: options.on_demand,
            continuations_alone: true,
            combined: Some(inputs(source, &reaching)?),
            ..RuntimeInputs::default()
        },
        limits.metadata_bytes,
    )?;
    let imports = runtime.imports_plan().clone();
    let mut module = ModuleDeclarationBuilder::from_frozen(
        scan,
        Some(&imports),
        runtime.local_declarations().clone(),
        limits.metadata_bytes,
    )?;
    let mut cursor = Cursor::new(scan, &imports);
    cursor.advance(runtime.function_declarations())?;
    let nullary = FrozenDeclarations::new(
        vec![FuncType::new([], [])],
        Vec::new(),
        limits.metadata_bytes,
    )?;
    let nullary_type = cursor.ty;
    cursor.advance(&nullary)?;
    let activations = NativeActivations::plan(
        scan,
        &mut runtime,
        reaching,
        cursor.ty,
        cursor.function,
        ActivationModuleOptions {
            shared_codecs: options.shared_codecs,
            on_demand: options.on_demand,
            ..ActivationModuleOptions::default()
        },
        limits.activations,
    )?;
    fill_resume_table(&runtime, &activations, &mut module)?;
    let declarations = FrozenDeclarations::concatenate(
        &[
            runtime.function_declarations(),
            &nullary,
            activations.declarations(),
        ],
        limits.metadata_bytes,
    )?;
    Ok(Components {
        runtime,
        activations,
        nullary_type: Some(nullary_type),
        fork: None,
        declarations,
        module: module.freeze(),
        lookup: None,
    })
}
