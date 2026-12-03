//! `xtask autoconf-probes`: measure configure run-test results on Kandelo.
//!
//! An autoconf run-test compiles a small program and runs it to learn how the
//! target behaves ("does fchmodat work on a non-symlink?"). A cross build
//! cannot run the program, so autoconf and gnulib guess, and the guesses are
//! tuned for Linux and glibc. One such guess made gnulib replace `fchmodat`
//! with an emulation that needs Linux `O_PATH` symlink descriptors, which
//! broke `chmod -R` on Kandelo. Hand-written answers in `sdk/config.site`
//! were no better: several claimed behavior Kandelo did not have.
//!
//! This tool answers the run-tests by running them on Kandelo. For each
//! package in `sdk/autoconf-probes.toml` it stages the verified source,
//! removes every run-test answer from a copy of `sdk/config.site`, patches
//! `configure` so each `./conftest` execution goes through
//! `xtask autoconf-probes run-conftest`, and runs configure natively
//! (`--build` equal to `--host`). That client sends the program to
//! `scripts/autoconf-probe-server.ts`, which runs it on a booted kernel with
//! the canonical rootfs. The resulting `config.cache` holds measured values.
//!
//! Run it through `scripts/autoconf-probes.sh`.
//!
//! * `measure PACKAGE...` prints measured values beside config.site's.
//! * `update` rewrites the generated block in `sdk/config.site`.
//! * `check` fails when the generated block differs from a fresh measurement.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::repo_root;

const SERVER_ENV: &str = "KANDELO_AUTOCONF_PROBE_SERVER";
const BLOCK_BEGIN: &str = "# BEGIN xtask autoconf-probes (generated; do not edit by hand)";
const BLOCK_END: &str = "# END xtask autoconf-probes";

#[derive(Debug, Deserialize)]
struct ProbeManifest {
    package: Vec<ProbePackage>,
    /// Variables whose test differs between the gnulib versions in these
    /// packages, so no single answer is right for every package.
    #[serde(default)]
    version_dependent: Vec<VersionDependent>,
    /// Variables whose test passes or fails on timing (a background `sleep`
    /// racing the test), so a measurement under load can record a failure
    /// Kandelo does not have. The tool records none of them.
    #[serde(default)]
    timing_dependent: Vec<VersionDependent>,
}

#[derive(Debug, Deserialize)]
struct VersionDependent {
    name: String,
    #[allow(dead_code)] // Read by people; required so every entry says why.
    reason: String,
}

#[derive(Debug, Deserialize)]
struct ProbePackage {
    name: String,
    #[serde(default)]
    args: Vec<String>,
    /// Environment for configure, as the package's build script sets it. A
    /// value may name `${WASM_POSIX_DEP_<NAME>_DIR}` for a library the
    /// package declares in `depends_on`; the tool resolves that library for
    /// the arch being measured, as the package resolver does for a build.
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Arch {
    Wasm32,
    Wasm64,
}

impl Arch {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "wasm32" => Ok(Arch::Wasm32),
            "wasm64" => Ok(Arch::Wasm64),
            other => Err(format!("unknown arch {other:?} (wasm32 or wasm64)")),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Arch::Wasm32 => "wasm32",
            Arch::Wasm64 => "wasm64",
        }
    }
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(usage());
    };
    match sub.as_str() {
        "run-conftest" => run_conftest(rest),
        "measure" | "update" | "check" => {
            let opts = Options::parse(rest)?;
            let manifest = load_manifest()?;
            let results = measure_all(&manifest, &opts, sub == "measure")?;
            match sub.as_str() {
                "measure" => {
                    print_report(&results);
                    Ok(())
                }
                "update" => update_config_site(&manifest, &results),
                _ => check_config_site(&manifest, &results),
            }
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: xtask autoconf-probes measure [--arch wasm32|wasm64]... [--work DIR] [PACKAGE...]\n\
     \x20      xtask autoconf-probes update|check [--arch ...]... [--work DIR]\n\
     \x20      xtask autoconf-probes run-conftest PROGRAM [ARGS...]   (used by configure)"
        .to_string()
}

struct Options {
    arches: Vec<Arch>,
    work: PathBuf,
    packages: Vec<String>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut arches = Vec::new();
        let mut work = repo_root().join("target/autoconf-probes");
        let mut packages = Vec::new();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--arch" => arches.push(Arch::parse(it.next().ok_or("--arch needs a value")?)?),
                "--work" => work = PathBuf::from(it.next().ok_or("--work needs a value")?),
                flag if flag.starts_with('-') => return Err(format!("unknown flag {flag}\n{}", usage())),
                name => packages.push(name.to_string()),
            }
        }
        if arches.is_empty() {
            arches = vec![Arch::Wasm32, Arch::Wasm64];
        }
        Ok(Options { arches, work, packages })
    }
}

/// One package's measured run-test values for one arch.
struct Measurement {
    package: String,
    arch: Arch,
    values: BTreeMap<String, String>,
    messages: BTreeMap<String, String>,
    /// Run-test variables configure still guessed while running natively.
    unmeasured: BTreeMap<String, String>,
}

