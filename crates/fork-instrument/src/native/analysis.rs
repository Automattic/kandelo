//! Production entry selection and sink decisions without a module body arena.
use super::*;
use crate::{
    Options, SideModules,
    facts::{FactsOptions, storage::FactsStore},
    sink::SinkPolicy,
};
use anyhow::{Context, Result, ensure};

/// Whether [`analyze`] would instrument `input`, decided from its imports,
/// exports and `dylink.0` alone, before anything rewrites its code.
pub fn participates(
    input: &[u8],
    entry_import: &str,
    checkpoint_import: Option<&str>,
) -> Result<bool> {
    if entry_import == "env.fork" {
        return Ok(true);
    }
    let entry = entry_import.split_once('.');
    let checkpoint = checkpoint_import.and_then(|name| name.rsplit_once('.'));
    for payload in wasmparser::Parser::new(0).parse_all(input) {
        match payload.context("reading module imports")? {
            wasmparser::Payload::CustomSection(section) if section.name() == "dylink.0" => {
                return Ok(true);
            }
            wasmparser::Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    let import = import.context("reading module imports")?;
                    if !matches!(
                        import.ty,
                        wasmparser::TypeRef::Func(_) | wasmparser::TypeRef::FuncExact(_)
                    ) {
                        continue;
                    }
                    if entry == Some((import.module, import.name))
                        || checkpoint == Some((import.module, import.name))
                        || crate::call_graph::is_dynamic_linker_function_import(
                            import.module,
                            import.name,
                        )
                    {
                        return Ok(true);
                    }
                }
            }
            // Guest-local continuations suspend through the same code.
            wasmparser::Payload::ExportSection(exports) => {
                for export in exports {
                    let export = export.context("reading module exports")?;
                    if export.name.starts_with(crate::streaming::combined::PREFIX) {
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

pub fn analyze<'a>(
    input: &'a [u8],
    options: &Options,
    limits: AnalysisLimits,
) -> Result<Analysis<'a>> {
    let scan = scan(input)?;
    admission::reject_instrumented(&scan)?;
    ensure!(
        scan.functions.len() <= limits.program.metadata_bytes / 128,
        "native entry selection exceeds metadata budget"
    );
    let side_module =
        options.entry_import == "env.fork" || scan.custom_data("dylink.0").next().is_some();
    let named = |name: &str, module: &str, field: &str| {
        name.rsplit_once('.')
            .is_some_and(|(m, n)| m == module && n == field)
    };
    let mut entry_imports = Vec::new();
    let mut checkpoint_imports = Vec::new();
    let mut seeds = Vec::new();
    let mut dynamic_linker = false;
    for (index, source) in scan.functions.iter().enumerate() {
        let Some((module, name)) = &source.import else {
            continue;
        };
        let index = u32::try_from(index)?;
        let entry = named(&options.entry_import, module, name);
        let checkpoint = !entry
            && options
                .checkpoint_import
                .as_deref()
                .is_some_and(|checkpoint| named(checkpoint, module, name));
        if entry {
            entry_imports.push(index);
        }
        if checkpoint {
            checkpoint_imports.push(index);
        }
        dynamic_linker |= crate::call_graph::is_dynamic_linker_function_import(module, name);
        if side_module || entry || checkpoint || (module == "env" && name == "__wasm_dlopen") {
            seeds.push(index);
        }
    }
    let combined = crate::streaming::combined::CombinedSource::discover(&scan)?;
    let has_fork_path = side_module
        || dynamic_linker
        || !entry_imports.is_empty()
        || !checkpoint_imports.is_empty();
    let participates = has_fork_path || combined.is_some();
    let combined_alone = combined.is_some() && !has_fork_path;
    let whole_tables = side_module || dynamic_linker;
    let covered = if has_fork_path && !checkpoint_imports.is_empty() && options.sinks && !side_module
    {
        let facts = checkpoint_facts(&scan, options, limits);
        checkpoint::select(
            &scan,
            &checkpoint_imports,
            facts.as_ref(),
            limits.program.metadata_bytes,
        )?
    } else {
        None
    };
    let reaching = if !has_fork_path {
        ReachingPlan {
            activations: BTreeSet::new(),
            control_reachable: BTreeSet::new(),
            tail_sites: BTreeSet::new(),
        }
    } else if covered.is_some() {
        let fork_seeds = seeds
            .iter()
            .copied()
            .filter(|seed| !checkpoint_imports.contains(seed));
        scan.reaching_from_seeds(fork_seeds, whole_tables)?
    } else {
        scan.reaching_from_seeds(seeds.iter().copied(), whole_tables)?
    };
    let mut analysis = Analysis {
        scan,
        reaching,
        combined,
        continuations_only: false,
        continuations_alone: combined_alone,
        on_demand: options.resume == crate::ResumeMode::OnDemand,
        boundaries: BTreeSet::new(),
        decision: Decision {
            participates,
            side_module,
            dynamic_linker,
            entry_imports,
            source: PlanSource::Closure,
            facts: None,
            facts_error: None,
            dlopen_contract: None,
        },
        cover: (!checkpoint_imports.is_empty()).then_some(checkpoint::Cover::Every),
    };
    // WHY no sinks over a whole checkpoint closure: a restored checkpoint
    // returns through every frame, so no frame may stay above a boundary.
    if participates
        && options.sinks
        && !side_module
        && options.entry_import == "kernel.kernel_fork"
        && (checkpoint_imports.is_empty() || covered.is_some())
    {
        if analysis.decision.entry_imports.len() == 1 {
            refine(&mut analysis, options, limits).with_context(|| {
                format!(
                    "planning fork sinks using temporary directory {}",
                    tempfile::env::temp_dir().display()
                )
            })?;
        } else if analysis.decision.entry_imports.is_empty()
            && options.side_modules == SideModules::TracedEntries
        {
            no_fork_entry(&mut analysis);
        }
    }
    if let Some(covered) = covered {
        cover_frames(
            &mut analysis,
            covered,
            &checkpoint_imports,
            &seeds,
            whole_tables,
        )?;
    }
    if let Some(combined) = &analysis.combined {
        // `combined::lower` refuses side modules.
        ensure!(
            !side_module,
            "pre-lowered continuations require a main program"
        );
        // One instrumentation for the union of the fork and suspend closures.
        let local = combined.reaching(&analysis.scan)?;
        let fork_activations = analysis.reaching.activations.len();
        if analysis
            .boundaries
            .iter()
            .any(|function| local.activations.contains(function))
        {
            // A sink ends a fork child's replay at the sink's frame, but a
            // continuation running there can still suspend up to its
            // dispatcher, which would then not be on the child's stack. The
            // sink proof does not model continuations, so use the unpruned
            // fork closure.
            crate::progress::Progress::new("continuations").note(format_args!(
                "a fork sink lies on a continuation stack; using the full fork closure"
            ));
            analysis.reaching = analysis.scan.reaching_from_seeds(seeds, whole_tables)?;
            analysis.boundaries.clear();
            analysis.decision.source = PlanSource::Closure;
            if analysis.cover.is_some() {
                analysis.cover = Some(checkpoint::Cover::Every);
            }
        }
        let local_activations = local.activations.len();
        let imported = analysis.scan.imported_functions;
        analysis.continuations_only = !analysis
            .reaching
            .activations
            .iter()
            .any(|&function| function >= imported);
        let reaching = &mut analysis.reaching;
        reaching.activations.extend(local.activations);
        reaching.control_reachable.extend(local.control_reachable);
        reaching.tail_sites.extend(local.tail_sites);
        if has_fork_path {
            // The dispatcher hosts the transport that ends a local capture,
            // and is a fork frame when a continuation forks.
            reaching.activations.insert(combined.dispatch);
            reaching.control_reachable.insert(combined.dispatch);
            reaching.control_reachable.insert(combined.enter);
        } else {
            // `emit_enter` ends the capture, and nothing saves either frame.
            for function in [combined.dispatch, combined.enter] {
                reaching.activations.remove(&function);
                reaching.control_reachable.remove(&function);
            }
        }
        // Suspend is the local capture's leaf, like the fork import: its
        // callers reach it through transports, and it must re-run fresh on a
        // replay instead of restoring a frame of its own.
        reaching.activations.remove(&combined.suspend);
        reaching.control_reachable.insert(combined.suspend);
        crate::progress::Progress::new("continuations").note(format_args!(
            "fork closure {fork_activations}, suspend closure {local_activations}, union {}",
            reaching.activations.len()
        ));
    }
    Ok(analysis)
}

/// A main program that can dlopen or uses guest-local continuations but never
/// imports the fork entry.
///
/// WHY: no main-program function can fork. A side module could only fork
/// through its own `env.fork` import, which the hosts coordinate only for a
/// main program with the dynamic-linker fork role
/// (`WPK_FORK_CAP_DYLINK_MAIN`). That role requires the fork entry, so the
/// hosts refuse such side modules at dlopen and no main-program frame is
/// ever on a fork path. The module still participates so historical loader
/// imports are rewritten.
fn no_fork_entry(analysis: &mut Analysis<'_>) {
    let imported = analysis.scan.imported_functions;
    analysis
        .reaching
        .activations
        .retain(|function| *function < imported);
    analysis
        .reaching
        .control_reachable
        .retain(|function| *function < imported);
    analysis.reaching.tail_sites.clear();
    analysis.boundaries.clear();
    analysis.decision.source = PlanSource::NoForkEntry;
}

/// Add the covered frames of the checkpoint closure to the fork plan. A
/// fork boundary does not stop a checkpoint unwind: the host continues it
/// past the boundary into the covered callers. A selection that leaves too
/// little uninstrumented falls back to the whole closure without sinks.
fn cover_frames(
    analysis: &mut Analysis<'_>,
    covered: BTreeSet<u32>,
    checkpoint_imports: &[u32],
    seeds: &[u32],
    whole_tables: bool,
) -> Result<()> {
    let closure = analysis
        .scan
        .reaching_from_seeds(seeds.iter().copied(), whole_tables)?;
    let kept = |function: &u32| covered.contains(function) || checkpoint_imports.contains(function);
    let mut reaching = ReachingPlan {
        activations: analysis.reaching.activations.clone(),
        control_reachable: analysis.reaching.control_reachable.clone(),
        tail_sites: analysis.reaching.tail_sites.clone(),
    };
    reaching
        .activations
        .extend(closure.activations.iter().copied().filter(kept));
    reaching
        .control_reachable
        .extend(closure.control_reachable.iter().copied().filter(kept));
    reaching.tail_sites.extend(
        closure
            .tail_sites
            .iter()
            .copied()
            .filter(|point| covered.contains(&point.function)),
    );
    if checkpoint::pays_off(&analysis.scan, &reaching.activations, &closure.activations) {
        analysis.reaching = reaching;
        analysis.cover = Some(checkpoint::Cover::Frames(covered));
        return Ok(());
    }
    analysis.reaching = closure;
    analysis.boundaries.clear();
    analysis.decision.source = PlanSource::Closure;
    analysis.decision.facts = None;
    analysis.decision.facts_error = None;
    analysis.decision.dlopen_contract = None;
    Ok(())
}

/// Compiler facts for the coverage selection, or `None` when the module
/// carries none this analysis can use; the selection then runs without.
fn checkpoint_facts(
    scan: &Scan<'_>,
    options: &Options,
    limits: AnalysisLimits,
) -> Option<FactsStore> {
    if !options.facts || scan.custom_data(crate::facts::SECTION).next().is_none() {
        return None;
    }
    let store = FactsStore::from_scan(scan, limits.storage).and_then(|store| {
        store.resolve_calls(
            scan,
            FactsOptions {
                effective_types: options.effective_types,
            },
        )?;
        Ok(store)
    });
    match store {
        Ok(store) => Some(store),
        Err(error) => {
            crate::progress::Progress::new("checkpoint coverage")
                .note(format_args!("facts unavailable: {error:#}"));
            None
        }
    }
}

fn refine(analysis: &mut Analysis<'_>, options: &Options, limits: AnalysisLimits) -> Result<()> {
    let progress = crate::progress::Progress::new("analysis");
    let seed = analysis.decision.entry_imports[0];
    if options.facts
        && analysis
            .scan
            .custom_data(crate::facts::SECTION)
            .next()
            .is_some()
    {
        let unavailable = if (0..analysis.scan.types.as_ref().memory_count())
            .any(|memory| analysis.scan.types.as_ref().memory_at(memory).memory64)
        {
            "the facts analysis models wasm32 only".into()
        } else if let Err(error) = analysis.scan.verify_facts_hash() {
            // Hash verification only inspects the immutable input bytes.
            format!("{error:#}")
        } else {
            match facts_plan(analysis, seed, options, limits) {
                Ok(Some((plan, report, mode))) => {
                    if analysis.decision.dynamic_linker {
                        analysis.decision.dlopen_contract = Some(dlopen_contract(
                            &analysis.scan,
                            &plan,
                            mode,
                            limits.program.metadata_bytes,
                        )?);
                    }
                    apply(analysis, plan);
                    analysis.decision.source = PlanSource::Facts;
                    analysis.decision.facts = Some(report);
                    return Ok(());
                }
                Ok(None) => "the facts analysis could not model this module".into(),
                Err(error) if error.is::<crate::facts::stream::UnsupportedFormat>() => {
                    format!("{error:#}")
                }
                Err(error) => return Err(error).context("analyzing compiler facts"),
            }
        };
        progress.note(format_args!("compiler facts unavailable: {unavailable}"));
        analysis.decision.facts_error = Some(unavailable);
    }
    if analysis.decision.dynamic_linker {
        return Ok(());
    }
    let policy = SinkPolicy {
        // The link step's hash is the only proof that no optimizer rewrote
        // the code since. It holds without usable facts too (`--no-facts`).
        linked_code: analysis.scan.verify_facts_hash().is_ok(),
        ..Default::default()
    };
    let mut store = FactsStore::empty(limits.storage)?;
    let mut program = sink::Program::build(&analysis.scan, &mut store, limits.program)?;
    if let Some(plan) = sink::plan_sinks(
        &mut program,
        seed,
        &analysis.reaching,
        policy,
        limits.sinks,
    )? {
        drop(program);
        apply(analysis, plan);
        analysis.decision.source = PlanSource::Builtin;
    }
    Ok(())
}

fn facts_plan(
    analysis: &Analysis<'_>,
    seed: u32,
    options: &Options,
    limits: AnalysisLimits,
) -> Result<Option<(sink::NativeSinkPlan, FactsReport, SideModules)>> {
    let progress = crate::progress::Progress::new("facts");
    progress.note(format_args!("load"));
    let mut store = FactsStore::from_verified_scan(&analysis.scan, limits.storage)?;
    progress.note(format_args!("resolve calls"));
    let report = store.resolve_calls(
        &analysis.scan,
        FactsOptions {
            effective_types: options.effective_types,
        },
    )?;
    progress.note(format_args!("program summaries"));
    let mut program = sink::Program::build(&analysis.scan, &mut store, limits.program)?;
    progress.note(format_args!("sink plan"));
    let mut mode = options.side_modules;
    let dynamic_linking = program.dynamic_linking;
    // Under traced-entries a side-module call still returns normally; only
    // its fork path is excluded (the host enforces the contract at dlopen).
    program.side_modules_fork_return = mode != SideModules::TracedEntries;
    let Some(first) = sink::plan_sinks(
        &mut program,
        seed,
        &analysis.reaching,
        SinkPolicy::default(),
        limits.sinks,
    )?
    else {
        return Ok(None);
    };
    if dynamic_linking
        && mode == SideModules::TracedEntries
        && address_taken(&analysis.scan, &first)
    {
        // WHY: a returning function pointer can enter an untraced side module.
        // Preserve loading by selecting the conservative full-entry contract.
        program.side_modules_fork_return = true;
        mode = SideModules::AssumeAllEntriesForkReturning;
        let plan = sink::plan_sinks(
            &mut program,
            seed,
            &analysis.reaching,
            SinkPolicy::default(),
            limits.sinks,
        )?;
        Ok(plan.map(|plan| (plan, report, mode)))
    } else {
        Ok(Some((first, report, mode)))
    }
}

fn apply(analysis: &mut Analysis<'_>, plan: sink::NativeSinkPlan) {
    analysis.reaching.control_reachable.retain(|function| {
        *function < analysis.scan.imported_functions || plan.control_reachable.contains(function)
    });
    // Refinement can remove every ordinary edge while retaining a live tail
    // path through the same function. Such a function still needs tail
    // transport, but has no ordinary activation to capture. Match the source
    // continuation planner: direct calls need a retained control target;
    // indirect/reference sites remain conservative landing points.
    analysis.reaching.activations.retain(|function| {
        *function < analysis.scan.imported_functions
            || (plan.activations.contains(function)
                && analysis.scan.functions[*function as usize]
                    .body
                    .as_ref()
                    .is_some_and(|body| {
                        body.calls.iter().any(|target| match target {
                            crate::streaming::CallTarget::Direct(target) => {
                                analysis.reaching.control_reachable.contains(target)
                            }
                            crate::streaming::CallTarget::Dispatch(_) => true,
                        })
                    }))
    });
    analysis.reaching.tail_sites.retain(|point| {
        analysis
            .reaching
            .control_reachable
            .contains(&point.function)
    });
    analysis.boundaries = plan
        .boundaries
        .into_iter()
        .filter(|function| analysis.reaching.activations.contains(function))
        .collect();
}

fn address_taken(scan: &Scan<'_>, plan: &sink::NativeSinkPlan) -> bool {
    scan.elements.iter().flat_map(|element| &element.items)
        .any(|value| matches!(value, ValueProof::Function(function) if plan.fork_returning.contains(function)))
}
fn dlopen_contract(
    scan: &Scan<'_>,
    plan: &sink::NativeSinkPlan,
    mode: SideModules,
    budget: usize,
) -> Result<String> {
    let mut text = format!(
        "v1\nmode\t{}\naddress-taken\t{}\n",
        mode.as_str(),
        u8::from(address_taken(scan, plan))
    );
    let mut names = BTreeSet::new();
    let mut used = text.len();
    for name in scan.exports.iter().filter_map(|(name, kind, index)| {
        (*kind == wasmparser::ExternalKind::Func && plan.fork_returning.contains(index))
            .then_some(name)
    }) {
        if !names.contains(name) {
            used = used
                .checked_add(name.len())
                .and_then(|bytes| bytes.checked_add(64))
                .context("dlopen contract size overflow")?;
            ensure!(used <= budget, "dlopen contract exceeds metadata budget");
            names.insert(name);
        }
    }
    for name in names {
        text.push_str("fork-returning\t");
        text.push_str(name);
        text.push('\n');
    }
    Ok(text)
}
