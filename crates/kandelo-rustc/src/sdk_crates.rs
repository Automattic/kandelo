//! The SDK's ports of registry crates that do not support Kandelo.
//! Upstream libc has no Kandelo module, and upstream psm does not move
//! Kandelo's stack window when it switches stacks. A project that locks
//! either from crates.io builds against the SDK's copy instead: the Kandelo
//! libc and the psm ports. Cargo resolves against a private copy of the
//! project's Cargo.lock under the target directory, so the project's own
//! Cargo.toml and Cargo.lock never change. Every command that uses a port
//! says so on stderr, `cargo tree` and `cargo metadata` show the ports the
//! build uses, and each build lists them in
//! `<target-dir>/kandelo-sdk-crates/ports.txt`. Kandelo's `cargo` and the
//! build machine's wasm32-kandelo-cargo are this same code (sdk/rust/README.md,
//! "SDK-owned crate ports").

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::layout::TARGET as HOST_TARGET;
const CRATES_IO: [&str; 2] = [
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];
const BUILD_COMMANDS: [&str; 9] = [
    "build", "run", "check", "test", "bench", "doc", "rustc", "rustdoc", "clippy",
];
/// Commands that show the dependency graph: they use the ports too, so
/// they describe the build that runs.
const GRAPH_COMMANDS: [&str; 2] = ["tree", "metadata"];
const RECORD: &str = "ports.txt";

/// What the ports need from a Cargo command line.
#[derive(Debug, PartialEq)]
struct BuildOptions {
    /// A build command, which records its ports; `tree` and `metadata` do not.
    builds: bool,
    /// `-q` or `--quiet`, which silences the notices.
    quiet: bool,
    /// `--manifest-path`, which selects the workspace.
    scope: Vec<String>,
    /// `--locked`, `--frozen` and `--offline`, which govern the lockfile.
    lock: Vec<String>,
    target: Option<String>,
}

impl BuildOptions {
    fn parse(args: &[String]) -> Option<Self> {
        // Global options that take a separate value come before the command.
        let quiet_flag = |arg: &str| arg == "-q" || arg == "--quiet";
        let mut quiet = std::env::var_os("CARGO_TERM_QUIET").is_some_and(|value| value == "true");
        let mut rest = args.iter();
        let command = loop {
            let arg = rest.next()?;
            match arg.as_str() {
                "--config" | "-Z" | "--color" | "-C" => {
                    rest.next();
                }
                arg if arg.starts_with('-') || arg.starts_with('+') => quiet |= quiet_flag(arg),
                arg => break arg,
            }
        };
        let builds = BUILD_COMMANDS.contains(&command);
        if !builds && !GRAPH_COMMANDS.contains(&command) {
            return None;
        }
        // `cargo metadata` names its platform with --filter-platform.
        let target_flag = if command == "metadata" { "--filter-platform" } else { "--target" };
        let mut options = BuildOptions {
            builds,
            quiet,
            scope: Vec::new(),
            lock: Vec::new(),
            target: None,
        };
        let mut targets = 0;
        let mut rest = rest.take_while(|arg| arg.as_str() != "--");
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "--manifest-path" => {
                    options.scope.push(arg.clone());
                    options.scope.extend(rest.next().cloned());
                }
                "--locked" | "--frozen" | "--offline" => options.lock.push(arg.clone()),
                arg if arg == target_flag => {
                    targets += 1;
                    options.target = rest.next().cloned();
                }
                arg if arg.starts_with("--manifest-path=") => options.scope.push(arg.into()),
                arg if arg.strip_prefix(target_flag).is_some_and(|value| value.starts_with('=')) => {
                    targets += 1;
                    options.target = Some(arg[target_flag.len() + 1..].into());
                }
                arg => options.quiet |= quiet_flag(arg),
            }
        }
        if targets == 0 {
            options.target = Some(
                std::env::var("CARGO_BUILD_TARGET").unwrap_or_else(|_| HOST_TARGET.into()),
            );
        } else if targets > 1 || options.target.as_deref() == Some("all") {
            // Several targets, or `cargo tree --target all`: resolve for
            // all platforms.
            options.target = None;
        }
        Some(options)
    }
}