fn load_manifest() -> Result<ProbeManifest, String> {
    let path = repo_root().join("sdk/autoconf-probes.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn measure_all(manifest: &ProbeManifest, opts: &Options, subset_allowed: bool) -> Result<Vec<Measurement>, String> {
    let selected: Vec<&ProbePackage> = if opts.packages.is_empty() {
        manifest.package.iter().collect()
    } else {
        if !subset_allowed {
            return Err("update and check measure every manifest package".into());
        }
        opts.packages
            .iter()
            .map(|name| {
                manifest
                    .package
                    .iter()
                    .find(|p| &p.name == name)
                    .ok_or_else(|| format!("{name} is not listed in sdk/autoconf-probes.toml"))
            })
            .collect::<Result<_, _>>()?
    };
    fs::create_dir_all(&opts.work).map_err(|e| format!("create {}: {e}", opts.work.display()))?;
    let wrapper = build_probe_wrapper(&opts.work)?;
    // Fetch every archive and resolve every dependency once, before the
    // arches run side by side.
    let mut dependency_env = BTreeMap::new();
    for package in &selected {
        package_archive(package, &opts.work)?;
        for arch in &opts.arches {
            match resolve_dependency_env(package, *arch)? {
                Some(env) => {
                    dependency_env.insert((package.name.clone(), *arch), env);
                }
                None => eprintln!(
                    "autoconf-probes: {} is not measured for {}: a dependency it stages is not built for that arch",
                    package.name,
                    arch.name()
                ),
            }
        }
    }
    let dependency_env = &dependency_env;
    // Each arch gets its own kernel and server: configure is mostly serial
    // compile work, so the arches overlap well.
    let per_arch: Vec<Result<Vec<Measurement>, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = opts
            .arches
            .iter()
            .map(|arch| {
                let selected = &selected;
                let wrapper = &wrapper;
                scope.spawn(move || -> Result<Vec<Measurement>, String> {
                    let mut server = ProbeServer::start(wrapper)?;
                    let mut results = Vec::new();
                    for package in selected {
                        let Some(env) = dependency_env.get(&(package.name.clone(), *arch)) else {
                            continue;
                        };
                        eprintln!("autoconf-probes: measuring {} ({})", package.name, arch.name());
                        match measure_package(package, *arch, env, &opts.work, &server.url) {
                            Ok(measurement) => results.push(measurement),
                            // `measure` is exploratory: report and go on.
                            // `update` and `check` need every package.
                            Err(error) if subset_allowed => {
                                eprintln!("autoconf-probes: {} ({}): {error}", package.name, arch.name())
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    server.stop();
                    Ok(results)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("measurement thread panicked".into()))).collect()
    });
    let mut results = Vec::new();
    for outcome in per_arch {
        results.extend(outcome?);
    }
    Ok(results)
}

/// The `WASM_POSIX_DEP_<NAME>_DIR` variables a package's `env` names, each
/// set to its library resolved for `arch` (`xtask build-deps resolve`), and
/// the package's `env` with those references expanded. `None` when one of
/// those libraries does not declare `arch` in its `arches`: the package is
/// then measured only on the arches its dependencies are built for, and
/// its answers apply only there.
fn resolve_dependency_env(package: &ProbePackage, arch: Arch) -> Result<Option<BTreeMap<String, String>>, String> {
    let manifest = crate::pkg_manifest::DepsManifest::load(
        &repo_root().join("packages/registry").join(&package.name).join("package.toml"),
    )?;
    let mut env = BTreeMap::new();
    for value in package.env.values() {
        for variable in dependency_references(value)? {
            if env.contains_key(&variable) {
                continue;
            }
            let dependency = manifest
                .depends_on
                .iter()
                .find(|dep| dependency_dir_variable(&dep.name) == variable)
                .ok_or_else(|| {
                    format!("{}: ${{{variable}}} names no library in its depends_on", package.name)
                })?;
            let dependency_manifest = crate::pkg_manifest::DepsManifest::load(
                &repo_root().join("packages/registry").join(&dependency.name).join("package.toml"),
            )?;
            if !dependency_manifest.target_arches.iter().any(|a| a.as_str() == arch.name()) {
                return Ok(None);
            }
            let xtask = std::env::current_exe().map_err(|e| format!("locate xtask: {e}"))?;
            let output = Command::new(xtask)
                .args(["build-deps", "resolve", &dependency.name, "--arch", arch.name()])
                .current_dir(repo_root())
                .stderr(Stdio::inherit())
                .output()
                .map_err(|e| format!("resolve {}: {e}", dependency.name))?;
            if !output.status.success() {
                return Err(format!("resolve {} for {} failed ({})", dependency.name, arch.name(), output.status));
            }
            let prefix = String::from_utf8(output.stdout)
                .map_err(|_| format!("resolve {}: prefix is not UTF-8", dependency.name))?
                .trim()
                .to_owned();
            env.insert(variable, prefix);
        }
    }
    let mut expanded = env.clone();
    for (name, value) in &package.env {
        let mut value = value.clone();
        for (variable, prefix) in &env {
            value = value.replace(&format!("${{{variable}}}"), prefix);
        }
        expanded.insert(name.clone(), value);
    }
    Ok(Some(expanded))
}

fn dependency_dir_variable(name: &str) -> String {
    format!("WASM_POSIX_DEP_{}_DIR", name.to_uppercase().replace('-', "_"))
}

/// Every `${WASM_POSIX_DEP_<NAME>_DIR}` in a value. Any other `${...}` is an
/// error: the tool expands nothing else.
fn dependency_references(value: &str) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let end = rest[start..].find('}').ok_or_else(|| format!("unclosed ${{ in {value:?}"))?;
        let name = &rest[start + 2..start + end];
        if !(name.starts_with("WASM_POSIX_DEP_") && name.ends_with("_DIR")) {
            return Err(format!("{value:?}: only ${{WASM_POSIX_DEP_<NAME>_DIR}} is expanded"));
        }
        found.push(name.to_owned());
        rest = &rest[start + end + 1..];
    }
    Ok(found)
}

/// The verified source archive for a package, fetched into the work cache.
fn package_archive(package: &ProbePackage, work: &Path) -> Result<(PathBuf, String), String> {
    let manifest = crate::pkg_manifest::DepsManifest::load(
        &repo_root().join("packages/registry").join(&package.name).join("package.toml"),
    )?;
    let archives = work.join("archives");
    fs::create_dir_all(&archives).map_err(|e| format!("create {}: {e}", archives.display()))?;
    let archive = crate::source_archive_cache::fetch_verified_archive(
        &archives,
        &manifest.source.url,
        &manifest.source.sha256,
    )?;
    Ok((archive, manifest.source.url))
}

/// The guest helper that recreates configure's fixtures and execs the probe.
fn build_probe_wrapper(work: &Path) -> Result<PathBuf, String> {
    let source = repo_root().join("scripts/autoconf-probe-wrap.c");
    let output = work.join("autoconf-probe-wrap.wasm");
    let status = Command::new("wasm32posix-cc")
        .arg("-O2")
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .status()
        .map_err(|e| format!("run wasm32posix-cc (run inside scripts/dev-shell.sh): {e}"))?;
    if !status.success() {
        return Err(format!("compile {} failed", source.display()));
    }
    Ok(output)
}

struct ProbeServer {
    child: Child,
    url: String,
}

impl ProbeServer {
    fn start(wrapper: &Path) -> Result<Self, String> {
        let root = repo_root();
        let mut child = Command::new("node")
            .args(["--experimental-wasm-exnref", "--import", "tsx/esm", "scripts/autoconf-probe-server.ts"])
            .current_dir(&root)
            .env("KANDELO_PROBE_WRAPPER", wrapper)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("start autoconf-probe-server: {e}"))?;
        let stdout = child.stdout.take().ok_or("probe server has no stdout")?;
        let mut lines = BufReader::new(stdout).lines();
        let port = loop {
            match lines.next() {
                Some(Ok(line)) => {
                    if let Some(port) = line.strip_prefix("autoconf-probe-server listening ") {
                        break port.trim().to_string();
                    }
                }
                _ => {
                    let _ = child.kill();
                    return Err("autoconf-probe-server exited before it was ready".into());
                }
            }
        };
        // Keep draining the server's stdout so it never blocks on a full pipe.
        std::thread::spawn(move || for _ in lines {});
        Ok(ProbeServer { child, url: format!("http://127.0.0.1:{port}/") })
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ProbeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn measure_package(
    package: &ProbePackage,
    arch: Arch,
    env: &BTreeMap<String, String>,
    work: &Path,
    server_url: &str,
) -> Result<Measurement, String> {
    let root = repo_root();
    let (archive, source_url) = package_archive(package, work)?;
    let dir = work.join(format!("{}-{}", package.name, arch.name()));
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
    }
    crate::source_extract::extract_verified_archive(&archive, &source_url, &dir)?;

    // A configure script may run others in subdirectories (libiconv's
    // libcharset, gettext's tools); every one needs its probes routed.
    let runner = std::env::current_exe().map_err(|e| format!("locate xtask: {e}"))?;
    let runner = format!("{} autoconf-probes run-conftest", shell_quote(&runner.to_string_lossy()));
    let mut run_vars = BTreeMap::new();
    for configure_path in configure_scripts(&dir)? {
        let configure = fs::read(&configure_path).map_err(|e| format!("read {}: {e}", configure_path.display()))?;
        let configure = String::from_utf8_lossy(&configure).into_owned();
        run_vars.extend(run_test_variables(&configure));
        fs::write(&configure_path, route_conftest_runs(&configure, &runner))
            .map_err(|e| format!("write {}: {e}", configure_path.display()))?;
    }

    let site = fs::read_to_string(root.join("sdk/config.site")).map_err(|e| format!("read config.site: {e}"))?;
    let site_path = dir.join(".autoconf-probes-config.site");
    fs::write(&site_path, measurement_site(&site, &run_vars.keys().cloned().collect())?)
        .map_err(|e| format!("write {}: {e}", site_path.display()))?;

    let triple = format!("{}-unknown-linux-musl", arch.name());
    let log_path = dir.join(".autoconf-probes-configure.log");
    let log = fs::File::create(&log_path).map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let status = Command::new(format!("{}posix-configure", arch.name()))
        .arg(format!("--build={triple}"))
        .arg("-C")
        .args(&package.args)
        .current_dir(&dir)
        .envs(env)
        .env("CONFIG_SITE", &site_path)
        .env(SERVER_ENV, server_url)
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .status()
        .map_err(|e| format!("run {}posix-configure: {e}", arch.name()))?;
    if !status.success() {
        return Err(format!(
            "{} configure failed ({status}); see {}",
            package.name,
            log_path.display()
        ));
    }
    let cache = fs::read_to_string(dir.join("config.cache")).map_err(|e| format!("read config.cache: {e}"))?;
    let cached = parse_config_cache(&cache);
    let mut values = BTreeMap::new();
    let mut messages = BTreeMap::new();
    let mut unmeasured = BTreeMap::new();
    for (var, message) in run_vars {
        if let Some(value) = cached.get(&var) {
            // Some macros still guess when run natively, for example when the
            // test needs a locale the image does not have. A guess is not a
            // measurement, so it stays out of the generated block.
            if value.contains("guessing") || value.starts_with("assume") || value.contains("cross-compiling") {
                unmeasured.insert(var, value.clone());
                continue;
            }
            values.insert(var.clone(), value.clone());
            messages.insert(var, message);
        }
    }
    Ok(Measurement { package: package.name.clone(), arch, values, messages, unmeasured })
}

/// Every generated configure script in a source tree (the top-level one
/// first). Only files that look like Autoconf output count.
fn configure_scripts(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let mut entries: Vec<_> = fs::read_dir(&current)
            .map_err(|e| format!("list {}: {e}", current.display()))?
            .filter_map(|e| e.ok())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && entry.file_name() == "configure" {
                let head = fs::read(&path).map(|b| b.into_iter().take(4096).collect::<Vec<_>>()).unwrap_or_default();
                if String::from_utf8_lossy(&head).contains("Generated by GNU Autoconf") {
                    found.push(path);
                }
            }
        }
    }
    found.sort_by_key(|p| (p.components().count(), p.clone()));
    if found.first().map(|p| p.parent() == Some(dir)) != Some(true) {
        return Err(format!("{} has no top-level Autoconf configure script", dir.display()));
    }
    Ok(found)
}

