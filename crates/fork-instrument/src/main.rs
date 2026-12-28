//! CLI frontend for `fork-instrument`.
//!
//! Usage:
//!
//! ```text
//! wasm-fork-instrument <input.wasm> -o <output.wasm> [--entry kernel.kernel_fork]
//!                      [--checkpoint-entry kandelo.checkpoint.v1.__kandelo_checkpoint_unwind_v1]
//!                      [--resume on-demand|replay] [--keep-names]
//!                      [--post-optimize Os|O1|O2|O3|Oz|none]
//! ```
//!
//! Inputs are expected to be optimized already. With `--resume replay`, the
//! CLI also runs Binaryen's `wasm-opt` (`$WASM_OPT`, else `wasm-opt` on PATH)
//! over the result, to clean up the code the instrumenter adds.
//!
//! Exits non-zero with a human-readable error on any failure (parse,
//! validation, or instrumentation). Errors include the input file path
//! and the operation that failed.

use anyhow::{Context, Result};
use clap::Parser;
#[path = "cli/io.rs"]
mod io;
#[path = "cli/options.rs"]
mod options;
use fork_instrument::pipeline;
use options::Cli;

use fork_instrument::{
    Options, analyze,
    contract_inventory::{
        artifact_identity, fork_capability_section_hex, fork_contract_inventory,
        legacy_asyncify_exports, linked_frame_descriptor_section_hex, reserved_env_imports,
    },
    sink_report,
};

