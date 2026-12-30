//! `xtask autoconf-probes`: measure configure answers on Kandelo.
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
//! removes every run-test answer and every SDK fact (below) from a copy of
//! `sdk/config.site`, patches `configure` so each `./conftest` execution goes
//! through `xtask autoconf-probes run-conftest`, and runs configure natively
//! (`--build` equal to `--host`). That client sends the program to
//! `scripts/autoconf-probe-server.ts`, which runs it on a booted kernel with
//! the canonical rootfs. The resulting `config.cache` holds measured values.
//!
//! The same configure runs also compute SDK facts live: header presence
//! (`ac_cv_header_*`), function availability (`ac_cv_func_*`, "what links"),
//! and type sizes and alignments (`ac_cv_sizeof_*`, `ac_cv_alignof_*`). A
//! header or function answer counts only when it is "yes" and the bare SDK
//! gives the same answer (the header file is in the compiler's include path;
//! the function links with no library but the SDK's), so an answer that came
//! from the package's own headers, flags or libraries is left out. A "no" is
//! left out as well: a package's dependencies can supply what the bare SDK
//! lacks. A fact one package measures differently from another is left out
//! too.
//!
//! The generated block records a digest of what the measurement ran on: the
//! kernel, libc, SDK and Node host, the probe harness, and the hand-written
//! config.site answers the measurement still sees (`measurement_inputs_digest`).
//! A measured "no" is true of that Kandelo and may not be of a later one, so
//! `check-sdk` fails once those inputs change, until the block is measured
//! again.
//!
//! config.site never answers "no" for a header or function the bare SDK lacks
//! anyway. Configure finds that absence itself, cheaply in a cross build, and
//! a preset "no" would override what a package supplies: a dependency's
//! header or library, an opt-in SDK library such as `-lkandelo-mprotect`, or a
//! declared fiction. The only "no" left is a `hand_answer` for a function the
//! bare SDK links but Kandelo does not provide (`process_vm_readv`).
//!
//! Run it through `scripts/autoconf-probes.sh`.
//!
//! * `measure PACKAGE...` prints measured values beside config.site's.
//! * `update` rewrites the generated block in `sdk/config.site`.
//! * `check` fails when the generated block differs from a fresh measurement
//!   or a hand-written answer disagrees with Kandelo.
//! * `check-sdk` checks every header and function answer in config.site
//!   against the bare SDK, without running configure, rejects a "no" the bare
//!   SDK gives anyway, and checks that the generated block was measured on
//!   the current inputs.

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
const MEASURED_INPUTS: &str = "# Measured on inputs sha256:";

/// Files a measurement runs on besides the package toolchain inputs (the SDK,
/// libc and the build environment): the kernel, the Node host that runs it,
/// and the probe harness. The canonical rootfs the probes run in is not
/// included.
const MEASUREMENT_INPUTS: &[&str] = &[
    "cargo:kandelo",
    "host/src",
    "examples/run-example-rootfs.ts",
    "scripts/autoconf-probe-server.ts",
];

/// The digest of everything a measurement depends on, as lowercase hex: the
/// package toolchain inputs and `MEASUREMENT_INPUTS`, the hand-written
/// config.site answers the measurement keeps (`measurement_seeds`; the file
/// itself is left out, since the block recording the digest lives there), and
/// the manifest's measured packages and lists (`measured_manifest`).
fn measurement_inputs_digest() -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let root = repo_root();
    let inputs: Vec<&str> = crate::build_deps::GLOBAL_PACKAGE_TOOLCHAIN_INPUTS
        .iter()
        .copied()
        .filter(|input| *input != "sdk/config.site")
        .chain(MEASUREMENT_INPUTS.iter().copied())
        .collect();
    let mut hasher = Sha256::new();
    let mut add = |label: &str, digest: &[u8]| {
        hasher.update(label.as_bytes());
        hasher.update([0]);
        hasher.update(digest);
    };
    for (label, digest) in crate::build_deps::repo_input_digests(&root, &inputs)? {
        add(&label, &digest);
    }
    let read = |path: &str| fs::read_to_string(root.join(path)).map_err(|e| format!("read {path}: {e}"));
    let seeds = measurement_seeds(&read("sdk/config.site")?)?;
    add("sdk/config.site seeds", &Sha256::digest(seeds.as_bytes()));
    let manifest = measured_manifest(&read("sdk/autoconf-probes.toml")?)?;
    add("sdk/autoconf-probes.toml measured", &Sha256::digest(manifest.as_bytes()));
    Ok(crate::util::hex(&hasher.finalize()))
}

/// The hand-written config.site answers a measurement still runs with: those
/// outside the generated block, less the SDK facts `measurement_site` drops,
/// without comments or blank lines.
fn measurement_seeds(site: &str) -> Result<String, String> {
    let (before, _, after) = split_config_site(site)?;
    let hand = format!("{before}{after}");
    let facts = assigned_names(&hand).into_iter().filter(|name| fact_kind(name).is_some()).collect();
    Ok(without_variables(&hand, &facts)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| format!("{line}\n"))
        .collect())
}

/// The manifest as a measurement uses it: everything but the reviewed
/// hand-written answers (`hand_answer`), which no configure run reads.
fn measured_manifest(text: &str) -> Result<String, String> {
    let mut manifest: toml::Table = toml::from_str(text).map_err(|e| format!("parse sdk/autoconf-probes.toml: {e}"))?;
    manifest.remove("hand_answer");
    toml::to_string(&manifest).map_err(|e| format!("serialize sdk/autoconf-probes.toml: {e}"))
}

/// The inputs digest the generated block was measured on.
fn recorded_inputs_digest(block: &str) -> Option<&str> {
    block.lines().find_map(|line| line.strip_prefix(MEASURED_INPUTS)).map(str::trim)
}

#[derive(Debug, Deserialize)]
struct ProbeManifest {
    package: Vec<ProbePackage>,
    /// Variables whose test differs between the gnulib versions in these
    /// packages, so no single answer is right for every package.
    #[serde(default)]
    version_dependent: Vec<ListedVariable>,
    /// Variables whose test passes or fails on timing (a background `sleep`
    /// racing the test), so a measurement under load can record a failure
    /// Kandelo does not have. The tool records none of them.
    #[serde(default)]
    timing_dependent: Vec<ListedVariable>,
    /// Variables whose answer depends on the package that asks (its options,
    /// sources, flags or libraries) rather than on Kandelo, under a name a
    /// shared answer would otherwise fill. The tool records none of them.
    #[serde(default)]
    package_dependent: Vec<ListedVariable>,
    /// Hand-written config.site answers that deliberately differ from the
    /// bare SDK's or a configure run's answer, each with the reason.
    #[serde(default)]
    hand_answer: Vec<ListedVariable>,
}

