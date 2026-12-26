//! xtask — repo-local utilities.
//!
//! Subcommands:
//!   wasm-indirect-call-report  Report resolvable indirect-call type mismatches in linked Wasm.
//!   dump-abi              Regenerate `abi/snapshot.json` from authoritative sources.
//!   bundle-program        Zip-bundle one program's binary + runtime + LICENSE.
//!   build-deps            Wasm library dep-graph resolver (see docs/dependency-management.md).
//!   compute-cache-key-sha Print a package's cache-key sha (64 hex chars) to stdout.
//!                         Args: --package <dir> --arch <wasm32|wasm64>. Used by the
//!                         pre-flight workflow to skip already-published
//!                         matrix entries.
//!   workspace-closure-sha Print a content digest (64 hex chars) over the union
//!                         of one or more workspace crates' cargo dependency
//!                         closures. Args: --crates <a,b,c>, and for a side
//!                         module also --recipe <repo-relative build script>,
//!                         which folds the recipe's own digest in. For a build
//!                         artifact with no resolver `build.toml` (so it has
//!                         no `cargo:<crate>` cache-key input), this gives the
//!                         same drift-proof, cargo-metadata-derived freshness
//!                         coverage. Every `crates/*/build-wasm.sh` stamps the
//!                         key this prints; nothing may compute part of that
//!                         key itself, or the stamp and the checks that read it
//!                         stop describing the same thing. --list prints the
//!                         paths the digest reads instead (closure and recipe).
//!   sort-package-matrix   Order a package matrix so selected package dependencies
//!                         appear before their dependents.
//!   partition-package-matrix
//!                         Select an exact root closure and partition it into
//!                         dependency-safe parallel build levels.
//!   package-dependency-artifacts
//!                         Print workflow artifact names for selected direct
//!                         package dependencies of one package matrix entry.
//!   archive-extract-member
//!                         Stream one exact regular package-archive member to
//!                         a new output file without exposing partial bytes.
//!   local-build           Resolve and source-build a package closure locally.
//!                         `plan --set <file> --status [--json]` is a
//!                         read-only dry run listing each node as cached or
//!                         will-run, with an estimated duration from recorded
//!                         timings, so a caller knows before starting whether
//!                         the build takes seconds or tens of minutes. `run`
//!                         appends scheduler events as JSON lines to
//!                         `$KANDELO_LOCAL_BUILD_EVENTS` when set, so
//!                         `scripts/agent-job status` can report progress,
//!                         and records per-node and per-run durations under
//!                         `<source cache root>/timings/` to feed that
//!                         estimate.
//!   bootstrap             One-command hermetic build: fork-instrument host
//!                         tool, then the local-build engine over the whole
//!                         supported set, then the TypeScript host build.
//!                         Backs `./run.sh setup`.
//!   clean                 Remove one package's or product's compiled cache,
//!                         mirror, and product artifacts, and print the
//!                         graph-derived cascade of nodes it also
//!                         invalidates (e.g. cleaning a package a VFS
//!                         product embeds also invalidates that product).
//!                         Backs `./run.sh clean <target>`.
//!   verify-fresh          Pre-test freshness check: fails loud if the one
//!                         local kernel artifact (local-binaries/source-only-v1/
//!                         kernel.wasm) declares a stale ABI version
//!                         relative to the source tree. Backs `./run.sh test`.
//!   runtime-workarounds check|list|run
//!                         Registry of workarounds for outside runtime/toolchain defects:
//!                         `check` keeps source tags and tests/runtime-workarounds entries
//!                         consistent, `run` runs the self-judging reproductions, and
//!                         `list` prints the weekly report.
//!   test-failures         Import failures and anomalies from runner reports as JSON.
//!   deqp-glsl-corpus      Stage dEQP's GLES 2 and 3 shader corpora (data/gles{2,3}/shaders/
//!                         *.test from the pinned graphics-cts source) into a
//!                         directory for crates/kandelo-glsl/tests/deqp_corpus.rs.
//!   khronos-headers       Check the SDK's Khronos GL/EGL headers against
//!                         their provenance manifest (`check`), or derive
//!                         them again from the pinned registries
//!                         (`verify-upstream`, network).
//!   set-build-commit      Stamp `[build].commit = <sha>` into one
//!                         `packages/registry/<name>/package.toml`. Used by the
//!                         publish flow to record source provenance.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