/// Cache variables whose value comes from a run-test, with the "checking"
/// message that introduces each. Generated configure scripts wrap every
/// `AC_CACHE_CHECK` body in `if test ${VAR+y}`, and a run-test body calls
/// `ac_fn_c_try_run`.
fn run_test_variables(configure: &str) -> BTreeMap<String, String> {
    let lines: Vec<&str> = configure.lines().collect();
    let mut out = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        if !(line.contains("ac_fn_c_try_run \"$LINENO\"") || line.contains("ac_fn_cxx_try_run \"$LINENO\"")) {
            continue;
        }
        for back in (index.saturating_sub(400)..=index).rev() {
            let candidate = lines[back].trim_start();
            let Some(rest) = candidate.strip_prefix("if test ${") else { continue };
            let Some(var) = rest.strip_suffix("+y}") else { continue };
            if !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            let message = (back.saturating_sub(3)..=back)
                .rev()
                .find_map(|m| {
                    let text = lines[m];
                    let start = text.find("checking ")? + "checking ".len();
                    let end = text[start..].find("... ")?;
                    Some(text[start..start + end].to_string())
                })
                .unwrap_or_default();
            out.insert(var.to_string(), message);
            break;
        }
    }
    out
}

/// Route every shell execution of `./conftest` through `runner`. Mentions in
/// C source (`execl ("./conftest", ...)`, `fopen ("./conftest.data")`) and
/// file operations (`rm -f ./conftest.sh`) keep their meaning.
fn route_conftest_runs(configure: &str, runner: &str) -> String {
    let mut out = String::with_capacity(configure.len() + 4096);
    let bytes = configure.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if configure[i..].starts_with("./conftest") {
            let before = if i == 0 { b'\n' } else { bytes[i - 1] };
            let rest = &configure[i + "./conftest".len()..];
            let suffixed = ["$ac_exeext", "$ac_cv_exeext", "$EXEEXT"].iter().any(|s| rest.starts_with(s));
            let bare = matches!(before, b' ' | b'(') && rest.starts_with([';', ' ']);
            if suffixed || bare {
                out.push_str(runner);
                out.push(' ');
            }
        }
        let ch = configure[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The config.site a measurement runs with: no generated block (its answers
/// are what is being measured) and no hand-written answer to a run-test.
fn measurement_site(site: &str, run_vars: &BTreeSet<String>) -> Result<String, String> {
    let (before, _, after) = split_config_site(site)?;
    Ok(without_variables(&format!("{before}{after}"), run_vars))
}

/// config.site with every assignment to the given variables removed.
fn without_variables(site: &str, vars: &BTreeSet<String>) -> String {
    site.lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            let name: String = trimmed.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            !(trimmed[name.len()..].starts_with('=') && vars.contains(&name))
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// Parse `config.cache` lines of the forms `var=${var=value}` and `var=value`.
fn parse_config_cache(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let Some((name, rest)) = line.split_once('=') else { continue };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let prefix = format!("${{{name}=");
        let raw = match rest.strip_prefix(&prefix).and_then(|r| r.strip_suffix('}')) {
            Some(inner) => inner,
            None => rest,
        };
        out.insert(name.to_string(), unquote_shell(raw));
    }
    out
}

fn unquote_shell(raw: &str) -> String {
    let raw = raw.trim();
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        raw[1..raw.len() - 1].replace("'\\''", "'")
    } else if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

fn shell_quote(value: &str) -> String {
    if value.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Measured values per variable and arch, agreed across packages.
#[derive(Debug)]
struct Merged {
    values: BTreeMap<String, BTreeMap<Arch, String>>,
    arches: BTreeSet<Arch>,
}

impl Merged {
    /// Variables with a measured value on every measured arch. Only these
    /// replace hand-written answers: a variable one arch never computes (its
    /// configure takes another path there) keeps its fallback for that arch,
    /// which the generated block, placed first in config.site, cannot hide.
    fn fully_measured(&self) -> BTreeSet<String> {
        self.values
            .iter()
            .filter(|(_, per_arch)| self.arches.iter().all(|a| per_arch.contains_key(a)))
            .map(|(var, _)| var.clone())
            .collect()
    }
}

/// Values agreed across packages, per arch. Packages that measure one
/// variable differently run different tests under one name (newer gnulib
/// revised several); that is an error unless the manifest lists the variable
/// as version-dependent, and then the variable is left out entirely.
fn merged(
    results: &[Measurement],
    version_dependent: &BTreeSet<String>,
    timing_dependent: &BTreeSet<String>,
) -> Result<Merged, String> {
    let mut out: BTreeMap<String, BTreeMap<Arch, (String, String)>> = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    let mut errors = Vec::new();
    let mut arches = BTreeSet::new();
    for m in results {
        arches.insert(m.arch);
        for (var, value) in &m.values {
            if timing_dependent.contains(var) {
                continue;
            }
            let slot = out.entry(var.clone()).or_default();
            match slot.get(&m.arch) {
                Some((existing, from)) if existing != value => {
                    if conflicts.insert(var.clone()) && !version_dependent.contains(var) {
                        errors.push(format!(
                            "{var} ({}) measured {existing:?} in {from} but {value:?} in {}",
                            m.arch.name(),
                            m.package
                        ));
                    }
                }
                Some(_) => {}
                None => {
                    slot.insert(m.arch, (value.clone(), m.package.clone()));
                }
            }
        }
    }
    for var in version_dependent {
        if !conflicts.contains(var) {
            errors.push(format!(
                "{var} is listed as version-dependent but every package now measures it alike; remove it from sdk/autoconf-probes.toml"
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    let values = out
        .into_iter()
        .filter(|(var, _)| !conflicts.contains(var))
        .map(|(var, per_arch)| (var, per_arch.into_iter().map(|(a, (v, _))| (a, v)).collect()))
        .collect();
    Ok(Merged { values, arches })
}

fn print_report(results: &[Measurement]) {
    let site = fs::read_to_string(repo_root().join("sdk/config.site")).unwrap_or_default();
    let seeds = parse_config_cache(&site);
    for m in results {
        println!("== {} ({})", m.package, m.arch.name());
        for (var, value) in &m.values {
            let seeded = seeds.get(var).map(String::as_str).unwrap_or("-");
            let flag = if seeded == value { "same" } else { "DIFF" };
            println!("{flag}\t{var}\tconfig.site={seeded}\tmeasured={value}\t{}", m.messages[var]);
        }
        for (var, value) in &m.unmeasured {
            println!("UNMEASURED\t{var}\t{value}");
        }
    }
}

/// The generated config.site block for these measurements.
fn render_block(merged: &BTreeMap<String, BTreeMap<Arch, String>>) -> String {
    let assign = |var: &str, value: &str| format!("{var}=${{{var}={}}}\n", shell_quote_value(value));
    let mut common = String::new();
    let mut only32 = String::new();
    let mut only64 = String::new();
    for (var, per_arch) in merged {
        let v32 = per_arch.get(&Arch::Wasm32);
        let v64 = per_arch.get(&Arch::Wasm64);
        match (v32, v64) {
            (Some(a), Some(b)) if a == b => common.push_str(&assign(var, a)),
            (a, b) => {
                if let Some(a) = a {
                    only32.push_str(&assign(var, a));
                }
                if let Some(b) = b {
                    only64.push_str(&assign(var, b));
                }
            }
        }
    }
    let mut block = String::new();
    block.push_str(BLOCK_BEGIN);
    block.push('\n');
    block.push_str(
        "# Answers to configure run-tests, measured by running each test program on\n\
         # Kandelo with `scripts/autoconf-probes.sh update` (sdk/autoconf-probes.toml).\n\
         # Run `scripts/autoconf-probes.sh check` after a kernel or libc change.\n",
    );
    // A shell branch may not be empty, so a target with no values of its
    // own gets no branch.
    let arch_test = |op: &str| format!("if [ \"${{WASM_POSIX_TARGET_ARCH:-wasm32}}\" {op} \"wasm64\" ]; then\n");
    match (only32.is_empty(), only64.is_empty()) {
        (true, true) => {}
        (false, false) => {
            block.push_str(&arch_test("="));
            block.push_str(&indent(&only64));
            block.push_str("else\n");
            block.push_str(&indent(&only32));
            block.push_str("fi\n");
        }
        (true, false) => {
            block.push_str(&arch_test("="));
            block.push_str(&indent(&only64));
            block.push_str("fi\n");
        }
        (false, true) => {
            block.push_str(&arch_test("!="));
            block.push_str(&indent(&only32));
            block.push_str("fi\n");
        }
    }
    block.push_str(&common);
    block.push_str(BLOCK_END);
    block.push('\n');
    block
}

fn indent(text: &str) -> String {
    text.lines().map(|l| format!("    {l}\n")).collect()
}

fn shell_quote_value(value: &str) -> String {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:,".contains(c)) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Split config.site into (before, generated block, after).
fn split_config_site(site: &str) -> Result<(String, String, String), String> {
    let begin = site.find(BLOCK_BEGIN).ok_or("sdk/config.site has no generated autoconf-probes block")?;
    let end_rel = site[begin..].find(BLOCK_END).ok_or("sdk/config.site block is not terminated")?;
    let end = begin + end_rel + BLOCK_END.len();
    let end = site[end..].find('\n').map_or(site.len(), |n| end + n + 1);
    Ok((site[..begin].to_string(), site[begin..end].to_string(), site[end..].to_string()))
}

/// Measured variables must have one source: the generated block.
fn check_no_hand_seeds(before: &str, after: &str, vars: &BTreeSet<String>) -> Result<(), String> {
    let mut hand: Vec<String> = parse_config_cache(&format!("{before}{after}"))
        .into_keys()
        .filter(|name| vars.contains(name))
        .collect();
    hand.sort();
    if hand.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "sdk/config.site also seeds measured run-test variables by hand: {}",
            hand.join(", ")
        ))
    }
}

/// Package recipes must not override a measured answer: a build script's
/// exported cache variable beats config.site, so a stale copy would hide the
/// measured value from that package. (A recipe that writes its own site file
/// and points CONFIG_SITE at it bypasses config.site entirely; that is a
/// different mechanism and is not checked here.)
fn check_no_recipe_overrides(vars: &BTreeSet<String>) -> Result<(), String> {
    let registry = repo_root().join("packages/registry");
    let mut found = Vec::new();
    let mut packages: Vec<_> = fs::read_dir(&registry)
        .map_err(|e| format!("list {}: {e}", registry.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    packages.sort();
    for package in packages {
        let Ok(files) = fs::read_dir(&package) else { continue };
        let mut scripts: Vec<_> = files
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "sh"))
            .collect();
        scripts.sort();
        for script in scripts {
            let Ok(text) = fs::read_to_string(&script) else { continue };
            for (number, line) in text.lines().enumerate() {
                let Some(trimmed) = line.trim_start().strip_prefix("export ") else { continue };
                let trimmed = trimmed.trim_start();
                let name: String = trimmed.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                if trimmed[name.len()..].starts_with('=') && vars.contains(&name) {
                    let relative = script.strip_prefix(repo_root()).unwrap_or(&script);
                    found.push(format!("{}:{}: {name}", relative.display(), number + 1));
                }
            }
        }
    }
    if found.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "package build scripts set measured run-test variables; remove them so config.site's answer applies:\n  {}",
            found.join("\n  ")
        ))
    }
}

fn version_dependent_names(manifest: &ProbeManifest) -> BTreeSet<String> {
    manifest.version_dependent.iter().map(|v| v.name.clone()).collect()
}

fn timing_dependent_names(manifest: &ProbeManifest) -> BTreeSet<String> {
    manifest.timing_dependent.iter().map(|v| v.name.clone()).collect()
}

fn update_config_site(manifest: &ProbeManifest, results: &[Measurement]) -> Result<(), String> {
    let path = repo_root().join("sdk/config.site");
    let site = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let merged = merged(results, &version_dependent_names(manifest), &timing_dependent_names(manifest))?;
    let (before, _, after) = split_config_site(&site)?;
    let vars = merged.fully_measured();
    check_no_hand_seeds(&before, &after, &vars)?;
    check_no_recipe_overrides(&vars)?;
    fs::write(&path, format!("{before}{}{after}", render_block(&merged.values)))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    eprintln!("autoconf-probes: wrote {} measured values to {}", merged.values.len(), path.display());
    Ok(())
}

fn check_config_site(manifest: &ProbeManifest, results: &[Measurement]) -> Result<(), String> {
    let path = repo_root().join("sdk/config.site");
    let site = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let merged = merged(results, &version_dependent_names(manifest), &timing_dependent_names(manifest))?;
    let (before, block, after) = split_config_site(&site)?;
    let vars = merged.fully_measured();
    check_no_hand_seeds(&before, &after, &vars)?;
    check_no_recipe_overrides(&vars)?;
    let expected = render_block(&merged.values);
    if expected == block {
        eprintln!("autoconf-probes: sdk/config.site matches {} measured values", merged.values.len());
        return Ok(());
    }
    let old: BTreeSet<&str> = block.lines().collect();
    let new: BTreeSet<&str> = expected.lines().collect();
    let mut report = String::from("sdk/config.site no longer matches Kandelo's measured run-test results:\n");
    for line in old.difference(&new) {
        report.push_str(&format!("  - {line}\n"));
    }
    for line in new.difference(&old) {
        report.push_str(&format!("  + {line}\n"));
    }
    report.push_str("Fix the behavior or run `scripts/autoconf-probes.sh update` and review the change.");
    Err(report)
}

// ── run-conftest: the client configure invokes for each test program ──────

#[derive(Serialize)]
struct ProbeRequest {
    program: String,
    args: Vec<String>,
    entries: Vec<ProbeEntry>,
    env: Vec<String>,
    stdin: String,
}

#[derive(Serialize)]
struct ProbeEntry {
    kind: &'static str,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}

#[derive(Deserialize)]
struct ProbeAnswer {
    status: i64,
    stdout: String,
    stderr: String,
    files: BTreeMap<String, String>,
}

fn run_conftest(args: &[String]) -> Result<(), String> {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let (program, program_args) = args.split_first().ok_or("run-conftest needs a program")?;
    let url = std::env::var(SERVER_ENV).map_err(|_| format!("{SERVER_ENV} is not set"))?;

    // Fork-using probes need the same instrumentation as fork-using packages;
    // it leaves other programs unchanged.
    let instrumented = format!("{program}.kandelo-probe.wasm");
    let status = Command::new("bash")
        .arg(repo_root().join("scripts/run-wasm-fork-instrument.sh"))
        .arg(program)
        .arg("-o")
        .arg(&instrumented)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("run fork instrumenter: {e}"))?;
    let program_path = if status.success() { instrumented.clone() } else { program.clone() };
    let program_bytes = fs::read(&program_path).map_err(|e| format!("read {program_path}: {e}"))?;
    let _ = fs::remove_file(&instrumented);

    let mut entries = Vec::new();
    let mut seen_inodes = BTreeMap::new();
    let mut names: Vec<String> = fs::read_dir(".")
        .map_err(|e| format!("list cwd: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| (n.starts_with("conftest") || n == "confdefs.h") && n != "conftest" && !n.ends_with(".kandelo-probe.wasm"))
        .collect();
    names.sort();
    for name in names {
        collect_entry(Path::new(&name), &mut entries, &mut seen_inodes, &engine)?;
    }

    let env: Vec<String> = std::env::vars()
        .filter(|(k, _)| {
            k.starts_with("LC_")
                || matches!(k.as_str(), "LANG" | "LANGUAGE" | "TZ" | "POSIXLY_CORRECT")
                || k.starts_with("CONFTEST_")
        })
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let mut stdin = Vec::new();
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let _ = std::io::stdin().read_to_end(&mut stdin);
    }
    let request = ProbeRequest {
        program: engine.encode(&program_bytes),
        args: program_args.to_vec(),
        entries,
        env,
        stdin: engine.encode(&stdin),
    };
    let body = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    let response = ureq::post(&url)
        .timeout(std::time::Duration::from_secs(300))
        .send_string(&body)
        .map_err(|e| format!("autoconf-probe-server: {e}"))?;
    let answer: ProbeAnswer = serde_json::from_reader(response.into_reader()).map_err(|e| e.to_string())?;
    for (name, data) in &answer.files {
        let bytes = engine.decode(data).map_err(|e| e.to_string())?;
        fs::write(name, bytes).map_err(|e| format!("write {name}: {e}"))?;
    }
    std::io::stdout().write_all(&engine.decode(&answer.stdout).map_err(|e| e.to_string())?).ok();
    std::io::stderr().write_all(&engine.decode(&answer.stderr).map_err(|e| e.to_string())?).ok();
    let _ = std::io::stdout().flush();
    // A probe killed by a signal reports 128+N, as a shell would; a timeout
    // (status < 0) reports 126 so configure treats it as a failure.
    let code = if answer.status < 0 { 126 } else { answer.status.min(255) as i32 };
    std::process::exit(code);
}

fn collect_entry(
    path: &Path,
    entries: &mut Vec<ProbeEntry>,
    seen_inodes: &mut BTreeMap<(u64, u64), String>,
    engine: &base64::engine::GeneralPurpose,
) -> Result<(), String> {
    use base64::Engine as _;
    use std::os::unix::fs::MetadataExt;
    let name = path.to_string_lossy().into_owned();
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {name}: {e}"))?;
    let mode = meta.mode() & 0o7777;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path).map_err(|e| format!("readlink {name}: {e}"))?;
        entries.push(ProbeEntry { kind: "symlink", name, mode: None, data: None, target: Some(target.to_string_lossy().into_owned()) });
    } else if meta.is_dir() {
        entries.push(ProbeEntry { kind: "dir", name: name.clone(), mode: Some(mode), data: None, target: None });
        let mut children: Vec<_> = fs::read_dir(path)
            .map_err(|e| format!("list {name}: {e}"))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        children.sort();
        for child in children {
            collect_entry(&child, entries, seen_inodes, engine)?;
        }
    } else if meta.is_file() {
        let key = (meta.dev(), meta.ino());
        if let Some(first) = seen_inodes.get(&key) {
            entries.push(ProbeEntry { kind: "hardlink", name, mode: None, data: None, target: Some(first.clone()) });
        } else {
            seen_inodes.insert(key, name.clone());
            let data = fs::read(path).map_err(|e| format!("read {name}: {e}"))?;
            entries.push(ProbeEntry { kind: "file", name, mode: Some(mode), data: Some(engine.encode(data)), target: None });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn dependency_references_name_only_resolver_dirs() {
        assert_eq!(
            dependency_references("-L${WASM_POSIX_DEP_NCURSES_DIR}/lib -lncursesw").unwrap(),
            vec!["WASM_POSIX_DEP_NCURSES_DIR".to_owned()]
        );
        assert_eq!(dependency_references("-lncursesw").unwrap(), Vec::<String>::new());
        assert!(dependency_references("${HOME}/lib").is_err());
        assert!(dependency_references("${WASM_POSIX_DEP_NCURSES_DIR").is_err());
        assert_eq!(dependency_dir_variable("libxml2-utils"), "WASM_POSIX_DEP_LIBXML2_UTILS_DIR");
    }
    #[test]
    fn finds_run_test_variables_and_messages() {
        let configure = r#"
{ printf '%s\n' "$as_me:${as_lineno-$LINENO}: checking whether fchmodat works" >&5
printf %s "checking whether fchmodat works... " >&6; }
if test ${gl_cv_func_fchmodat_works+y}
then :
  printf %s "(cached) " >&6
else case e in #(
  e) if test "$cross_compiling" = yes
then :
  gl_cv_func_fchmodat_works="guessing no"
else
if ac_fn_c_try_run "$LINENO"
then :
  gl_cv_func_fchmodat_works=yes
fi
printf %s "checking for unistd.h... " >&6; }
if test ${ac_cv_header_unistd_h+y}
then :
  :
fi
"#;
        let vars = run_test_variables(configure);
        assert_eq!(vars.len(), 1);
        assert_eq!(vars["gl_cv_func_fchmodat_works"], "whether fchmodat works");
    }

    #[test]
    fn routes_only_shell_executions_of_conftest() {
        let input = "if { ac_try='./conftest$ac_exeext'\n\
                     x=`./conftest$ac_exeext -`\n\
                     (LC_ALL=fr LC_TIME= ./conftest; exit)\n\
                     return execl (\"./conftest\", \"./conftest\", \"child\", NULL);\n\
                     rm -f ./conftest.sh\n";
        let out = route_conftest_runs(input, "RUN");
        assert!(out.contains("ac_try='RUN ./conftest$ac_exeext'"));
        assert!(out.contains("x=`RUN ./conftest$ac_exeext -`"));
        assert!(out.contains("LC_TIME= RUN ./conftest; exit"));
        assert!(out.contains("execl (\"./conftest\""));
        assert!(out.contains("rm -f ./conftest.sh"));
    }

    #[test]
    fn parses_cache_and_filters_site() {
        let cache = "gl_cv_a=${gl_cv_a=yes}\ngl_cv_b=${gl_cv_b='no (mishandles large arguments)'}\nac_cv_c='x'\\''y'\n";
        let parsed = parse_config_cache(cache);
        assert_eq!(parsed["gl_cv_a"], "yes");
        assert_eq!(parsed["gl_cv_b"], "no (mishandles large arguments)");
        assert_eq!(parsed["ac_cv_c"], "x'y");
        let site = "# comment\ngl_cv_a=${gl_cv_a=yes}\nac_cv_func_x=${ac_cv_func_x=yes}\n";
        let filtered = without_variables(site, &["gl_cv_a".to_string()].into_iter().collect());
        assert_eq!(filtered, "# comment\nac_cv_func_x=${ac_cv_func_x=yes}\n");
    }

    #[test]
    fn renders_arch_specific_values_inside_a_conditional() {
        let mut merged = BTreeMap::new();
        merged.insert("gl_cv_same".to_string(), BTreeMap::from([(Arch::Wasm32, "yes".to_string()), (Arch::Wasm64, "yes".to_string())]));
        merged.insert("gl_cv_size".to_string(), BTreeMap::from([(Arch::Wasm32, "4".to_string()), (Arch::Wasm64, "8".to_string())]));
        merged.insert("gl_cv_text".to_string(), BTreeMap::from([(Arch::Wasm32, "yes (0)".to_string()), (Arch::Wasm64, "yes (0)".to_string())]));
        let block = render_block(&merged);
        assert!(block.contains("    gl_cv_size=${gl_cv_size=8}\nelse\n    gl_cv_size=${gl_cv_size=4}\nfi\n"));
        assert!(block.contains("gl_cv_same=${gl_cv_same=yes}\n"));
        assert!(block.contains("gl_cv_text=${gl_cv_text='yes (0)'}\n"));
        let parsed = parse_config_cache(&block);
        assert_eq!(parsed["gl_cv_text"], "yes (0)");
        let (before, found, after) = split_config_site(&format!("a=1\n{block}b=2\n")).unwrap();
        assert_eq!((before.as_str(), found.as_str(), after.as_str()), ("a=1\n", block.as_str(), "b=2\n"));
        // A measurement drops the whole block, so its arch conditional
        // cannot be left with empty branches.
        let site = format!("a=1\n{block}gl_cv_size=${{gl_cv_size=9}}\nb=2\n");
        let run_vars: BTreeSet<String> = ["gl_cv_size".to_string()].into_iter().collect();
        assert_eq!(measurement_site(&site, &run_vars).unwrap(), "a=1\nb=2\n");
    }

    #[test]
    fn rejects_disagreeing_packages() {
        let results = vec![
            Measurement { package: "a".into(), arch: Arch::Wasm32, values: BTreeMap::from([("v".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new() },
            Measurement { package: "b".into(), arch: Arch::Wasm32, values: BTreeMap::from([("v".to_string(), "no".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new() },
        ];
        let none = BTreeSet::new();
        assert!(merged(&results, &none, &none).unwrap_err().contains("measured \"yes\" in a but \"no\" in b"));
        let listed: BTreeSet<String> = ["v".to_string()].into_iter().collect();
        assert!(merged(&results, &listed, &none).unwrap().values.is_empty());
        // A timing-dependent variable is never recorded, whatever it measured.
        assert!(merged(&results, &none, &listed).unwrap().values.is_empty());
        let agreeing = vec![Measurement { package: "a".into(), arch: Arch::Wasm32, values: BTreeMap::from([("v".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new() }];
        assert!(merged(&agreeing, &listed, &none).unwrap_err().contains("remove it from sdk/autoconf-probes.toml"));
    }

    #[test]
    fn rendered_block_has_no_empty_shell_branch() {
        let per_arch = |pairs: &[(Arch, &str)]| -> BTreeMap<Arch, String> {
            pairs.iter().map(|(a, v)| (*a, v.to_string())).collect()
        };
        let only64 = BTreeMap::from([("v".to_string(), per_arch(&[(Arch::Wasm64, "yes")]))]);
        let block = render_block(&only64);
        assert!(block.contains("= \"wasm64\" ]; then\n    v=${v=yes}\nfi\n"), "{block}");
        assert!(!block.contains("else"));
        let only32 = BTreeMap::from([("v".to_string(), per_arch(&[(Arch::Wasm32, "no")]))]);
        let block = render_block(&only32);
        assert!(block.contains("!= \"wasm64\" ]; then\n    v=${v=no}\nfi\n"), "{block}");
        for block in [render_block(&only64), render_block(&only32)] {
            let status = Command::new("sh").arg("-n").arg("-c").arg(&block).status().unwrap();
            assert!(status.success(), "{block}");
        }
    }

    #[test]
    fn only_values_on_every_arch_count_as_fully_measured() {
        let results = vec![
            Measurement { package: "a".into(), arch: Arch::Wasm32, values: BTreeMap::from([("both".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new() },
            Measurement { package: "a".into(), arch: Arch::Wasm64, values: BTreeMap::from([("both".to_string(), "yes".to_string()), ("only64".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new() },
        ];
        let merged = merged(&results, &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(merged.fully_measured(), ["both".to_string()].into_iter().collect());
    }
}
