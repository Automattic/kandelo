//! Binaryen never receives the destination path. Copy its result into a new
//! immutable snapshot before validation, so an open optimizer handle cannot
//! change bytes after they are inspected or published.
use anyhow::{Context, Result, ensure};
use crate::artifact_io::MappedArtifact;
use std::{ffi::OsStr, path::Path, process::Command};

/// [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] Binaryen 133
/// runs its new `constraint-analysis` pass at -O3, -O4, -Os and -Oz, and the
/// pass aborts on code LLVM 23 emits (FFmpeg's `ff_spatial_dwt`). The fix,
/// WebAssembly/binaryen#9258, is in no release yet. The pass also had a run
/// of wrong-code fixes before 133, and it measured no worthwhile size or
/// speed win on Kandelo's programs, so Kandelo skips it. Re-enabling it is
/// a separate, re-measured decision: see
/// tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS/entry.md and
/// "Revisit Binaryen's constraint-analysis pass" in
/// docs/future-improvements.md. The SDK's post-link wasm-opt carries the same
/// flag (crates/kandelo-cc/src/driver.rs).
///
/// wasm-opt accepts `--skip-pass` with a pass name it does not know, so the
/// flag is harmless with a Binaryen that lacks the pass and at levels that
/// do not schedule it.
pub const SKIP_CONSTRAINT_ANALYSIS: &str = "--skip-pass=constraint-analysis";

/// Run `executable` (a Binaryen `wasm-opt`) at `level` over `input`, before it
/// is instrumented. The names stay, for the instrumenter's diagnostics.
pub(super) fn run(
    input: &MappedArtifact,
    level: &str,
    executable: &OsStr,
    limit: u64,
) -> Result<MappedArtifact> {
    let mut source = tempfile::NamedTempFile::new().context("creating private optimizer input")?;
    crate::preopt::prepare(input.bytes(), &mut source)?;
    let output = tempfile::NamedTempFile::new().context("creating private optimizer output")?;
    let status = Command::new(executable)
        .arg(source.path())
        .arg(format!("-{level}"))
        // [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] at every level.
        .arg(SKIP_CONSTRAINT_ANALYSIS)
        .args(["--partial-inlining-ifs=0", "--no-stack-ir", "-g", "-o"])
        .arg(output.path())
        .status()
        .with_context(|| format!(
            "running {} for fork instrumentation (Binaryen is required; run inside scripts/dev-shell.sh or set WASM_OPT)",
            Path::new(executable).display()))?;
    ensure!(
        status.success(),
        "{} -{level} failed on private optimizer input ({status})",
        Path::new(executable).display()
    );
    Ok(MappedArtifact::read(output.path(), limit)?.0)
}
