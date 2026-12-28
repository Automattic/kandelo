//! Preparing a program for fork: what `wasm-fork-instrument <in> -o <out>`
//! does, as a library.
//!
//! The pipeline is: remove the link step's shadow-stack checks from a module
//! that participates in fork, instrument it, run `wasm-opt` over a replay
//! result, validate it, insert the checks once more, and attach the resume
//! map of an on-demand result. The CLI (`src/main.rs`)
//! runs it with its options; the SDK driver (`crates/kandelo-cc`) runs
//! [`prepare_executable`] when it links a fork-capable program for a Kandelo
//! guest. Both call this one implementation, so a program the driver
//! prepares is byte-identical to the CLI's output for the same input.
use anyhow::{Context, Result};
use crate::{
    Options,
    artifact_io::MappedArtifact,
    debug_info::Rewrite as _,
    native,
    original_artifact::{OriginalReference, attach_original_reference},
};
use std::ffi::{OsStr, OsString};

mod optimize;
pub use optimize::SKIP_CONSTRAINT_ANALYSIS;

/// The CLI's default bound on its input snapshot and on every artifact it
/// writes (`--max-input-bytes`, `--max-output-bytes`).
pub const DEFAULT_ARTIFACT_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// The CLI's default `--post-optimize` level. On-demand output is final as
/// the instrumenter writes it: its resume map names exact offsets.
pub fn default_post_optimize(resume: crate::ResumeMode) -> &'static str {
    match resume {
        crate::ResumeMode::Replay => "Os",
        crate::ResumeMode::OnDemand => "none",
    }
}

/// The `wasm-opt` the CLI runs: `$WASM_OPT`, else `wasm-opt` on `PATH`.
pub fn default_wasm_opt() -> OsString {
    std::env::var_os("WASM_OPT").unwrap_or_else(|| "wasm-opt".into())
}

/// Prepare a linked executable as `wasm-fork-instrument <input> -o <output>`
/// does with its default options, which run no optimizer.
///
/// The CLI's only other input is `$WASM_POSIX_BUILD_ORIGINAL_STORE`, which
/// this never reads: it retains no original program. A module that does not
/// participate in fork comes back unchanged.
pub fn prepare_executable(input: &[u8]) -> Result<Vec<u8>> {
    let options = Options::default();
    let unguarded = unguard(input, &options.entry_import, "the linked program", DEFAULT_ARTIFACT_BYTES)?;
    let input = unguarded.as_ref().map_or(input, |artifact| artifact.bytes());
    let artifact = run(
        input,
        &options,
        Settings {
            optimize: default_post_optimize(options.resume),
            wasm_opt: OsStr::new("wasm-opt"),
            keep_names: false,
            debug_map: false,
            debug_map_if_present: false,
            output_bytes: DEFAULT_ARTIFACT_BYTES,
            original: None,
            require_facts: false,
        },
    )?;
    Ok(artifact.bytes().to_vec())
}

/// Remove the link step's shadow-stack checks from a module that takes part
/// in fork through `entry`; `None` when it does not or has none.
///
/// The SDK link step guards a program it does not expect to be
/// instrumented, such as one that maps side modules, or a side module.
/// Optimizing after instrumentation would rewrite those checks past
/// recognition, and the transform would add a second check after each.
/// Remove them first; [`run`] adds them back once, last. Removing them moves
/// code, and DWARF with it, so a source map built from that DWARF stays
/// right. `name` names the input in diagnostics.
pub fn unguard(input: &[u8], entry: &str, name: &str, limit: u64) -> Result<Option<MappedArtifact>> {
    if !native::participates(input, entry)? {
        return Ok(None);
    }
    stack_check::unguard(input)
        .map_err(|error| anyhow::anyhow!(error))
        .with_context(|| format!("removing link-time shadow-stack checks from {name}"))?
        .map(|plain| {
            if let Some(reason) = &plain.dwarf_removed {
                eprintln!("wasm-fork-instrument: removed DWARF from {name}: {reason}");
            }
            MappedArtifact::snapshot(std::io::Cursor::new(plain.module), limit)
        })
        .transpose()
}

pub fn preoptimize(
    input: &MappedArtifact,
    level: &str,
    wasm_opt: &OsStr,
    limit: u64,
) -> Result<MappedArtifact> {
    let (artifact, _) = optimize::run(input, level, wasm_opt, true, limit, None, true)?;
    native::validate(artifact.bytes()).context("validating pre-optimized module")?;
    Ok(artifact)
}

pub struct Settings<'a> {
    pub optimize: &'a str,
    pub wasm_opt: &'a OsStr,
    pub keep_names: bool,
    pub debug_map: bool,
    pub debug_map_if_present: bool,
    pub output_bytes: u64,
    pub original: Option<&'a OriginalReference>,
    pub require_facts: bool,
}

