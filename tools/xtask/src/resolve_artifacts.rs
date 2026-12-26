//! `xtask resolve-artifacts` and `xtask check-artifact-closures`: the commands
//! around `crates/artifact-resolver`.
//!
//! `resolve-artifacts --batch` reads `{"requests": [...]}` from standard input
//! and writes `{"answers": [...]}` in the same order. A request is one of
//!
//! - `{"resolve": "programs/bash/bash.wasm"}`
//! - `{"lazyUrl": "binaries/programs/git/git.wasm"}`, an address in an image
//! - `{"original": {"path", "package", "executable"}}`, the program a resolved
//!   one was instrumented from
//!
//! and an answer is `{"path"}` (with `sha256` and `size` under the source-only
//! policy), `{"original"}` (null when the package keeps none), `{"missing"}`
//! when nothing carries the artifact, or `{"error"}`.
//!
//! One run is one batch and one view of the trees, and nothing outlives it.
//! That is a choice, not a limit of the design. Starting this program takes
//! 6-8 ms, and what a program lookup costs is bringing the program index up to
//! date (over a second), so a process that stays resident would save little and
//! need starting, stopping, noticing changed files, and a channel that
//! synchronous callers can block on. Reconsider it when the index check is
//! cheap enough for the start to show, or for a caller with many lookups it
//! cannot send together. Callers only see `host/src/binary-resolver.ts`.

use std::io::Read;
use std::path::{Path, PathBuf};

use artifact_resolver::{Artifact, Environment, OriginalProgram, ResolveError, Resolver};
use serde::{Deserialize, Serialize};

use crate::build_deps::{self, Registry};

const USAGE: &str = "usage: xtask resolve-artifacts [--source-repo-root <path>] \
    <--batch | --browser-rootfs | --check-candidates PATH... | PATH...>";

const POLICY: &str = "WASM_POSIX_RESOLUTION_POLICY";
const SOURCE_ONLY_ROOT: &str = "WASM_POSIX_SOURCE_ONLY_BINARY_ROOT";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    requests: Vec<Request>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Request {
    Resolve(String),
    LazyUrl(String),
    Original { path: String, package: String, executable: PathBuf },
}

#[derive(Serialize)]
struct Answers {
    answers: Vec<Answer>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Answer {
    Artifact(Artifact),
    Original { original: Option<OriginalProgram> },
    Missing { missing: String },
    Error { error: String },
}

impl From<ResolveError> for Answer {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::Missing(missing) => Self::Missing { missing },
            ResolveError::Failed(error) => Self::Error { error },
        }
    }
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let (_guard, args) = take_source_root(args)?;
    let resolver = resolver()?;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--batch"] => run_batch(&resolver),
        ["--browser-rootfs"] => print_all(&[browser_rootfs(&resolver)]),
        ["--check-candidates", paths @ ..] if !paths.is_empty() => {
            for path in paths {
                if resolver.has_candidate(path)? {
                    return Ok(());
                }
            }
            Err(format!("No artifact candidate for {}", paths.join(" or ")))
        }
        paths if !paths.is_empty() && !paths[0].starts_with('-') => {
            print_all(&paths.iter().map(|path| resolver.resolve(path)).collect::<Vec<_>>())
        }
        _ => Err(USAGE.into()),
    }
}

fn take_source_root(
    mut args: Vec<String>,
) -> Result<(Option<crate::RepoRootOverrideGuard>, Vec<String>), String> {
    if args.first().is_none_or(|arg| arg != "--source-repo-root") {
        return Ok((None, args));
    }
    if args.len() < 2 {
        return Err("--source-repo-root requires a path".into());
    }
    let root = build_deps::validate_source_repo_root(Path::new(&args[1]))?;
    args.drain(..2);
    Ok((Some(crate::install_repo_root_override(root)?), args))
}

/// A resolver for the trees and policy the environment selects.
pub(crate) fn resolver() -> Result<Resolver<'static>, String> {
    let start = std::env::var_os("WASM_POSIX_BINARY_RESOLVER_REPO_ROOT")
        .map_or_else(crate::repo_root, PathBuf::from);
    let repo_root = checkout_above(&start)?;
    let registry_root = repo_root.clone();
    let environment = Environment {
        repo_root,
        cache_root: build_deps::default_cache_root(),
        source_only_root: source_only_root()?,
        standalone_modules: crate::local_build::standalone_modules(),
    };
    Ok(Resolver::new(environment, move || {
        build_deps::ensure_program_package_indexes_in_context(&Registry::from_env(&registry_root))
            .map_err(|error| format!("Failed to generate the program package index: {error}"))
    }))
}