mod direct_wasm;
mod khronos_headers;
mod vfs_image_build;
mod vfs_image_describe;
mod vfs_products;
mod archive_extract_member;
mod artifact_policy;
mod autoconf_probes;
mod audit_fork_optimization;
mod build_deps;
mod build_stamp;
mod bundle_program;
#[cfg(unix)]
mod cache_gc;
#[cfg(unix)]
mod cache_key_lock;
mod cargo_closure;
mod deqp_glsl_corpus;
mod determinism_check;
mod dump_abi;
mod guest_build;
mod host_tool_probe;
mod image_family;
mod local_abi_identity;
mod local_build;
mod local_build_disk_guard;
mod local_build_executor;
mod local_build_timing;
mod mariadb_test;
mod package_archive_limits;
mod package_matrix;
mod package_source;
mod php_test;
mod partial_image;
mod shell_optional;
mod perf_program;
mod pkg_manifest;
mod program_env_imports;
mod program_extensions;
mod group_memory_scan;
mod wasm_indirect_call_report;
mod package_imports;
mod recipe_tree_guard;
mod remote_fetch;
mod resolve_artifacts;
mod root_js_deps;
mod runtime_workarounds;
mod source_archive_cache;
mod source_extract;
mod side_module_imports;
mod stamp_abi_contract;
mod check_rust_development;
mod supported_program_baseline;
mod test_failures;
mod update_pkg_manifest;
mod util;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let sub = match args.next() {
        Some(s) => s,
        None => {
            eprintln!("usage: xtask <subcommand> [args...]");
            eprintln!(
                "subcommands: vfs, wasm-indirect-call-report, dump-abi, check-program-env-imports, bundle-program, build-deps, compute-cache-key-sha, workspace-closure-sha, vfs-image, sort-package-matrix, partition-package-matrix, package-dependency-artifacts, package-source, artifact-policy, image-family stage, php-test prepare-fixtures|stage, mariadb-test stage|curated-names|stage-stock|stage-results, archive-extract-member, set-build-commit, local-build, check-determinism, bootstrap, clean, cache-gc, verify-fresh, check-rust-development, audit-fork-optimization, perf-program, test-failures, deqp-glsl-corpus, khronos-headers check|verify-upstream, runtime-workarounds check|list|run, autoconf-probes measure|update|check"
            );
            return ExitCode::from(2);
        }
    };
    let rest: Vec<String> = args.collect();
    if matches!(
        sub.as_str(),
        "bootstrap"
            | "local-build"
            | "partial-image"
            | "build-deps"
            | "bundle-program"
            | "stamp-abi-contract"
            | "vfs"
            | "vfs-image"
    ) {
        if let Err(error) = supported_program_baseline::check(&repo_root()) {
            eprintln!("xtask: {error}");
            return ExitCode::from(1);
        }
    }
    if sub == "vfs" {
        return vfs_products::run(rest);
    }
    let result = match sub.as_str() {
        "vfs-image" => vfs_image_describe::run(&rest),
        "dump-abi" => dump_abi::run(rest),
        "check-program-env-imports" => program_env_imports::run(rest),
        "program-extensions" => program_extensions::run(rest),
        "wasm-indirect-call-report" => wasm_indirect_call_report::run(&rest),
        "group-memory-scan" => group_memory_scan::run(&rest),
        "check-package-imports" => package_imports::run(rest),
        "bundle-program" => bundle_program::run(rest),
        "build-deps" => build_deps::run(rest),
        "audit-fork-optimization" => audit_fork_optimization::run(&rest),
        "perf-program" => perf_program::run(&rest),
        "compute-cache-key-sha" => build_deps::run_compute_cache_key_sha(rest),
        "workspace-closure-sha" => cargo_closure::run_workspace_closure_sha(rest),
        "sort-package-matrix" => package_matrix::run_sort(rest),
        "partition-package-matrix" => package_matrix::run_partition(rest),
        "package-dependency-artifacts" => package_matrix::run_dependency_artifacts(rest),
        "package-source" => package_source::run(rest),
        "artifact-policy" => artifact_policy::run(rest),
        "guest-build" => guest_build::run(rest),
        "resolve-artifacts" => resolve_artifacts::run(rest),
        "check-artifact-closures" => resolve_artifacts::run_check(rest),
        "php-test" => php_test::run(rest),
        "mariadb-test" => mariadb_test::run(rest),
        "image-family" => image_family::run(rest),
        "archive-extract-member" => archive_extract_member::run(rest),
        "set-build-commit" => update_pkg_manifest::run(rest),
        "local-build" => local_build::run(rest),
        "check-determinism" => determinism_check::run(rest),
        "bootstrap" => local_build::run_bootstrap(rest),
        "partial-image" => partial_image::run(rest),
        "clean" => local_build::run_clean(rest),
        #[cfg(unix)]
        "cache-gc" => cache_gc::run(rest),
        "stamp-abi-contract" => stamp_abi_contract::run(&rest),
        "check-rust-development" => check_rust_development::run(&rest),
        "side-module-imports" => side_module_imports::run(&rest),
        "abi-program-digest" => stamp_abi_contract::run_print(&rest),
        "check-program-baseline" => supported_program_baseline::run(&rest),
        "runtime-workarounds" => runtime_workarounds::run(rest),
        "verify-fresh" => local_build::run_verify_fresh(rest),
        "test-failures" => test_failures::run(rest),
        "deqp-glsl-corpus" => deqp_glsl_corpus::run(rest),
        "khronos-headers" => khronos_headers::run(rest),
        "autoconf-probes" => autoconf_probes::run(rest),
        other => {
            eprintln!("xtask: unknown subcommand {other:?}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask {sub}: {e}");
            ExitCode::from(1)
        }
    }
}

thread_local! {
    static REPO_ROOT_OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) struct RepoRootOverrideGuard {
    // The guard resets thread-local state and therefore must be dropped on the
    // same thread that installed it.
    _not_send: PhantomData<Rc<()>>,
}

impl Drop for RepoRootOverrideGuard {
    fn drop(&mut self) {
        REPO_ROOT_OVERRIDE.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

pub(crate) fn install_repo_root_override(root: PathBuf) -> Result<RepoRootOverrideGuard, String> {
    REPO_ROOT_OVERRIDE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Err("xtask repository-root override is already installed".to_string());
        }
        *slot = Some(root);
        Ok(())
    })?;
    // WHY: the override belongs to one build-deps command, not ambient process
    // state. Restoring it on every return (including unwinding) keeps unit tests
    // and future in-process callers from inheriting another command's identity.
    Ok(RepoRootOverrideGuard {
        _not_send: PhantomData,
    })
}

pub fn repo_root() -> PathBuf {
    if let Some(root) = REPO_ROOT_OVERRIDE.with(|slot| slot.borrow().clone()) {
        return root;
    }
    // CARGO_MANIFEST_DIR points to tools/xtask/; go up two levels.
    let manifest = env!("CARGO_MANIFEST_DIR");
    Path::new(manifest)
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf()
}

pub type JsonMap = BTreeMap<String, serde_json::Value>;