/// Instrument, optimize, validate and guard `input`, which [`unguard`] has
/// already prepared.
pub fn run(
    input: &[u8],
    options: &Options,
    settings: Settings<'_>,
) -> Result<MappedArtifact> {
    let limits = native::Limits {
        output_bytes: settings.output_bytes,
        ..Default::default()
    };
    let output = if settings.debug_map {
        native::instrument_with_debug(input, options, limits, Default::default())?
    } else if settings.debug_map_if_present {
        native::instrument_with_optional_debug(input, options, limits, Default::default())?
    } else {
        native::instrument(input, options, limits)?
    };
    if settings.require_facts {
        anyhow::ensure!(
            output.decision.source == crate::PlanSource::Facts
                && output.decision.facts.as_ref().is_some_and(|facts| facts.bound > 0),
            "fork instrumentation requires compiler facts with linked function bindings (source {}): {}",
            output.decision.source.as_str(),
            output.decision.facts_error.as_deref().unwrap_or(
                "preserve linked code, function names and compiler facts until instrumentation"
            ),
        );
    }
    if let Some(error) = &output.decision.facts_error {
        eprintln!(
            "wasm-fork-instrument: compiler facts not used ({error}); using bounded native baseline"
        );
    }
    if options.side_modules == crate::SideModules::TracedEntries
        && output.decision.dynamic_linker
        && !output.decision.side_module
        && output.decision.source == crate::PlanSource::Closure
    {
        // WHY: the flag is the default, so ignoring it silently would hide
        // that this program was instrumented for every side-module entry.
        eprintln!(
            "wasm-fork-instrument: --side-modules=traced-entries does not apply (source {}); \
             instrumenting for every side-module entry",
            output.decision.source.as_str()
        );
    }
    let mut artifact = output.bytes;
    let mut source_map = output.source_map;
    let mut resume_map = output.resume_map;
    let instrumented = output.decision.participates;
    let optimized = instrumented && settings.optimize != "none";
    anyhow::ensure!(
        !(optimized && options.resume == crate::ResumeMode::OnDemand),
        "on-demand resume output cannot be optimized after instrumentation: its resume map \
         names exact offsets in the instrumented code"
    );
    if optimized {
        (artifact, source_map) = optimize::run(
            &artifact,
            settings.optimize,
            settings.wasm_opt,
            settings.keep_names,
            settings.output_bytes,
            source_map.as_ref(),
            false,
        )?;
    }
    if optimized {
        native::validate(artifact.bytes())
            .context("validating output before atomic publication")?;
    }
    // Body-only: libc already defined the guard symbols. Adding an import
    // here would shift the indices fork instrumentation just recorded. An
    // SDK link already guarded a program that cannot fork; the pass keeps
    // those checks and leaves such a module unchanged.
    match stack_check::guard(artifact.bytes(), false) {
        Ok(Some(guarded)) => {
            if let Some(reason) = &guarded.dwarf_removed {
                eprintln!(
                    "wasm-fork-instrument: removed DWARF, which could not be moved with the \
                     shadow-stack check: {reason}"
                );
            }
            // The checks move every later instruction; the maps must move too.
            if let Some(map) = &mut resume_map {
                map.translate(|offset| guarded.offsets.translate(offset));
            }
            if let Some(map) = &source_map {
                let limits = crate::debug_info::Limits::default();
                source_map = Some(
                    crate::debug_info::SourceMap::read(map.bytes(), limits)?
                        .translate(
                            |offset| guarded.offsets.translate(offset),
                            limits.section_bytes as u64,
                        )
                        .context("moving the source map with the shadow-stack guard")?,
                );
            }
            artifact = MappedArtifact::snapshot(
                std::io::Cursor::new(guarded.module),
                settings.output_bytes,
            )
            .context("capturing shadow-stack guard output")?;
            native::validate(artifact.bytes()).context("validating shadow-stack guard")?;
        }
        Ok(None) => {}
        Err(error) => {
            return Err(anyhow::anyhow!(error).context("shadow-stack guard"));
        }
    }
    if let Some(map) = &resume_map {
        let (attached, moved) = crate::resume_map::attach(
            &artifact,
            map,
            settings.keep_names,
            settings.output_bytes,
            &crate::artifact_io::TemporarySpoolStorage,
        )?;
        artifact = attached;
        // The narrowed table moves the code, so the source map moves too.
        if let Some(map) = &source_map {
            let limits = crate::debug_info::Limits::default();
            source_map = Some(
                crate::debug_info::SourceMap::read(map.bytes(), limits)?
                    .translate(|offset| moved.apply(offset), limits.section_bytes as u64)
                    .context("moving the source map with the functions table")?,
            );
        }
    }
    if let Some(original) = settings.original {
        artifact = attach_original_reference(&artifact, original, settings.output_bytes)?;
    }
    if let Some(map) = source_map {
        artifact = crate::debug_info::attach_map(
            &artifact,
            map.bytes(),
            Default::default(),
            settings.output_bytes,
        )?;
    }
    Ok(artifact)
}