#[derive(Debug, Deserialize)]
struct ListedVariable {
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
    /// An SDK command for this architecture.
    fn tool(self, name: &str) -> String {
        let prefix = match self {
            Arch::Wasm32 => "wasm32posix",
            Arch::Wasm64 => "wasm64posix",
        };
        format!("{prefix}-{name}")
    }
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(usage());
    };
    match sub.as_str() {
        "run-conftest" => run_conftest(rest),
        "check-sdk" => {
            let opts = Options::parse(rest)?;
            if !opts.packages.is_empty() {
                return Err("check-sdk takes no packages".into());
            }
            check_sdk_answers(&load_manifest()?, &opts)
        }
        "measure" | "update" | "check" => {
            let opts = Options::parse(rest)?;
            let manifest = load_manifest()?;
            let inputs = measurement_inputs_digest()?;
            let results = measure_all(&manifest, &opts, sub == "measure")?;
            if measurement_inputs_digest()? != inputs {
                return Err("the kernel, libc, SDK, host or probe harness changed while measuring; measure again".into());
            }
            let site = fs::read_to_string(repo_root().join("sdk/config.site"))
                .map_err(|e| format!("read sdk/config.site: {e}"))?;
            let facts = FactEvidence::gather(&manifest, &results, &site, &opts)?;
            match sub.as_str() {
                "measure" => {
                    print_report(&results, &facts);
                    Ok(())
                }
                "update" => update_config_site(&manifest, &results, &facts, &inputs),
                _ => check_config_site(&manifest, &results, &facts, &inputs),
            }
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: xtask autoconf-probes measure [--arch wasm32|wasm64]... [--work DIR] [PACKAGE...]\n\
     \x20      xtask autoconf-probes update|check [--arch ...]... [--work DIR]\n\
     \x20      xtask autoconf-probes check-sdk [--arch ...]... [--work DIR]\n\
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

/// One package's measured values for one arch.
struct Measurement {
    package: String,
    arch: Arch,
    /// Run-test answers.
    values: BTreeMap<String, String>,
    messages: BTreeMap<String, String>,
    /// Run-test variables configure still guessed while running natively.
    unmeasured: BTreeMap<String, String>,
    /// SDK facts (see `fact_kind`) configure computed, before they are
    /// checked against the bare SDK and the other packages.
    facts: BTreeMap<String, String>,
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
    // As a package build's source staging does: bundled config.sub copies
    // that predate Kandelo reject the host name.
    let status = Command::new("python3")
        .arg(root.join("sdk/src/refresh-gnu-config.py"))
        .arg(&dir)
        .status()
        .map_err(|e| format!("run refresh-gnu-config.py: {e}"))?;
    if !status.success() {
        return Err(format!("refresh-gnu-config.py {} failed ({status})", dir.display()));
    }

    // A configure script may run others in subdirectories (libiconv's
    // libcharset, gettext's tools); every one needs its probes routed.
    let runner = std::env::current_exe().map_err(|e| format!("locate xtask: {e}"))?;
    let runner = format!("{} autoconf-probes run-conftest", shell_quote(&runner.to_string_lossy()));
    let mut run_vars = BTreeMap::new();
    for configure_path in configure_scripts(&dir)? {
        let configure = fs::read(&configure_path).map_err(|e| format!("read {}: {e}", configure_path.display()))?;
        let configure = String::from_utf8_lossy(&configure).into_owned();
        run_vars.extend(run_test_variables(&configure));
        fs::write(&configure_path, hide_host_locales(&route_conftest_runs(&configure, &runner)))
            .map_err(|e| format!("write {}: {e}", configure_path.display()))?;
    }

    let site = fs::read_to_string(root.join("sdk/config.site")).map_err(|e| format!("read config.site: {e}"))?;
    let site_path = dir.join(".autoconf-probes-config.site");
    fs::write(&site_path, measurement_site(&site, &run_vars.keys().cloned().collect())?)
        .map_err(|e| format!("write {}: {e}", site_path.display()))?;

    // `--build` equal to the wrapper's `--host` makes configure a native
    // build: it runs its test programs (through the probe server) instead of
    // guessing. Any other spelling, even one config.sub canonicalizes to the
    // same system, makes Autoconf assume a cross build.
    let configure = arch.tool("configure");
    let host = Command::new(&configure).arg("--print-host").output().map_err(|e| format!("run {configure}: {e}"))?;
    if !host.status.success() {
        return Err(format!("{configure} --print-host failed ({})", host.status));
    }
    let triple = String::from_utf8_lossy(&host.stdout).trim().to_owned();
    let log_path = dir.join(".autoconf-probes-configure.log");
    let log = fs::File::create(&log_path).map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let status = Command::new(&configure)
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
        .map_err(|e| format!("run {configure}: {e}"))?;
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
    let facts = cached
        .iter()
        .filter(|(var, value)| !run_vars.contains_key(*var) && fact_kind(var).is_some() && !is_guess(value))
        .map(|(var, value)| (var.clone(), value.clone()))
        .collect();
    for (var, message) in run_vars {
        if let Some(value) = cached.get(&var) {
            // Some macros still guess when run natively, for example when the
            // test needs a locale the image does not have. A guess is not a
            // measurement, so it stays out of the generated block.
            if is_guess(value) {
                unmeasured.insert(var, value.clone());
                continue;
            }
            values.insert(var.clone(), value.clone());
            messages.insert(var, message);
        }
    }
    Ok(Measurement { package: package.name.clone(), arch, values, messages, unmeasured, facts })
}

/// A value configure guessed instead of computing.
fn is_guess(value: &str) -> bool {
    value.contains("guessing") || value.starts_with("assume") || value.contains("cross-compiling") || value == "unknown"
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
                // Thomas Dickey's Autoconf (ncurses and his other
                // programs) prints "Generated by Autoconf 2.52.YYYYMMDD".
                let head = String::from_utf8_lossy(&head);
                if head.contains("Generated by GNU Autoconf") || head.contains("Generated by Autoconf") {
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
/// `AC_CACHE_CHECK` body in `if test ${VAR+y}` (Autoconf 2.70 and later) or
/// `if test "${VAR+set}" = set; then` (earlier releases and Thomas Dickey's
/// Autoconf), and a run-test body calls `ac_fn_c_try_run` or, in Dickey's,
/// runs `ac_try='"./conftest$ac_exeext"'`.
fn run_test_variables(configure: &str) -> BTreeMap<String, String> {
    let lines: Vec<&str> = configure.lines().collect();
    let mut out = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        if !(line.contains("ac_fn_c_try_run \"$LINENO\"")
            || line.contains("ac_fn_cxx_try_run \"$LINENO\"")
            || line.contains("ac_try='\"./conftest$ac_exeext\"'"))
        {
            continue;
        }
        for back in (index.saturating_sub(400)..=index).rev() {
            let candidate = lines[back].trim_start();
            let var = if let Some(rest) = candidate.strip_prefix("if test ${") {
                rest.strip_suffix("+y}")
            } else if let Some(rest) = candidate.strip_prefix("if test \"${") {
                rest.strip_suffix("+set}\" = set; then")
            } else {
                None
            };
            let Some(var) = var else { continue };
            // A run-test outside AC_CACHE_CHECK has no cache variable; the
            // nearest `+set` test above it is then an option (`enable_*`).
            if !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || !var.contains("_cv_") {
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
/// file operations (`rm -f ./conftest.sh`) keep their meaning. Dickey's
/// Autoconf quotes the program (`ac_try='"./conftest$ac_exeext"'`); the
/// runner goes before the quote.
fn route_conftest_runs(configure: &str, runner: &str) -> String {
    let mut out = String::with_capacity(configure.len() + 4096);
    let bytes = configure.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Dickey's "whether the C compiler works" runs the default output
        // (`ac_try='./$ac_file'`, usually a.out) rather than conftest.
        if configure[i..].starts_with("./$ac_file'") && i > 0 && bytes[i - 1] == b'\'' {
            out.push_str(runner);
            out.push(' ');
        }
        if configure[i..].starts_with("./conftest") {
            let before = if i == 0 { b'\n' } else { bytes[i - 1] };
            let rest = &configure[i + "./conftest".len()..];
            let suffixed = ["$ac_exeext", "$ac_cv_exeext", "$EXEEXT"].iter().any(|s| rest.starts_with(s));
            let bare = matches!(before, b' ' | b'(') && rest.starts_with([';', ' ']);
            if suffixed && before == b'"' {
                out.pop();
                out.push_str(runner);
                out.push_str(" \"");
            } else if suffixed || bare {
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

/// gnulib's "traditional japanese locale" check falls back to testing for
/// `/usr/share/locale/ja_JP.eucJP/LC_CTYPE` when no EUC-JP locale works. The
/// measurement runs configure on the build host, so that test sees the host's
/// files: macOS ships the file, Kandelo does not. A found locale then runs
/// gnulib's Japanese tests (iswdigit, iswxdigit, mbsrtowcs) in a locale
/// Kandelo lacks and records failures a configure inside Kandelo never sees.
/// Point the test at a path that exists on no system.
fn hide_host_locales(configure: &str) -> String {
    configure.replace("test -f /usr/share/locale/", "test -f /dev/null/usr/share/locale/")
}

/// The config.site a measurement runs with: no generated block (its answers
/// are what is being measured), no hand-written answer to a run-test, and no
/// hand-written SDK fact, so configure computes each one and `check` can
/// compare it with the hand-written answer.
fn measurement_site(site: &str, run_vars: &BTreeSet<String>) -> Result<String, String> {
    let (before, _, after) = split_config_site(site)?;
    let hand = format!("{before}{after}");
    let mut dropped = run_vars.clone();
    dropped.extend(assigned_names(&hand).into_iter().filter(|name| fact_kind(name).is_some()));
    Ok(without_variables(&hand, &dropped))
}

/// The name a config.site line assigns, if it is an assignment.
fn assigned_name(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let len = trimmed.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').count();
    (len > 0 && trimmed[len..].starts_with('=')).then(|| &trimmed[..len])
}

/// Every variable config.site text assigns, in either arch branch.
fn assigned_names(site: &str) -> BTreeSet<String> {
    site.lines().filter_map(assigned_name).map(str::to_owned).collect()
}

/// config.site with every assignment to the given variables removed. A
/// shell branch may not be empty, so one left without a command gets `:`.
fn without_variables(site: &str, vars: &BTreeSet<String>) -> String {
    let kept: Vec<&str> = site.lines().filter(|line| !assigned_name(line).is_some_and(|n| vars.contains(n))).collect();
    let mut out = String::new();
    for (index, line) in kept.iter().enumerate() {
        out.push_str(line);
        out.push('\n');
        let word = line.trim();
        let opens = word.ends_with("; then") || word == "else";
        let next = kept[index + 1..].iter().map(|l| l.trim()).find(|l| !l.is_empty() && !l.starts_with('#'));
        if opens && next.is_some_and(|n| n == "fi" || n == "else" || n.starts_with("elif ")) {
            let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
            out.push_str(&format!("{indent}    :\n"));
        }
    }
    out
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

// ── SDK facts: headers, functions, sizes ───────────────────────────────────

/// The kinds of configure answer that describe the SDK itself, whatever
/// package asks: which headers the compiler finds, which functions link
/// (config.site's rule is "what links", not what works), and the size and
/// alignment of types. Checks that depend on the package, its build
/// directory, its flags or the user's environment (`ac_cv_path_*`,
/// `ac_cv_prog_*`, `ac_cv_lib_*`, declarations that feature macros select,
/// compiler options) are not facts and are never recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FactKind {
    Header,
    Function,
    Size,
}

fn fact_kind(var: &str) -> Option<FactKind> {
    if var.starts_with("ac_cv_header_") {
        Some(FactKind::Header)
    } else if var.starts_with("ac_cv_func_") {
        Some(FactKind::Function)
    } else if var.starts_with("ac_cv_sizeof_") || var.starts_with("ac_cv_alignof_") {
        Some(FactKind::Size)
    } else {
        None
    }
}

/// The function an `ac_cv_func_*` variable names when it records an
/// `AC_CHECK_FUNC` link check. Autoconf and gnulib also use the prefix for
/// behavior checks (`ac_cv_func_getpgrp_void`, `ac_cv_func_chown_works`,
/// `ac_cv_func_strerror_r_char_p`), which a link cannot answer.
fn linked_function(var: &str) -> Option<&str> {
    let name = var.strip_prefix("ac_cv_func_")?;
    const BEHAVIOR: [&str; 15] = [
        "_works", "_void", "_char_p", "_nonnull", "_working", "_broken", "_reversed", "_mapped",
        "_symlink", "_bug", "_args", "_null", "_rusage", "_gnu", "_posix",
    ];
    let behavior = name.starts_with("working_") || BEHAVIOR.iter().any(|suffix| name.ends_with(suffix));
    let identifier = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (identifier && !behavior).then_some(name)
}

/// The cache variable `AC_CHECK_HEADER` uses for a header path
/// (`sys/stat.h` is `ac_cv_header_sys_stat_h`).
fn header_variable(path: &str) -> String {
    let mut var = String::from("ac_cv_header_");
    var.extend(path.chars().map(|c| match c {
        c if c.is_ascii_alphanumeric() => c,
        '*' | '+' => 'p',
        _ => '_',
    }));
    var
}

/// What the bare SDK answers for one arch: the headers in the compiler's
/// include path and the functions a program links with no library but the
/// SDK's.
struct SdkView {
    headers: BTreeSet<String>,
    links: BTreeMap<String, bool>,
}

impl SdkView {
    fn load(arch: Arch, work: &Path, functions: &BTreeSet<String>) -> Result<Self, String> {
        let cc = arch.tool("cc");
        let output = Command::new(&cc)
            .args(["-E", "-v", "-x", "c", "/dev/null", "-o", "/dev/null"])
            .output()
            .map_err(|e| format!("run {cc} (run inside scripts/dev-shell.sh): {e}"))?;
        if !output.status.success() {
            return Err(format!("{cc} -E -v failed ({})", output.status));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let dirs: Vec<PathBuf> = stderr
            .lines()
            .skip_while(|l| !l.starts_with("#include <...> search starts here:"))
            .skip(1)
            .take_while(|l| !l.starts_with("End of search list."))
            .map(|l| PathBuf::from(l.trim()))
            .collect();
        if dirs.is_empty() {
            return Err(format!("{cc} -E -v listed no include directories"));
        }
        let mut headers = BTreeSet::new();
        for dir in &dirs {
            let mut pending = vec![dir.clone()];
            while let Some(current) = pending.pop() {
                for entry in fs::read_dir(&current).map_err(|e| format!("list {}: {e}", current.display()))? {
                    let path = entry.map_err(|e| e.to_string())?.path();
                    let meta = fs::metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
                    if meta.is_dir() {
                        pending.push(path);
                    } else if let Ok(relative) = path.strip_prefix(dir) {
                        headers.insert(header_variable(&relative.to_string_lossy()));
                    }
                }
            }
        }
        let dir = work.join(format!("sdk-links-{}", arch.name()));
        fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let links = link_checks(&cc, &dir, functions)?;
        Ok(SdkView { headers, links })
    }

    /// The bare SDK's answer to a header or function check, when the
    /// variable is one and the value is a yes/no answer.
    fn answer(&self, var: &str, value: &str) -> Option<&'static str> {
        if value != "yes" && value != "no" {
            return None;
        }
        if !availability_check(var) {
            return None;
        }
        let present = match fact_kind(var)? {
            FactKind::Header => self.headers.contains(var),
            FactKind::Function => *self.links.get(linked_function(var)?)?,
            FactKind::Size => return None,
        };
        Some(if present { "yes" } else { "no" })
    }
}

/// Whether each function links on its own, with the program `AC_CHECK_FUNC`
/// links (Autoconf's `AC_LANG_FUNC_LINK_TRY`).
fn link_checks(cc: &str, dir: &Path, functions: &BTreeSet<String>) -> Result<BTreeMap<String, bool>, String> {
    let queue = std::sync::Mutex::new(functions.iter().cloned().collect::<Vec<_>>());
    let results = std::sync::Mutex::new(BTreeMap::new());
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let errors: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| -> Result<(), String> {
                    loop {
                        let Some(name) = queue.lock().unwrap().pop() else { return Ok(()) };
                        let source = dir.join(format!("{name}.c"));
                        fs::write(
                            &source,
                            format!(
                                "#define {name} innocuous_{name}\n#include <limits.h>\n#undef {name}\n\
                                 char {name} (void);\n#if defined __stub_{name} || defined __stub___{name}\nchoke me\n#endif\n\
                                 int main (void) {{ return {name} (); }}\n"
                            ),
                        )
                        .map_err(|e| format!("write {}: {e}", source.display()))?;
                        let output = dir.join(format!("{name}.wasm"));
                        let status = Command::new(cc)
                            .arg(&source)
                            .arg("-o")
                            .arg(&output)
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status()
                            .map_err(|e| format!("run {cc}: {e}"))?;
                        let _ = fs::remove_file(&output);
                        let _ = fs::remove_file(&source);
                        results.lock().unwrap().insert(name, status.success());
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().unwrap_or_else(|_| Err("link check panicked".into())).err()).collect()
    });
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(results.into_inner().unwrap())
}

/// The value each variable config.site text assigns when sourced for an
/// arch, as configure would see it.
fn evaluate_site(site: &str, arch: Arch, work: &Path) -> Result<BTreeMap<String, String>, String> {
    let path = work.join(format!(".evaluate-config-site-{}.sh", arch.name()));
    fs::write(&path, site).map_err(|e| format!("write {}: {e}", path.display()))?;
    let script = r#"WASM_POSIX_TARGET_ARCH=$1; export WASM_POSIX_TARGET_ARCH
site=$2; shift 2
. "$site"
for v do
  eval "set_=\${$v+y} val_=\${$v-}"
  if [ "$set_" = y ]; then printf '%s=%s\n' "$v" "$val_"; fi
done"#;
    let output = Command::new("sh")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(arch.name())
        .arg(&path)
        .args(assigned_names(site))
        .output()
        .map_err(|e| format!("run sh: {e}"))?;
    if !output.status.success() {
        return Err(format!("sourcing config.site failed: {}", String::from_utf8_lossy(&output.stderr)));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect())
}

/// SDK facts from the measured configure runs, checked against the bare SDK
/// and across packages, and the hand-written answers they contradict.
struct FactEvidence {
    /// Facts every measuring package agrees on (and the bare SDK confirms,
    /// for headers and functions), per arch.
    values: BTreeMap<String, BTreeMap<Arch, String>>,
    /// Facts left out, with the evidence that the answer depends on the
    /// package that asks.
    excluded: BTreeMap<String, String>,
    /// Hand-written answers in config.site that disagree with Kandelo.
    hand_errors: Vec<String>,
    /// How many hand-written answers were compared, over all arches.
    hand_checked: usize,
}

impl FactEvidence {
    fn gather(manifest: &ProbeManifest, results: &[Measurement], site: &str, opts: &Options) -> Result<Self, String> {
        let (before, _, after) = split_config_site(site)?;
        let hand_site = format!("{before}{after}");
        let mut per_arch = Vec::new();
        for &arch in &opts.arches {
            let hand = evaluate_site(&hand_site, arch, &opts.work)?;
            let functions: BTreeSet<String> = results
                .iter()
                .filter(|m| m.arch == arch)
                .flat_map(|m| m.facts.keys())
                .chain(hand.keys())
                .filter_map(|var| linked_function(var).map(str::to_owned))
                .collect();
            per_arch.push((arch, hand, SdkView::load(arch, &opts.work, &functions)?));
        }
        Ok(Self::assess(&package_dependent_names(manifest), &hand_answer_names(manifest), results, &per_arch))
    }

    /// Check each measured fact against the bare SDK and the other packages,
    /// and each hand-written answer (`hand`, per arch) against both.
    fn assess(
        listed: &BTreeSet<String>,
        deliberate: &BTreeSet<String>,
        results: &[Measurement],
        per_arch: &[(Arch, BTreeMap<String, String>, SdkView)],
    ) -> Self {
        let mut observed: BTreeMap<String, BTreeMap<Arch, Vec<(String, String)>>> = BTreeMap::new();
        let mut excluded = BTreeMap::new();
        let mut hand_errors = Vec::new();
        let mut hand_checked = 0;
        for (arch, _, sdk) in per_arch {
            let arch = *arch;
            for m in results.iter().filter(|m| m.arch == arch) {
                for (var, value) in &m.facts {
                    if listed.contains(var) {
                        continue;
                    }
                    let kind = fact_kind(var).expect("facts are fact variables");
                    match sdk.answer(var, value) {
                        // A header or function the bare SDK lacks can still
                        // come from the asking package's dependencies
                        // (ncurses' termcap.h and tgetent, zlib's zlib.h), so
                        // "no" describes one build, not Kandelo.
                        Some("no") => {
                            excluded.entry(var.clone()).or_insert_with(|| {
                                format!("{} ({}) measured \"no\", which a package's dependencies can change", m.package, arch.name())
                            });
                        }
                        Some(bare) if bare != value => {
                            excluded.entry(var.clone()).or_insert_with(|| {
                                format!("{} ({}) measured {value:?} but the bare SDK answers {bare:?}", m.package, arch.name())
                            });
                        }
                        None if kind != FactKind::Size => {
                            excluded
                                .entry(var.clone())
                                .or_insert_with(|| format!("{value:?} is not an answer the bare SDK can check"));
                        }
                        _ => observed
                            .entry(var.clone())
                            .or_default()
                            .entry(arch)
                            .or_default()
                            .push((m.package.clone(), value.clone())),
                    }
                }
            }
        }
        for (arch, hand, sdk) in per_arch {
            for (var, value) in hand {
                if fact_kind(var).is_none() || deliberate.contains(var) {
                    continue;
                }
                if listed.contains(var) {
                    hand_errors.push(format!(
                        "{var} ({}): config.site answers it, but sdk/autoconf-probes.toml lists it as package-dependent",
                        arch.name()
                    ));
                    continue;
                }
                if let Some(bare) = sdk.answer(var, value) {
                    hand_checked += 1;
                    if bare != value {
                        hand_errors.push(format!("{var} ({}): config.site says {value:?} but the bare SDK answers {bare:?}", arch.name()));
                    }
                } else if let Some(seen) = observed.get(var).and_then(|a| a.get(arch)) {
                    hand_checked += 1;
                    for (package, measured) in seen {
                        if measured != value {
                            hand_errors.push(format!("{var} ({}): config.site says {value:?} but {package} measured {measured:?}", arch.name()));
                        }
                    }
                }
            }
        }
        let mut values = BTreeMap::new();
        for (var, per_arch) in observed {
            if excluded.contains_key(&var) {
                continue;
            }
            let mut agreed = BTreeMap::new();
            for (arch, seen) in per_arch {
                let (first_package, first) = &seen[0];
                if let Some((package, other)) = seen.iter().find(|(_, v)| v != first) {
                    excluded.insert(
                        var.clone(),
                        format!("{first_package} measured {first:?} but {package} measured {other:?} ({})", arch.name()),
                    );
                    break;
                }
                agreed.insert(arch, first.clone());
            }
            if !excluded.contains_key(&var) {
                values.insert(var, agreed);
            }
        }
        FactEvidence { values, excluded, hand_errors, hand_checked }
    }

    /// The facts the generated block records: those config.site does not
    /// already answer by hand (a hand-written answer is checked instead).
    fn generated(&self, site: &str) -> Result<BTreeMap<String, BTreeMap<Arch, String>>, String> {
        let (before, _, after) = split_config_site(site)?;
        let hand = assigned_names(&format!("{before}{after}"));
        Ok(self.values.iter().filter(|(var, _)| !hand.contains(*var)).map(|(k, v)| (k.clone(), v.clone())).collect())
    }
}

/// `check-sdk`: every header and function answer config.site gives, in the
/// generated block and by hand, against the bare SDK, with no "no" the bare
/// SDK gives anyway; and the generated block's measured inputs against the
/// current ones. Needs only the SDK.
fn check_sdk_answers(manifest: &ProbeManifest, opts: &Options) -> Result<(), String> {
    let deliberate = hand_answer_names(manifest);
    let site = fs::read_to_string(repo_root().join("sdk/config.site")).map_err(|e| format!("read sdk/config.site: {e}"))?;
    fs::create_dir_all(&opts.work).map_err(|e| format!("create {}: {e}", opts.work.display()))?;
    let mut errors = Vec::new();
    let mut checked = 0;
    for &arch in &opts.arches {
        let values = evaluate_site(&site, arch, &opts.work)?;
        let functions = values.keys().filter_map(|v| linked_function(v).map(str::to_owned)).collect();
        let sdk = SdkView::load(arch, &opts.work, &functions)?;
        for (var, value) in &values {
            let bare = sdk.answer(var, value);
            if let Some(error) = preset_absence_error(var, value, bare, arch) {
                errors.push(error);
                continue;
            }
            if deliberate.contains(var) {
                continue;
            }
            if let Some(bare) = bare {
                checked += 1;
                if bare != value {
                    errors.push(format!("{var} ({}): config.site says {value:?} but the bare SDK answers {bare:?}", arch.name()));
                }
            }
        }
    }
    let (_, block, _) = split_config_site(&site)?;
    let current = measurement_inputs_digest()?;
    errors.extend(stale_measurement_error(recorded_inputs_digest(&block), &current));
    if errors.is_empty() {
        eprintln!(
            "autoconf-probes: {checked} header and function answers in sdk/config.site match the SDK; {} deliberately differ (sdk/autoconf-probes.toml); the measured answers hold for the current inputs",
            deliberate.len()
        );
        Ok(())
    } else {
        Err(format!("sdk/config.site disagrees with the SDK or with Kandelo:\n  {}", errors.join("\n  ")))
    }
}

/// Whether an `ac_cv_header_*` or `ac_cv_func_*` variable records whether a
/// header or function is available, rather than how something behaves.
fn availability_check(var: &str) -> bool {
    match fact_kind(var) {
        // AC_HEADER_STAT, AC_HEADER_TIME and AC_HEADER_STDC use the prefix
        // for checks that name no header file.
        Some(FactKind::Header) => var.ends_with("_h"),
        Some(FactKind::Function) => linked_function(var).is_some(),
        _ => false,
    }
}

/// An error for a header or function config.site answers "no" when the bare
/// SDK (`bare`) lacks it anyway. Configure finds that absence itself, and a
/// preset "no" overrides what a package supplies: a dependency, an opt-in SDK
/// library (`-lkandelo-mprotect`) or a declared fiction. A "no" belongs only
/// where the bare SDK would wrongly answer "yes" (a `hand_answer`).
fn preset_absence_error(var: &str, value: &str, bare: Option<&str>, arch: Arch) -> Option<String> {
    (value == "no" && bare == Some("no")).then(|| {
        format!(
            "{var} ({}): config.site answers \"no\", which configure finds by itself. Remove it: a preset \"no\" overrides a dependency, an opt-in SDK library or a declared fiction that supplies it",
            arch.name()
        )
    })
}

/// An error when the generated block was measured on other inputs than the
/// current ones, so its answers may no longer hold.
fn stale_measurement_error(recorded: Option<&str>, current: &str) -> Option<String> {
    match recorded {
        Some(recorded) if recorded == current => None,
        Some(recorded) => Some(format!(
            "the generated block was measured on inputs sha256:{recorded}, but the kernel, libc, SDK, host or probe harness has changed since (now sha256:{current}). Run `scripts/autoconf-probes.sh update` (under scripts/agent-job) and review the change"
        )),
        None => Some("the generated block records no measured inputs; run `scripts/autoconf-probes.sh update`".into()),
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
    package_dependent: &BTreeSet<String>,
) -> Result<Merged, String> {
    let mut out: BTreeMap<String, BTreeMap<Arch, (String, String)>> = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    let mut errors = Vec::new();
    let mut arches = BTreeSet::new();
    for m in results {
        arches.insert(m.arch);
        for (var, value) in &m.values {
            if timing_dependent.contains(var) || package_dependent.contains(var) {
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

fn print_report(results: &[Measurement], facts: &FactEvidence) {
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
    println!("== SDK facts");
    for (var, per_arch) in &facts.values {
        let values: Vec<String> = per_arch.iter().map(|(a, v)| format!("{}={v}", a.name())).collect();
        let seeded = seeds.get(var).map(String::as_str).unwrap_or("-");
        println!("FACT\t{var}\tconfig.site={seeded}\t{}", values.join(" "));
    }
    for (var, why) in &facts.excluded {
        println!("EXCLUDED\t{var}\t{why}");
    }
    for error in &facts.hand_errors {
        println!("HAND-WRITTEN WRONG\t{error}");
    }
    println!("{} hand-written answers compared", facts.hand_checked);
}

/// The generated config.site block: measured run-test answers, then SDK
/// facts config.site does not answer by hand.
fn render_block(
    run_tests: &BTreeMap<String, BTreeMap<Arch, String>>,
    facts: &BTreeMap<String, BTreeMap<Arch, String>>,
    inputs: &str,
) -> String {
    let mut block = String::new();
    block.push_str(BLOCK_BEGIN);
    block.push('\n');
    block.push_str(
        "# Answers to configure run-tests, measured by running each test program on\n\
         # Kandelo with `scripts/autoconf-probes.sh update` (sdk/autoconf-probes.toml).\n\
         # Every answer here, each \"no\" included, holds for the kernel, libc, SDK,\n\
         # host and probe harness with this digest; `scripts/autoconf-probes.sh\n\
         # check-sdk` fails once they change, until the block is measured again.\n",
    );
    block.push_str(&format!("{MEASURED_INPUTS} {inputs}\n"));
    block.push_str(&render_section(run_tests));
    if !facts.is_empty() {
        block.push_str(
            "# SDK facts the same configure runs computed: headers the compiler finds,\n\
             # functions that link, type sizes and alignments. Each header and function\n\
             # answer is a \"yes\" the bare SDK confirms (a \"no\" can change with a\n\
             # package's dependencies), and every package measured the same value.\n",
        );
        block.push_str(&render_section(facts));
    }
    block.push_str(BLOCK_END);
    block.push('\n');
    block
}

/// Assignments for measured values, with values that differ by arch inside
/// an arch conditional.
fn render_section(merged: &BTreeMap<String, BTreeMap<Arch, String>>) -> String {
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
            if !loads_config_site(&text) {
                continue;
            }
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

/// Whether a build script runs configure with config.site loaded: through
/// the SDK's configure wrapper (which sets CONFIG_SITE) or by naming
/// CONFIG_SITE itself. Scripts that only ask the wrapper for `--print-host`
/// and call configure directly never read config.site, so their exports
/// override nothing.
fn loads_config_site(text: &str) -> bool {
    // The wrapper by name, or through scripts/package-build-roots.sh.
    let wrappers = [
        Arch::Wasm32.tool("configure"),
        Arch::Wasm64.tool("configure"),
        "$KANDELO_PACKAGE_SDK_TARGET-configure\"".to_string(),
        "${KANDELO_PACKAGE_SDK_TARGET}-configure\"".to_string(),
    ];
    text.lines().any(|line| {
        let line = line.trim_start();
        if line.starts_with('#') {
            return false;
        }
        line.contains("CONFIG_SITE")
            || wrappers.iter().any(|wrapper| {
                line.split(wrapper.as_str()).skip(1).any(|rest| !rest.trim_start().starts_with("--print-host"))
            })
    })
}

fn version_dependent_names(manifest: &ProbeManifest) -> BTreeSet<String> {
    manifest.version_dependent.iter().map(|v| v.name.clone()).collect()
}

fn timing_dependent_names(manifest: &ProbeManifest) -> BTreeSet<String> {
    manifest.timing_dependent.iter().map(|v| v.name.clone()).collect()
}

fn package_dependent_names(manifest: &ProbeManifest) -> BTreeSet<String> {
    manifest.package_dependent.iter().map(|v| v.name.clone()).collect()
}

fn hand_answer_names(manifest: &ProbeManifest) -> BTreeSet<String> {
    manifest.hand_answer.iter().map(|v| v.name.clone()).collect()
}



fn update_config_site(manifest: &ProbeManifest, results: &[Measurement], facts: &FactEvidence, inputs: &str) -> Result<(), String> {
    let path = repo_root().join("sdk/config.site");
    let site = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let merged = merged(results, &version_dependent_names(manifest), &timing_dependent_names(manifest), &package_dependent_names(manifest))?;
    let (before, _, after) = split_config_site(&site)?;
    let vars = merged.fully_measured();
    check_no_hand_seeds(&before, &after, &vars)?;
    check_no_recipe_overrides(&vars)?;
    check_hand_written(facts)?;
    let generated = facts.generated(&site)?;
    fs::write(&path, format!("{before}{}{after}", render_block(&merged.values, &generated, inputs)))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    eprintln!(
        "autoconf-probes: wrote {} measured run-test answers and {} SDK facts to {}; {} hand-written answers agree",
        merged.values.len(),
        generated.len(),
        path.display(),
        facts.hand_checked
    );
    Ok(())
}

/// Hand-written answers must agree with what Kandelo measures.
fn check_hand_written(facts: &FactEvidence) -> Result<(), String> {
    if facts.hand_errors.is_empty() {
        return Ok(());
    }
    Err(format!(
        "hand-written sdk/config.site answers disagree with Kandelo:\n  {}\nFix the answer or the behavior it describes.",
        facts.hand_errors.join("\n  ")
    ))
}

fn check_config_site(manifest: &ProbeManifest, results: &[Measurement], facts: &FactEvidence, inputs: &str) -> Result<(), String> {
    let path = repo_root().join("sdk/config.site");
    let site = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let merged = merged(results, &version_dependent_names(manifest), &timing_dependent_names(manifest), &package_dependent_names(manifest))?;
    let (before, block, after) = split_config_site(&site)?;
    let vars = merged.fully_measured();
    check_no_hand_seeds(&before, &after, &vars)?;
    check_no_recipe_overrides(&vars)?;
    check_hand_written(facts)?;
    let generated = facts.generated(&site)?;
    let expected = render_block(&merged.values, &generated, inputs);
    if expected == block {
        eprintln!(
            "autoconf-probes: sdk/config.site matches {} measured run-test answers and {} SDK facts; {} hand-written answers agree",
            merged.values.len(),
            generated.len(),
            facts.hand_checked
        );
        return Ok(());
    }
    let old: BTreeSet<&str> = block.lines().collect();
    let new: BTreeSet<&str> = expected.lines().collect();
    let mut report = String::from("sdk/config.site no longer matches what Kandelo measures:\n");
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
        let block = render_block(&merged, &BTreeMap::new(), "0");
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
            Measurement { package: "a".into(), arch: Arch::Wasm32, values: BTreeMap::from([("v".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new(), facts: BTreeMap::new() },
            Measurement { package: "b".into(), arch: Arch::Wasm32, values: BTreeMap::from([("v".to_string(), "no".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new(), facts: BTreeMap::new() },
        ];
        let none = BTreeSet::new();
        assert!(merged(&results, &none, &none, &none).unwrap_err().contains("measured \"yes\" in a but \"no\" in b"));
        let listed: BTreeSet<String> = ["v".to_string()].into_iter().collect();
        assert!(merged(&results, &listed, &none, &none).unwrap().values.is_empty());
        // A timing-dependent variable is never recorded, whatever it measured.
        assert!(merged(&results, &none, &listed, &none).unwrap().values.is_empty());
        let agreeing = vec![Measurement { package: "a".into(), arch: Arch::Wasm32, values: BTreeMap::from([("v".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new(), facts: BTreeMap::new() }];
        assert!(merged(&agreeing, &listed, &none, &none).unwrap_err().contains("remove it from sdk/autoconf-probes.toml"));
    }

    #[test]
    fn rendered_block_has_no_empty_shell_branch() {
        let per_arch = |pairs: &[(Arch, &str)]| -> BTreeMap<Arch, String> {
            pairs.iter().map(|(a, v)| (*a, v.to_string())).collect()
        };
        let only64 = BTreeMap::from([("v".to_string(), per_arch(&[(Arch::Wasm64, "yes")]))]);
        let block = render_block(&only64, &BTreeMap::new(), "0");
        assert!(block.contains("= \"wasm64\" ]; then\n    v=${v=yes}\nfi\n"), "{block}");
        assert!(!block.contains("else"));
        let only32 = BTreeMap::from([("v".to_string(), per_arch(&[(Arch::Wasm32, "no")]))]);
        let block = render_block(&only32, &BTreeMap::new(), "0");
        assert!(block.contains("!= \"wasm64\" ]; then\n    v=${v=no}\nfi\n"), "{block}");
        for block in [render_block(&only64, &BTreeMap::new(), "0"), render_block(&only32, &BTreeMap::new(), "0")] {
            let status = Command::new("sh").arg("-n").arg("-c").arg(&block).status().unwrap();
            assert!(status.success(), "{block}");
        }
    }

    #[test]
    fn only_values_on_every_arch_count_as_fully_measured() {
        let results = vec![
            Measurement { package: "a".into(), arch: Arch::Wasm32, values: BTreeMap::from([("both".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new(), facts: BTreeMap::new() },
            Measurement { package: "a".into(), arch: Arch::Wasm64, values: BTreeMap::from([("both".to_string(), "yes".to_string()), ("only64".to_string(), "yes".to_string())]), messages: BTreeMap::new(), unmeasured: BTreeMap::new(), facts: BTreeMap::new() },
        ];
        let merged = merged(&results, &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(merged.fully_measured(), ["both".to_string()].into_iter().collect());
    }

    #[test]
    fn finds_dickey_run_tests_and_routes_quoted_programs() {
        let configure = r#"
echo "$as_me:22347: checking if nanosleep really works" >&5
echo $ECHO_N "checking if nanosleep really works... $ECHO_C" >&6
if test "${cf_cv_func_nanosleep+set}" = set; then
  echo $ECHO_N "(cached) $ECHO_C" >&6
else
if test "$cross_compiling" = yes; then
  cf_cv_func_nanosleep=unknown
else
  (exit "$ac_status"); } && { ac_try='"./conftest$ac_exeext"'
  cf_cv_func_nanosleep=yes
fi
if test "${enable_big_core+set}" = set; then
  (exit "$ac_status"); } && { ac_try='"./conftest$ac_exeext"'
fi
"#;
        let vars = run_test_variables(configure);
        assert_eq!(vars.keys().collect::<Vec<_>>(), ["cf_cv_func_nanosleep"]);
        assert_eq!(vars["cf_cv_func_nanosleep"], "if nanosleep really works");
        let out = route_conftest_runs("{ ac_try='\"./conftest$ac_exeext\"'\nrm -f \"conftest$ac_exeext\"\n  if { ac_try='./$ac_file'\n", "RUN");
        assert_eq!(out, "{ ac_try='RUN \"./conftest$ac_exeext\"'\nrm -f \"conftest$ac_exeext\"\n  if { ac_try='RUN ./$ac_file'\n");
        assert!(is_guess("unknown"));
    }

    #[test]
    fn recipe_override_check_skips_scripts_without_config_site() {
        assert!(loads_config_site("wasm32posix-configure --prefix=/x\n"));
        assert!(loads_config_site("CONFIG_SITE=/x ./configure\n"));
        assert!(loads_config_site("\"$KANDELO_PACKAGE_SDK_TARGET-configure\" --prefix=/x\n"));
        assert!(!loads_config_site("./configure --host=\"$(\"$KANDELO_PACKAGE_SDK_TARGET-configure\" --print-host)\"\n"));
        assert!(!loads_config_site("./configure --host=\"$(wasm32posix-configure --print-host)\"\n"));
        assert!(!loads_config_site("# wasm32posix-configure sets CONFIG_SITE\n./configure\n"));
    }

    #[test]
    fn hides_host_locale_files_from_configure() {
        let out = hide_host_locales("if test -f /usr/share/locale/ja_JP.eucJP/LC_CTYPE; then\n");
        assert_eq!(out, "if test -f /dev/null/usr/share/locale/ja_JP.eucJP/LC_CTYPE; then\n");
    }

    #[test]
    fn classifies_sdk_facts() {
        assert_eq!(fact_kind("ac_cv_header_sys_stat_h"), Some(FactKind::Header));
        assert_eq!(fact_kind("ac_cv_func_strchrnul"), Some(FactKind::Function));
        assert_eq!(fact_kind("ac_cv_sizeof_long"), Some(FactKind::Size));
        assert_eq!(fact_kind("ac_cv_alignof_max_align_t"), Some(FactKind::Size));
        for not_fact in ["ac_cv_prog_CC", "ac_cv_path_GREP", "ac_cv_lib_m_sqrt", "ac_cv_have_decl_strerror_r", "gl_cv_func_fchmodat_works"] {
            assert_eq!(fact_kind(not_fact), None, "{not_fact}");
        }
        assert_eq!(linked_function("ac_cv_func_strchrnul"), Some("strchrnul"));
        assert_eq!(linked_function("ac_cv_func___fpending"), Some("__fpending"));
        for behavior in ["ac_cv_func_getpgrp_void", "ac_cv_func_chown_works", "ac_cv_func_strerror_r_char_p", "ac_cv_func_working_mktime", "ac_cv_func_malloc_0_nonnull"] {
            assert_eq!(linked_function(behavior), None, "{behavior}");
        }
        assert_eq!(header_variable("sys/stat.h"), "ac_cv_header_sys_stat_h");
        assert_eq!(header_variable("c++/v1/vector"), "ac_cv_header_cpp_v1_vector");
        let sdk = SdkView {
            headers: ["ac_cv_header_stdio_h".to_string()].into_iter().collect(),
            links: BTreeMap::from([("strchrnul".to_string(), true), ("kqueue".to_string(), false)]),
        };
        assert_eq!(sdk.answer("ac_cv_header_stdio_h", "yes"), Some("yes"));
        assert_eq!(sdk.answer("ac_cv_header_ncurses_h", "yes"), Some("no"));
        assert_eq!(sdk.answer("ac_cv_func_kqueue", "no"), Some("no"));
        assert_eq!(sdk.answer("ac_cv_func_strchrnul", "no"), Some("yes"));
        assert_eq!(sdk.answer("ac_cv_sizeof_long", "4"), None);
        assert_eq!(sdk.answer("ac_cv_header_time", "guessing yes"), None);
        assert_eq!(sdk.answer("ac_cv_header_stat_broken", "no"), None);
    }

    #[test]
    fn measurement_site_drops_facts_without_leaving_empty_branches() {
        let site = format!(
            "{BLOCK_BEGIN}\ngl_cv_a=${{gl_cv_a=yes}}\n{BLOCK_END}\n\
             if [ \"${{WASM_POSIX_TARGET_ARCH:-wasm32}}\" = \"wasm64\" ]; then\n    ac_cv_sizeof_long=${{ac_cv_sizeof_long=8}}\nfi\n\
             ac_cv_sizeof_long=${{ac_cv_sizeof_long=4}}\nac_cv_header_x_h=${{ac_cv_header_x_h=yes}}\ngl_cv_host_operating_system=${{gl_cv_host_operating_system=Kandelo}}\n"
        );
        let out = measurement_site(&site, &BTreeSet::new()).unwrap();
        assert_eq!(
            out,
            "if [ \"${WASM_POSIX_TARGET_ARCH:-wasm32}\" = \"wasm64\" ]; then\n    :\nfi\ngl_cv_host_operating_system=${gl_cv_host_operating_system=Kandelo}\n"
        );
        let status = Command::new("sh").arg("-n").arg("-c").arg(&out).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn evaluates_config_site_per_arch() {
        let work = std::env::temp_dir().join(format!("autoconf-probes-eval-{}", std::process::id()));
        fs::create_dir_all(&work).unwrap();
        let site = "if [ \"${WASM_POSIX_TARGET_ARCH:-wasm32}\" = \"wasm64\" ]; then\n    ac_cv_sizeof_long=${ac_cv_sizeof_long=8}\nfi\n\
                    ac_cv_sizeof_long=${ac_cv_sizeof_long=4}\ncurl_cv_x=${curl_cv_x=\"int,void *\"}\n";
        let w32 = evaluate_site(site, Arch::Wasm32, &work).unwrap();
        let w64 = evaluate_site(site, Arch::Wasm64, &work).unwrap();
        fs::remove_dir_all(&work).unwrap();
        assert_eq!(w32["ac_cv_sizeof_long"], "4");
        assert_eq!(w64["ac_cv_sizeof_long"], "8");
        assert_eq!(w32["curl_cv_x"], "int,void *");
    }

    #[test]
    fn renders_facts_after_run_tests() {
        let run = BTreeMap::from([("gl_cv_a".to_string(), BTreeMap::from([(Arch::Wasm32, "yes".to_string()), (Arch::Wasm64, "yes".to_string())]))]);
        let facts = BTreeMap::from([
            ("ac_cv_header_x_h".to_string(), BTreeMap::from([(Arch::Wasm32, "yes".to_string()), (Arch::Wasm64, "yes".to_string())])),
            ("ac_cv_sizeof_y".to_string(), BTreeMap::from([(Arch::Wasm32, "4".to_string()), (Arch::Wasm64, "8".to_string())])),
        ]);
        let block = render_block(&run, &facts, "ab12");
        let run_at = block.find("gl_cv_a=").unwrap();
        let fact_at = block.find("ac_cv_header_x_h=").unwrap();
        assert!(run_at < fact_at, "{block}");
        assert!(block.contains("    ac_cv_sizeof_y=${ac_cv_sizeof_y=8}\nelse\n    ac_cv_sizeof_y=${ac_cv_sizeof_y=4}\nfi\n"), "{block}");
        let (_, found, _) = split_config_site(&format!("a=1\n{block}b=2\n")).unwrap();
        assert_eq!(found, block);
        assert_eq!(recorded_inputs_digest(&found), Some("ab12"));
        let status = Command::new("sh").arg("-n").arg("-c").arg(&block).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn measured_answers_go_stale_when_their_inputs_change() {
        assert_eq!(stale_measurement_error(Some("ab12"), "ab12"), None);
        let stale = stale_measurement_error(Some("ab12"), "cd34").unwrap();
        assert!(stale.contains("sha256:ab12") && stale.contains("sha256:cd34"), "{stale}");
        assert!(stale_measurement_error(None, "cd34").is_some());
        assert_eq!(recorded_inputs_digest("# BEGIN\ngl_cv_a=${gl_cv_a=no}\n"), None);
    }

    #[test]
    fn rejects_a_preset_no_the_bare_sdk_gives_anyway() {
        // The bare SDK lacks it: configure finds that, and a package may supply it.
        let error = preset_absence_error("ac_cv_func_mprotect", "no", Some("no"), Arch::Wasm32).unwrap();
        assert!(error.starts_with("ac_cv_func_mprotect (wasm32): config.site answers \"no\""), "{error}");
        // The bare SDK links it, but Kandelo does not provide it.
        assert_eq!(preset_absence_error("ac_cv_func_process_vm_readv", "no", Some("yes"), Arch::Wasm32), None);
        // Present, and not an availability check.
        assert_eq!(preset_absence_error("ac_cv_func_fork", "yes", Some("yes"), Arch::Wasm32), None);
        assert_eq!(preset_absence_error("ac_cv_func_closedir_void", "no", None, Arch::Wasm32), None);
    }

    #[test]
    fn measurement_seeds_skip_facts_and_comments() {
        let site = format!(
            "# header\nac_cv_func_fork=${{ac_cv_func_fork=yes}}\n{BLOCK_BEGIN}\ngl_cv_a=${{gl_cv_a=no}}\n{BLOCK_END}\n\n\
             gl_cv_func_getcwd_abort_bug=${{gl_cv_func_getcwd_abort_bug=no}}  \nac_cv_header_x_h=${{ac_cv_header_x_h=yes}}\n"
        );
        assert_eq!(measurement_seeds(&site).unwrap(), "gl_cv_func_getcwd_abort_bug=${gl_cv_func_getcwd_abort_bug=no}\n");
    }

    #[test]
    fn hand_answers_are_not_a_measurement_input() {
        let base = "[[package]]\nname = \"bash\"\n";
        let with_hand = format!("{base}\n[[hand_answer]]\nname = \"x\"\nreason = \"y\"\n");
        assert_eq!(measured_manifest(base).unwrap(), measured_manifest(&with_hand).unwrap());
        assert_ne!(measured_manifest(base).unwrap(), measured_manifest("[[package]]\nname = \"gawk\"\n").unwrap());
    }

    #[test]
    fn keeps_only_facts_the_sdk_and_every_package_agree_on() {
        let fact = |package: &str, arch: Arch, facts: &[(&str, &str)]| Measurement {
            package: package.into(),
            arch,
            values: BTreeMap::new(),
            messages: BTreeMap::new(),
            unmeasured: BTreeMap::new(),
            facts: facts.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        };
        let results = vec![
            fact("a", Arch::Wasm32, &[("ac_cv_header_stdio_h", "yes"), ("ac_cv_func_kqueue", "no"), ("ac_cv_sizeof_long", "4"), ("ac_cv_header_curses_h", "no"), ("ac_cv_sizeof_x", "4")]),
            // b's own -I and -l made these "yes"; the bare SDK says no.
            fact("b", Arch::Wasm32, &[("ac_cv_header_curses_h", "yes"), ("ac_cv_func_tgetent", "yes"), ("ac_cv_sizeof_x", "8"), ("ac_cv_func_getpgrp_void", "yes")]),
            fact("a", Arch::Wasm64, &[("ac_cv_header_stdio_h", "yes"), ("ac_cv_sizeof_long", "8")]),
        ];
        let sdk = || SdkView {
            headers: ["ac_cv_header_stdio_h".to_string()].into_iter().collect(),
            links: BTreeMap::from([("kqueue".to_string(), false), ("tgetent".to_string(), false), ("strchrnul".to_string(), true)]),
        };
        let hand32 = BTreeMap::from([
            ("ac_cv_func_strchrnul".to_string(), "no".to_string()),
            ("ac_cv_sizeof_long".to_string(), "4".to_string()),
            ("ac_cv_func_sigsetjmp".to_string(), "yes".to_string()),
        ]);
        let per_arch = vec![(Arch::Wasm32, hand32, sdk()), (Arch::Wasm64, BTreeMap::from([("ac_cv_sizeof_long".to_string(), "4".to_string())]), sdk())];
        let deliberate: BTreeSet<String> = ["ac_cv_func_sigsetjmp".to_string()].into_iter().collect();
        let evidence = FactEvidence::assess(&BTreeSet::new(), &deliberate, &results, &per_arch);
        assert_eq!(evidence.values.keys().collect::<Vec<_>>(), ["ac_cv_header_stdio_h", "ac_cv_sizeof_long"]);
        assert_eq!(evidence.values["ac_cv_sizeof_long"], BTreeMap::from([(Arch::Wasm32, "4".to_string()), (Arch::Wasm64, "8".to_string())]));
        // A "no" is not a fact even when no package contradicts it: bash's
        // measurement, without its ncurses dependency, found no termcap.h.
        assert!(evidence.excluded["ac_cv_func_kqueue"].contains("measured \"no\""));
        for var in ["ac_cv_header_curses_h", "ac_cv_func_tgetent", "ac_cv_sizeof_x", "ac_cv_func_getpgrp_void", "ac_cv_func_kqueue"] {
            assert!(evidence.excluded.contains_key(var), "{var}");
        }
        assert_eq!(evidence.hand_errors.len(), 2, "{:?}", evidence.hand_errors);
        assert!(evidence.hand_errors[0].contains("ac_cv_func_strchrnul (wasm32): config.site says \"no\" but the bare SDK answers \"yes\""));
        assert!(evidence.hand_errors[1].contains("ac_cv_sizeof_long (wasm64): config.site says \"4\" but a measured \"8\""));
        let listed: BTreeSet<String> = ["ac_cv_sizeof_long".to_string()].into_iter().collect();
        let evidence = FactEvidence::assess(&listed, &deliberate, &results, &per_arch);
        assert!(!evidence.values.contains_key("ac_cv_sizeof_long"));
        assert!(evidence.hand_errors.iter().any(|e| e.contains("lists it as package-dependent")));
    }
}