fn main() -> Result<()> {
    let cli = Cli::parse();

    let io::Inputs {
        artifact: mut snapshot,
        permissions,
        name: input_name,
    } = io::Inputs::open(&cli)?;
    if cli.original_reference {
        match fork_instrument::original_artifact::original_reference(snapshot.bytes())? {
            Some(reference) => {
                let digest: String = reference
                    .sha256
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                println!("{}\t{digest}", reference.length);
            }
            None => println!("none"),
        }
        return Ok(());
    }
    if let Some(original_path) = &cli.verify_original {
        let reference = fork_instrument::original_artifact::original_reference(snapshot.bytes())?
            .ok_or_else(|| {
            anyhow::anyhow!("input has no retained original-program reference")
        })?;
        anyhow::ensure!(
            reference.length <= cli.max_input_bytes,
            "original program exceeds artifact byte budget"
        );
        fork_instrument::original_artifact::load_original_file(
            original_path,
            &reference,
            cli.max_input_bytes,
        )?;
        return Ok(());
    }
    if cli.reprepare_from_original {
        let reference = fork_instrument::original_artifact::original_reference(snapshot.bytes())?
            .ok_or_else(|| {
            anyhow::anyhow!("input has no retained original-program reference")
        })?;
        snapshot = fork_instrument::original_artifact::load_original(
            cli.original_store
                .as_ref()
                .expect("clap requires an original store"),
            &reference,
            cli.max_input_bytes,
        )?;
    }
    let input = snapshot.bytes();

    if let Some(offset) = &cli.debug_location {
        use sha2::{Digest, Sha256};
        let offset = if let Some(hex) = offset.strip_prefix("0x") {
            u64::from_str_radix(hex, 16)
        } else {
            offset.parse::<u64>()
        }
        .context("invalid debug instruction byte offset")?;
        let map = fork_instrument::debug_info::embedded_map(input, Default::default())?
            .ok_or_else(|| {
                anyhow::anyhow!("input has no embedded source map; prepare with --debug-map")
            })?;
        let place = |location: fork_instrument::debug_info::Location| serde_json::json!({
            "file": map.files[location.file as usize], "line": u64::from(location.line) + 1, "column": u64::from(location.column) + 1
        });
        let found = map.lookup(offset);
        // `location` is the innermost position. `frames` lists the inlined
        // call stack there, outermost first; the outermost function's name
        // comes from the module's name section, not the map.
        let frames = found.map(|location| {
            map.inlining
                .frames(location)
                .into_iter()
                .map(|frame| {
                    let mut entry = place(frame.location);
                    entry["function"] = frame
                        .name
                        .map(|name| map.inlining.names[name as usize].clone())
                        .into();
                    entry
                })
                .collect::<Vec<_>>()
        });
        println!(
            "{}",
            serde_json::json!({ "sha256": format!("{:x}", Sha256::digest(input)), "offset": offset, "location": found.map(place), "frames": frames })
        );
        return Ok(());
    }

    if cli.streaming_scan {
        let scan = fork_instrument::streaming::scan(&input)
            .with_context(|| format!("scanning original module: {input_name}"))?;
        println!("input-bytes\t{}", input.len());
        println!("functions\t{}", scan.functions.len());
        println!("operators\t{}", scan.operators);
        println!(
            "max-body-bytes\t{}",
            scan.functions
                .iter()
                .filter_map(|f| f.body.as_ref())
                .map(|b| b.range.len())
                .max()
                .unwrap_or(0)
        );
        if !cli.no_facts
            && scan
                .custom_data(fork_instrument::facts::SECTION)
                .next()
                .is_some()
        {
            match scan.bind_fact_definitions() {
                Ok(bindings) => println!(
                    "facts-definitions-bound\t{}",
                    bindings.iter().filter(|(_, b)| !b.is_empty()).count()
                ),
                Err(error) => println!("facts-definitions-error\t{error:#}"),
            }
        }
        return Ok(());
    }

    if cli.contract_inventory {
        let inventory = fork_contract_inventory(&input)
            .with_context(|| format!("inventorying {input_name}"))?;
        println!("{inventory}");
        return Ok(());
    }
    if cli.artifact_identity {
        let identity = artifact_identity(&input)
            .with_context(|| format!("inspecting artifact identity: {input_name}"))?;
        println!("{identity}");
        return Ok(());
    }
    if cli.fork_capability_hex {
        let hex = fork_capability_section_hex(&input)
            .with_context(|| format!("reading fork capability: {input_name}"))?;
        println!("{hex}");
        return Ok(());
    }
    if cli.linked_frame_descriptor_hex {
        let hex = linked_frame_descriptor_section_hex(&input)
            .with_context(|| format!("reading linked-frame descriptor: {input_name}"))?;
        println!("{hex}");
        return Ok(());
    }
    if cli.legacy_asyncify_exports {
        let names = legacy_asyncify_exports(&input)
            .with_context(|| format!("inventorying exports: {input_name}"))?;
        for name in names {
            println!("{name}");
        }
        return Ok(());
    }
    if cli.reserved_env_imports {
        let imports = reserved_env_imports(&input)
            .with_context(|| format!("inventorying reserved imports: {input_name}"))?;
        for import in imports {
            println!("{}\t{}", import.kind, import.identity);
        }
        return Ok(());
    }

    if let Some(output) = &cli.output {
        if pipeline::is_prepared(input, &cli.entry, cli.checkpoint_entry.as_deref())? {
            return snapshot.publish(output, permissions);
        }
    }

    // Remove the SDK link step's shadow-stack checks first (see
    // `pipeline::unguard`); the pipeline adds them back once, last.
    let unguarded = pipeline::unguard(
        input,
        &cli.entry,
        cli.checkpoint_entry.as_deref(),
        &input_name,
        cli.max_output_bytes,
    )?;
    let source = unguarded.as_ref().unwrap_or(&snapshot);
    let input = source.bytes();
    let wasm_opt = pipeline::default_wasm_opt();
    let preoptimized = cli.pre_optimize.as_deref().map(|level| {
        pipeline::preoptimize(source, level, &wasm_opt, cli.max_output_bytes)
            .with_context(|| format!("pre-optimizing {input_name}"))
    }).transpose()?;
    let input = preoptimized.as_ref().map_or(input, |artifact| artifact.bytes());
    let opts = Options {
        entry_import: cli.entry,
        checkpoint_import: cli.checkpoint_entry,
        // `preoptimize` drops the facts and their code hash with the code they
        // described, so the sink analysis runs without either
        // (`SinkPolicy::linked_code`).
        sinks: !cli.no_sinks,
        facts: !cli.no_facts,
        effective_types: !cli.no_effective_types,
        side_modules: if cli.side_modules == "assume-all-entries-fork-returning" {
            fork_instrument::SideModules::AssumeAllEntriesForkReturning
        } else {
            fork_instrument::SideModules::TracedEntries
        },
        resume: if cli.resume == "on-demand" {
            fork_instrument::ResumeMode::OnDemand
        } else {
            fork_instrument::ResumeMode::Replay
        },
    };
    let post_optimize = match (opts.resume, cli.post_optimize.as_deref()) {
        (resume, None) => pipeline::default_post_optimize(resume),
        (fork_instrument::ResumeMode::OnDemand, Some(level)) if level != "none" => anyhow::bail!(
            "--post-optimize={level} needs --resume=replay: the resume map of on-demand \
             output names exact offsets in the instrumented code"
        ),
        (_, Some(level)) => level,
    };

    if cli.sink_report {
        let report =
            sink_report(input, &opts).with_context(|| format!("analyzing {input_name}"))?;
        println!("source\t{}", report.source.as_str());
        if let Some(f) = &report.facts {
            println!(
                "facts\tchunks {} definitions {} defined {} bound {} union {} signature-mismatch {}",
                f.chunks, f.definitions, f.defined, f.bound, f.bound_to_union, f.signature_mismatch
            );
        }
        if let Some(e) = &report.facts_error {
            println!("facts-error\t{e}");
        }
        for name in &report.instrumented {
            println!("A\t{name}");
        }
        for name in &report.boundaries {
            println!("B\t{name}");
        }
        for (function, chain) in fork_instrument::sink_explain(input, &opts, &cli.explain)? {
            match chain {
                None => println!("W\t{function}\t-\tnot instrumented or not found\t-"),
                Some(chain) => {
                    for (step, (name, edge)) in chain.iter().enumerate() {
                        let edge = if step + 1 == chain.len() { "-" } else { edge };
                        println!("W\t{function}\t{step}\t{name}\t{edge}");
                    }
                }
            }
        }
        return Ok(());
    }

    if cli.discover_only {
        let analysis = analyze(input, &opts).with_context(|| format!("analyzing {input_name}"))?;
        print_analysis_json(&analysis);
        return Ok(());
    }

    let output = cli.output.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "--output is required unless an analysis or contract-inspection mode is set"
        )
    })?;
    let original_store = if cli.bind_original {
        None
    } else {
        cli.original_store.or_else(|| {
            std::env::var_os("WASM_POSIX_BUILD_ORIGINAL_STORE").map(std::path::PathBuf::from)
        })
    };
    let original = if cli.bind_original {
        Some(fork_instrument::original_artifact::reference_for_original(
            snapshot.bytes(),
        )?)
    } else {
        original_store
            .as_ref()
            .map(|store| {
                fork_instrument::original_artifact::retain_original(
                    &snapshot,
                    store,
                    permissions.clone(),
                )
            })
            .transpose()?
    };
    if let (Some(store), Some(original)) = (&original_store, &original) {
        let output_path = output;
        let original_directory = std::fs::canonicalize(original.path(store).parent().unwrap())?;
        let output_directory = output_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        anyhow::ensure!(
            !std::fs::canonicalize(output_directory)?.starts_with(&original_directory),
            "output must be outside the immutable original-program store"
        );
    }
    if cli.retain_uninstrumented {
        let retained = fork_instrument::original_artifact::attach_original_reference(
            &snapshot,
            original.as_ref().expect("clap requires an original store"),
            cli.max_output_bytes,
        )?;
        return retained.publish(output, permissions);
    }
    let artifact = pipeline::run(
        input,
        &opts,
        pipeline::Settings {
            optimize: post_optimize,
            wasm_opt: &wasm_opt,
            keep_names: cli.keep_names,
            debug_map: cli.debug_map,
            debug_map_if_present: cli.debug_map_if_present,
            output_bytes: cli.max_output_bytes,
            original: original.as_ref(),
            require_facts: cli.require_facts,
        },
    )
    .with_context(|| format!("instrumenting {input_name}"))?;
    artifact.publish(output, permissions)
}

fn print_analysis_json(analysis: &fork_instrument::Analysis) {
    // Hand-rolled JSON to avoid a serde dependency for a tiny output.
    // Format is one-entry-per-line array of `{name, is_import}` objects.
    println!("{{");
    println!("  \"fork_path\": [");
    for (i, entry) in analysis.fork_path.iter().enumerate() {
        let comma = if i + 1 == analysis.fork_path.len() {
            ""
        } else {
            ","
        };
        println!(
            "    {{ \"name\": {}, \"is_import\": {} }}{}",
            json_string(&entry.name),
            entry.is_import,
            comma,
        );
    }
    println!("  ],");
    println!("  \"count\": {}", analysis.fork_path.len());
    println!("}}");
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