/// A registry crate the command takes from the SDK's ports.
#[derive(Debug, PartialEq)]
struct Port {
    name: String,
    /// The version the project's Cargo.lock selects.
    locked: String,
    /// The version that builds: the port's own version for libc.
    built: String,
    /// The ported crate (libc) or the patch applied to the locked source.
    port: PathBuf,
    /// The patch's SHA-256; libc's port is a whole crate.
    sha256: Option<String>,
}

/// One stderr line per port, then how to opt out, in the terms of the
/// command: a build lists them in `record`.
fn notices(ports: &[Port], record: Option<&Path>) -> String {
    let mut text = String::new();
    for port in ports {
        let locked = if port.locked == port.built {
            String::new()
        } else {
            format!(" for Cargo.lock's {}", port.locked)
        };
        let how = if port.sha256.is_some() { "crates.io source patched by " } else { "" };
        text.push_str(&format!(
            "Kandelo: using the SDK's port of {} {}{locked} ({how}{})\n",
            port.name,
            port.built,
            port.port.display()
        ));
    }
    if let Some(record) = record {
        text.push_str(&format!("Kandelo: ports listed in {}\n", record.display()));
    }
    text.push_str("Kandelo: KANDELO_RUST_SDK_CRATES=0 uses the crates.io copies instead\n");
    text
}

/// The record a build leaves in `<target-dir>/kandelo-sdk-crates`.
fn record_text(ports: &[Port]) -> String {
    let mut text = String::from(
        "# Registry crates the last Kandelo SDK build in this target directory\n\
         # took from the SDK's ports instead of crates.io (sdk/rust/README.md,\n\
         # \"SDK-owned crate ports\"). Builds with KANDELO_RUST_SDK_CRATES=0 leave\n\
         # this file alone.\n\
         # crate\tlocked\tbuilt\tport\tsha256\n",
    );
    for port in ports {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            port.name,
            port.locked,
            port.built,
            port.port.display(),
            port.sha256.as_deref().unwrap_or("-")
        ));
    }
    text
}