fn checkout_above(start: &Path) -> Result<PathBuf, String> {
    let canonical =
        std::fs::canonicalize(start).map_err(|error| format!("{}: {error}", start.display()))?;
    let is_checkout = |directory: &&Path| {
        let read = |name: &str| std::fs::read_to_string(directory.join(name)).unwrap_or_default();
        let package: serde_json::Value =
            serde_json::from_str(&read("package.json")).unwrap_or_default();
        package["name"] == "kandelo"
            && read("Cargo.toml").lines().any(|line| line.trim_start().starts_with("[workspace]"))
    };
    canonical.ancestors().find(is_checkout).map(Path::to_path_buf).ok_or_else(|| {
        format!("No Kandelo checkout at or above {}", start.display())
    })
}

/// The tree the source-only policy serves from, when that policy is on. It
/// must be named by its canonical path, so the build that wrote it and the
/// reader mean the same directory.
fn source_only_root() -> Result<Option<PathBuf>, String> {
    if std::env::var_os(POLICY).is_none_or(|policy| policy != artifact_resolver::SOURCE_ONLY_TREE) {
        return Ok(None);
    }
    let root = std::env::var_os(SOURCE_ONLY_ROOT)
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| format!("source-only-v1 requires {SOURCE_ONLY_ROOT}"))?;
    let invalid = |detail: String| format!("Invalid {SOURCE_ONLY_ROOT} {}: {detail}", root.display());
    if !root.is_absolute() {
        return Err(invalid("must be absolute".into()));
    }
    let canonical = std::fs::canonicalize(&root).map_err(|error| invalid(error.to_string()))?;
    if canonical.as_os_str() != root.as_os_str() {
        return Err(invalid(format!("canonical path is {}", canonical.display())));
    }
    if !root.is_dir() {
        return Err(invalid("is not a directory".into()));
    }
    Ok(Some(root))
}

fn run_batch(resolver: &Resolver) -> Result<(), String> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).map_err(|error| format!("read requests: {error}"))?;
    let batch: Batch =
        serde_json::from_str(&input).map_err(|error| format!("parse requests: {error}"))?;
    let answers = batch.requests.iter().map(|request| answer(resolver, request)).collect();
    let json = serde_json::to_string(&Answers { answers }).map_err(|error| error.to_string())?;
    println!("{json}");
    Ok(())
}

fn answer(resolver: &Resolver, request: &Request) -> Answer {
    let artifact = match request {
        Request::Resolve(path) => resolver.resolve(path),
        Request::LazyUrl(url) => resolver.resolve_lazy(url),
        Request::Original { path, package, executable } => {
            return match resolver.original(path, package, executable) {
                Ok(original) => Answer::Original { original },
                Err(error) => Answer::Error { error },
            };
        }
    };
    artifact.map_or_else(Answer::from, Answer::Artifact)
}

/// One path per line, or nothing when any of them cannot be served.
fn print_all(resolved: &[Result<Artifact, ResolveError>]) -> Result<(), String> {
    let mut lines = String::new();
    for artifact in resolved {
        let path = &artifact.as_ref().map_err(ToString::to_string)?.path;
        lines += path.to_str().ok_or_else(|| format!("{} is not UTF-8", path.display()))?;
        lines.push('\n');
    }
    print!("{lines}");
    Ok(())
}

/// The package's image, or one a script put at the root of a tree.
fn browser_rootfs(resolver: &Resolver) -> Result<Artifact, ResolveError> {
    match resolver.resolve("programs/wasm32/rootfs.kandelo-disk") {
        Err(ResolveError::Missing(_)) => resolver.resolve("rootfs.kandelo-disk"),
        answer => answer,
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClosureReport {
    ok: usize,
    not_built: Vec<String>,
    failed: Vec<ClosureFailure>,
}

#[derive(Serialize)]
struct ClosureFailure {
    pkg: String,
    error: String,
}

/// `check-artifact-closures [--json]`: whether every built package resolves,
/// so a suite does not find out minutes in that a targeted rebuild left part
/// of a package behind. A package with no files anywhere is not built, which
/// is no defect; a suite that needs it says so itself.
pub fn run_check(args: Vec<String>) -> Result<(), String> {
    let json = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => false,
        ["--json"] => true,
        _ => return Err("usage: xtask check-artifact-closures [--json]".into()),
    };
    let resolver = resolver()?;
    let mut report = ClosureReport::default();
    for (name, arch) in resolver.packages()? {
        let pkg = format!("{name}/{arch}");
        match resolver.resolve_package(&name, &arch) {
            Ok(_) => report.ok += 1,
            Err(ResolveError::Missing(_)) => report.not_built.push(pkg),
            Err(ResolveError::Failed(error)) => report.failed.push(ClosureFailure { pkg, error }),
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?);
    } else {
        println!(
            "artifact closures: {} ok, {} failed, {} not built",
            report.ok,
            report.failed.len(),
            report.not_built.len()
        );
        for ClosureFailure { pkg, error } in &report.failed {
            println!("  {pkg}: {error}");
        }
    }
    if report.failed.is_empty() {
        return Ok(());
    }
    Err("tests that load these packages will fail the same way. Rebuild each whole package with \
         `./run.sh setup`; a targeted rebuild can leave the rest of it behind"
        .into())
}