/// Cargo `--config` arguments that select the SDK's ports for this build,
/// or none when the project locks no crate the SDK ports. `cargo` creates
/// a Cargo command with the build's environment.
pub(super) fn overrides(
    cargo: &dyn Fn() -> Command,
    args: &[String],
    layout: &crate::layout::Layout,
) -> crate::Result<Vec<String>> {
    if std::env::var_os("KANDELO_RUST_SDK_CRATES").is_some_and(|value| value == "0") {
        return Ok(Vec::new());
    }
    let Some(options) = BuildOptions::parse(args) else {
        return Ok(Vec::new());
    };
    // Resolving here updates or checks the project's Cargo.lock exactly as
    // the build itself would, honoring --locked, --frozen and --offline.
    let mut metadata = cargo();
    metadata.args(["metadata", "--format-version", "1"]);
    if let Some(target) = &options.target {
        metadata.args(["--filter-platform", target]);
    }
    let output = metadata
        .args(&options.scope)
        .args(&options.lock)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("running cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err("cargo metadata failed; see its error above".into());
    }
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let text = |key: &str| {
        metadata[key]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| format!("cargo metadata has no {key}"))
    };
    let (root, target_dir) = (text("workspace_root")?, text("target_directory")?);
    let mut crates = Vec::new();
    for package in metadata["packages"].as_array().into_iter().flatten() {
        let field = |key: &str| package[key].as_str().unwrap_or_default();
        let (name, version) = (field("name"), field("version"));
        if CRATES_IO.contains(&field("source"))
            && (name == "psm" || (name == "libc" && version.starts_with("0.2.")))
        {
            let manifest = Path::new(field("manifest_path"));
            let source = manifest.parent().ok_or("crate manifest has no directory")?;
            crates.push((name.to_owned(), version.to_owned(), source.to_owned()));
        }
    }
    let private = target_dir.join("kandelo-sdk-crates");
    if crates.is_empty() {
        if options.builds {
            // A record from an earlier build would describe ports this one
            // does not use.
            match std::fs::remove_file(private.join(RECORD)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("removing {RECORD}: {error}"));
                }
                _ => {}
            }
        }
        return Ok(Vec::new());
    }

    std::fs::create_dir_all(&private).map_err(|error| error.to_string())?;
    let lockfile = private.join("Cargo.lock");
    std::fs::copy(root.join("Cargo.lock"), &lockfile)
        .map_err(|error| format!("copying Cargo.lock: {error}"))?;
    let mut config = vec![
        "--config".to_owned(),
        format!("resolver.lockfile-path={}", toml_string(&lockfile)),
    ];
    let mut libc_locked = None;
    let mut updates = Vec::new();
    let mut used = Vec::new();
    for (name, version, source) in &crates {
        if name == "libc" {
            libc_locked = Some(version);
            config.push("--config".into());
            config.push(format!(
                "patch.crates-io.libc.path={}",
                toml_string(&layout.libc_port)
            ));
            continue;
        }
        let patch_path = layout.crate_patches.join(format!("{name}-{version}.patch"));
        let patch = std::fs::read_to_string(&patch_path)
            .map_err(|_| unported(name, version, &layout.crate_patches))?;
        let port = private.join(format!("{name}-{version}"));
        prepare_port(source, &port, &patch)?;
        used.push(Port {
            name: name.clone(),
            locked: version.clone(),
            built: version.clone(),
            port: patch_path,
            sha256: Some(format!("{:x}", Sha256::digest(patch.as_bytes()))),
        });
        let key = format!("{name}_{version}").replace(|c: char| !c.is_ascii_alphanumeric(), "_");
        config.extend([
            "--config".into(),
            format!("patch.crates-io.{key}.path={}", toml_string(&port)),
            "--config".into(),
            format!("patch.crates-io.{key}.package={}", toml_string(Path::new(name))),
        ]);
        updates.extend(["-p".to_owned(), format!("{name}@{version}")]);
    }
    let update = |extra: &[String]| -> crate::Result<bool> {
        let status = cargo()
            .args(["update", "--offline", "--quiet"])
            .args(&options.scope)
            .args(&config)
            .args(extra)
            .status()
            .map_err(|error| format!("running cargo update: {error}"))?;
        Ok(status.success())
    };
    if let Some(locked) = libc_locked {
        let port = crate_version(&layout.libc_port.join("Cargo.toml"))?;
        let extra = ["-p".into(), format!("libc@{locked}"), "--precise".into(), port.clone()];
        if !update(&extra)? {
            return Err(format!(
                "Kandelo's libc port is libc {port}; this project's dependencies require another version (above)"
            ));
        }
        used.insert(0, Port {
            name: "libc".into(),
            locked: locked.clone(),
            built: port,
            port: layout.libc_port.clone(),
            sha256: None,
        });
    }
    if !updates.is_empty() && !update(&updates)? {
        return Err("selecting the SDK's crate ports failed (above)".into());
    }
    let record = private.join(RECORD);
    if options.builds {
        std::fs::write(&record, record_text(&used))
            .map_err(|error| format!("writing {}: {error}", record.display()))?;
    }
    if !options.quiet {
        eprint!("{}", notices(&used, options.builds.then_some(record.as_path())));
    }
    Ok(config)
}

fn unported(name: &str, version: &str, patches: &Path) -> String {
    let mut ported: Vec<String> = std::fs::read_dir(patches)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            Some(file.strip_prefix(&format!("{name}-"))?.strip_suffix(".patch")?.to_owned())
        })
        .collect();
    ported.sort();
    format!(
        "Cargo.lock selects {name} {version}, which has no Kandelo port.\n  \
         Stock {name} raises SIGSEGV on Kandelo at its first stack switch. Ported versions: {}\n  \
         Select one with: cargo update -p {name} --precise <version>",
        ported.join(" ")
    )
}

pub(crate) fn toml_string(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).expect("a string serializes")
}

pub(crate) fn crate_version(manifest: &Path) -> crate::Result<String> {
    let text = std::fs::read_to_string(manifest)
        .map_err(|error| format!("reading {}: {error}", manifest.display()))?;
    text.lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .ok_or_else(|| format!("{} has no package version", manifest.display()))
}

/// Copy the registry source and apply the port. Re-copy only when the port
/// or its source changed: Cargo rebuilds a path dependency whose files are
/// newer than its last build.
fn prepare_port(source: &Path, port: &Path, patch: &str) -> crate::Result<()> {
    let stamp_path = port.with_extension("stamp");
    let mut hash = Sha256::new();
    hash.update(patch.as_bytes());
    let stamp = format!("{:x} {}", hash.finalize(), source.display());
    if std::fs::read_to_string(&stamp_path).ok().as_deref() == Some(stamp.as_str()) {
        return Ok(());
    }
    let _ = std::fs::remove_file(&stamp_path);
    if port.exists() {
        std::fs::remove_dir_all(port).map_err(|error| error.to_string())?;
    }
    copy_tree(source, port).map_err(|error| format!("copying {}: {error}", source.display()))?;
    let _ = std::fs::remove_file(port.join(".cargo-checksum.json"));
    apply_patch(port, patch)?;
    std::fs::write(&stamp_path, stamp).map_err(|error| error.to_string())
}

fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let (from, to) = (entry.path(), destination.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&from, &to)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Apply a unified diff with no fuzz, as `patch -p1 --fuzz=0` would. The
/// guest has no patch program, and the ports are the SDK's own files.
/// Text before the first `--- ` line is the patch's documentation header.
pub(super) fn apply_patch(root: &Path, patch: &str) -> crate::Result<()> {
    let mut lines = patch.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(old) = line.strip_prefix("--- ") else {
            continue;
        };
        let new = lines
            .next()
            .and_then(|line| line.strip_prefix("+++ "))
            .ok_or("patch: a --- line without +++")?;
        let path = |header: &str| {
            let name = header.split('\t').next().unwrap_or_default();
            (name != "/dev/null").then(|| name.splitn(2, '/').nth(1).unwrap_or(name).to_owned())
        };
        let (old_path, new_path) = (path(old), path(new));
        let file = root.join(new_path.as_ref().or(old_path.as_ref()).ok_or("patch: no file")?);
        let original = match &old_path {
            Some(path) => std::fs::read_to_string(root.join(path))
                .map_err(|error| format!("patch: reading {path}: {error}"))?,
            None => String::new(),
        };
        let had_newline = original.is_empty() || original.ends_with('\n');
        let mut source: Vec<&str> = original.lines().collect();
        let mut output_newline = had_newline;
        let mut offset: isize = 0;
        while lines.peek().is_some_and(|line| line.starts_with("@@ ")) {
            let header = lines.next().unwrap_or_default();
            let range = |sign: char| -> Option<(usize, usize)> {
                let range = header.split_whitespace().find_map(|part| part.strip_prefix(sign))?;
                let mut parts = range.splitn(2, ',');
                let start = parts.next()?.parse().ok()?;
                let count = parts.next().map_or(Some(1), |count| count.parse().ok())?;
                Some((start, count))
            };
            let ((start, old_count), (_, new_count)) = range('-')
                .zip(range('+'))
                .ok_or_else(|| format!("patch: malformed hunk header {header}"))?;
            let mut removed = Vec::new();
            let mut added = Vec::new();
            let mut last = b' ';
            // The header's line counts end the hunk; a removed line may
            // itself begin with "-- ".
            while removed.len() < old_count || added.len() < new_count
                || lines.peek().is_some_and(|line| line.starts_with('\\'))
            {
                let line = lines.next().ok_or("patch: truncated hunk")?;
                let kind = line.as_bytes().first().copied().unwrap_or(b' ');
                let text = line.get(1..).unwrap_or_default();
                match kind {
                    b' ' => {
                        removed.push(text);
                        added.push(text);
                    }
                    b'-' => removed.push(text),
                    b'+' => added.push(text),
                    // "\ No newline at end of file" describes the line above.
                    b'\\' => {
                        output_newline = last == b'-';
                        continue;
                    }
                    _ => return Err(format!("patch: unexpected line {line:?}")),
                }
                last = kind;
            }
            // A hunk that removes nothing inserts after line `start`.
            let at = if old_count == 0 { start } else { start - 1 };
            let at = usize::try_from(at as isize + offset).map_err(|error| error.to_string())?;
            if source.get(at..at + removed.len()) != Some(&removed[..]) {
                return Err(format!(
                    "patch: hunk at line {start} of {} does not match",
                    file.display()
                ));
            }
            offset += added.len() as isize - removed.len() as isize;
            source.splice(at..at + removed.len(), added);
        }
        let mut text = source.join("\n");
        if !source.is_empty() && output_newline {
            text.push('\n');
        }
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&file, text)
            .map_err(|error| format!("patch: writing {}: {error}", file.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "kandelo-sdk-crates-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn reads_build_and_graph_commands_and_stops_at_program_arguments() {
        assert_eq!(BuildOptions::parse(&args("update -p libc")), None);
        assert_eq!(BuildOptions::parse(&args("-q fetch")), None);
        let options = BuildOptions::parse(&args(
            "--config build.jobs=1 run --locked --manifest-path a/Cargo.toml -- --offline -q",
        ))
        .unwrap();
        assert!(options.builds && !options.quiet);
        assert_eq!(options.lock, args("--locked"));
        assert_eq!(options.scope, args("--manifest-path a/Cargo.toml"));
        let options = BuildOptions::parse(&args("build --target=x --target y")).unwrap();
        assert_eq!(options.target, None);
        let options = BuildOptions::parse(&args("-q tree --target all")).unwrap();
        assert!(!options.builds && options.quiet);
        assert_eq!(options.target, None);
        let options =
            BuildOptions::parse(&args("metadata --quiet --filter-platform=x --target y")).unwrap();
        assert!(!options.builds && options.quiet);
        assert_eq!(options.target.as_deref(), Some("x"));
    }

    #[test]
    fn notices_name_each_port_and_the_version_change() {
        let ports = [
            Port {
                name: "libc".into(),
                locked: "0.2.191".into(),
                built: "0.2.185".into(),
                port: "/ports/libc".into(),
                sha256: None,
            },
            Port {
                name: "psm".into(),
                locked: "0.1.21".into(),
                built: "0.1.21".into(),
                port: "/ports/patches/psm-0.1.21.patch".into(),
                sha256: Some("ab12".into()),
            },
        ];
        assert_eq!(
            notices(&ports, Some(Path::new("/t/kandelo-sdk-crates/ports.txt"))),
            "Kandelo: using the SDK's port of libc 0.2.185 for Cargo.lock's 0.2.191 (/ports/libc)\n\
             Kandelo: using the SDK's port of psm 0.1.21 (crates.io source patched by /ports/patches/psm-0.1.21.patch)\n\
             Kandelo: ports listed in /t/kandelo-sdk-crates/ports.txt\n\
             Kandelo: KANDELO_RUST_SDK_CRATES=0 uses the crates.io copies instead\n"
        );
        assert!(record_text(&ports).ends_with(
            "libc\t0.2.191\t0.2.185\t/ports/libc\t-\n\
             psm\t0.1.21\t0.1.21\t/ports/patches/psm-0.1.21.patch\tab12\n"
        ));
    }

    #[test]
    fn applies_documented_patches_exactly_and_refuses_drift() {
        let root = temp("patch");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "one\ntwo\nthree\nfour\n").unwrap();
        let patch = "# Purpose: a header comment.\n\
                     --- a/src/lib.rs\t2006-07-23\n+++ b/src/lib.rs\t2026-09-07\n\
                     @@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n\
                     @@ -4 +4,2 @@\n four\n+five\n\
                     --- /dev/null\n+++ b/src/new.s\n@@ -0,0 +1,2 @@\n+a\n+b\n";
        apply_patch(&root, patch).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("src/lib.rs")).unwrap(),
            "one\nTWO\nthree\nfour\nfive\n"
        );
        assert_eq!(std::fs::read_to_string(root.join("src/new.s")).unwrap(), "a\nb\n");
        let error = apply_patch(&root, patch).unwrap_err();
        assert!(error.contains("does not match"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A project whose registry is a local directory source, so Cargo runs
    /// without the network: registry libc 0.2.191 and psm 0.1.32 become the
    /// ports, and the project's Cargo.lock does not change.
    #[test]
    fn builds_registry_crates_as_ports_without_changing_the_project() {
        let root = temp("project");
        let registry = root.join("registry");
        let vendored = |name: &str, version: &str, lib: &str| {
            let dir = registry.join(format!("{name}-{version}"));
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
            )
            .unwrap();
            std::fs::write(dir.join("src/lib.rs"), lib).unwrap();
            let sum = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
            std::fs::write(
                dir.join(".cargo-checksum.json"),
                format!(
                    "{{\"files\":{{\"Cargo.toml\":\"{}\",\"src/lib.rs\":\"{}\"}},\"package\":\"{}\"}}",
                    sum(&std::fs::read(dir.join("Cargo.toml")).unwrap()),
                    sum(lib.as_bytes()),
                    sum(name.as_bytes()),
                ),
            )
            .unwrap();
        };
        vendored("libc", "0.2.191", "pub const PORT: bool = false;\n");
        vendored("psm", "0.1.32", "pub const PORT: bool = false;\n");
        let ports = root.join("ports");
        std::fs::create_dir_all(ports.join("libc/src")).unwrap();
        std::fs::write(
            ports.join("libc/Cargo.toml"),
            "[package]\nname = \"libc\"\nversion = \"0.2.185\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(ports.join("libc/src/lib.rs"), "pub const PORT: bool = true;\n").unwrap();
        std::fs::create_dir_all(ports.join("patches")).unwrap();
        std::fs::write(
            ports.join("patches/psm-0.1.32.patch"),
            "# Purpose: test port.\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n\
             -pub const PORT: bool = false;\n+pub const PORT: bool = true;\n",
        )
        .unwrap();
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::create_dir_all(project.join(".cargo")).unwrap();
        std::fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"uses-ports\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\nlibc = \"0.2\"\npsm = \"0.1\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(
            project.join("src/lib.rs"),
            "const _: () = assert!(libc::PORT && psm::PORT);\n",
        )
        .unwrap();
        std::fs::write(
            project.join(".cargo/config.toml"),
            format!(
                "[source.crates-io]\nreplace-with = \"vendored\"\n[source.vendored]\ndirectory = {}\n",
                toml_string(&registry)
            ),
        )
        .unwrap();
        let cargo = || {
            let mut command = Command::new("cargo");
            command
                .current_dir(&project)
                .env("CARGO_TARGET_DIR", project.join("target"))
                .env_remove("KANDELO_RUST_SDK_CRATES");
            command
        };
        assert!(cargo().args(["generate-lockfile", "--offline"]).status().unwrap().success());
        let before = std::fs::read(project.join("Cargo.lock")).unwrap();
        let host = String::from_utf8(Command::new("rustc").arg("-vV").output().unwrap().stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("host: ").map(str::to_owned))
            .unwrap();
        let command = args(&format!("check --locked --offline --target {host}"));
        let layout = crate::layout::Layout {
            libc_port: ports.join("libc"),
            crate_patches: ports.join("patches"),
            ..crate::layout::Layout::installed()
        };
        let config = overrides(&cargo, &command, &layout).unwrap();
        assert!(!config.is_empty());
        let result = cargo().args(&config).args(&command).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(std::fs::read(project.join("Cargo.lock")).unwrap(), before);
        let private = std::fs::read_to_string(
            project.join("target/kandelo-sdk-crates/Cargo.lock"),
        )
        .unwrap();
        assert!(private.contains("name = \"libc\"\nversion = \"0.2.185\"\n\n"), "{private}");
        let record =
            std::fs::read_to_string(project.join("target/kandelo-sdk-crates/ports.txt")).unwrap();
        let psm_sha = format!(
            "{:x}",
            Sha256::digest(std::fs::read(ports.join("patches/psm-0.1.32.patch")).unwrap())
        );
        assert!(
            record.ends_with(&format!(
                "libc\t0.2.191\t0.2.185\t{}\t-\npsm\t0.1.32\t0.1.32\t{}\t{psm_sha}\n",
                ports.join("libc").display(),
                ports.join("patches/psm-0.1.32.patch").display()
            )),
            "{record}"
        );

        // `cargo tree` shows the ports the build uses, not crates.io's.
        let tree = args(&format!("tree --locked --offline -q --target {host}"));
        let config = overrides(&cargo, &tree, &layout).unwrap();
        let result = cargo().args(&config).args(&tree).output().unwrap();
        let shown = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert!(
            shown.contains(&format!("libc v0.2.185 ({})", ports.join("libc").display())),
            "{shown}"
        );
        let port = project.join("target/kandelo-sdk-crates/psm-0.1.32");
        assert!(shown.contains(&format!("psm v0.1.32 ({})", port.display())), "{shown}");

        // A build that no longer locks a ported crate removes the record.
        std::fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"uses-ports\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(project.join("src/lib.rs"), "").unwrap();
        let unlocked = args(&format!("check --offline --target {host}"));
        assert!(overrides(&cargo, &unlocked, &layout).unwrap().is_empty());
        assert!(!project.join("target/kandelo-sdk-crates/ports.txt").exists());
        assert!(cargo().args(["generate-lockfile", "--offline"]).status().unwrap().success());
        std::fs::write(project.join("Cargo.lock"), &before).unwrap();
        std::fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"uses-ports\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\nlibc = \"0.2\"\npsm = \"0.1\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::remove_file(ports.join("patches/psm-0.1.32.patch")).unwrap();
        let error = overrides(&cargo, &command, &layout).unwrap_err();
        assert!(error.contains("psm 0.1.32, which has no Kandelo port"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
