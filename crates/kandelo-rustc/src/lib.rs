//! The Kandelo SDK's Rust entry points: `rustc`, `cargo`, `rustdoc` and
//! `clippy-driver`, selected by the name the program runs as. Kandelo and the
//! build machine run this same program; they differ only in where the SDK's
//! pieces are (`layout`). Cargo probes and build scripts use the same
//! compiler and matching prebuilt std as user crates.

pub type Result<T> = std::result::Result<T, String>;

mod abi_contract;
pub mod layout;
#[cfg(not(target_os = "kandelo"))]
pub mod package_env;
mod sdk_cargo;
mod sdk_crates;
mod sdk_identity;
#[cfg(not(target_os = "kandelo"))]
pub mod sysroot;

use layout::Layout;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Turns off link-time preparation. Package recipes set it: their install
/// step prepares linked programs under the package's own fork policy.
const PREPARE: &str = "KANDELO_RUSTC_PREPARE";

pub fn tool_main(tool: &str, args: &[String]) -> Result<i32> {
    match tool {
        "cargo" | "wasm32-kandelo-cargo" => sdk_cargo::run(args),
        "rustdoc" => rustdoc_main(args),
        "clippy-driver" => clippy_main(args),
        #[cfg(not(target_os = "kandelo"))]
        "kandelo-rust-sysroot" => sysroot::main(args),
        #[cfg(not(target_os = "kandelo"))]
        "kandelo-rust-export-overlay" => sysroot::export_overlay(args),
        #[cfg(not(target_os = "kandelo"))]
        "kandelo-rust-package-env" => package_env::main(args),
        _ => compiler_main(args),
    }
}

fn compiler_arguments(layout: &Layout, args: &[String]) -> Vec<String> {
    let mut compiler_args = vec!["-Zunstable-options".to_owned()];
    if !args
        .iter()
        .any(|arg| arg == "--sysroot" || arg.starts_with("--sysroot="))
    {
        compiler_args.extend(["--sysroot".to_owned(), layout.sysroot.display().to_string()]);
    }
    if layout.panic_abort && args.iter().any(|arg| arg == "--test") {
        // WHY: the target aborts on panic. libtest's subprocess harness can
        // report failures and expected panics without an unwinder.
        compiler_args.push("-Zpanic-abort-tests".to_owned());
    }
    // Explicit caller options retain their usual last-option precedence.
    compiler_args.extend_from_slice(args);
    compiler_args
}

/// The linker options that make the SDK's C driver, which links Rust
/// programs, optimize one as far as the compiler did. rustc tells a linker
/// for Wasm nothing about that.
///
/// The driver optimizes a program only if it cannot fork. Optimizing drops
/// DWARF, so a build that keeps source lines asks for none. Function names
/// stay unless the build strips them: backtraces print them.
fn link_optimization(layout: &Layout, args: &[String]) -> Vec<String> {
    let for_kandelo = option_value(args, "--target").map_or(layout.native, |target| {
        Path::new(target).file_stem().is_some_and(|stem| stem == layout::TARGET)
    });
    if !for_kandelo || !emits_link(args) {
        return Vec::new();
    }
    // Both shorthands and their long forms are repeatable; the last one wins.
    let mut level = "0";
    let mut lines = false;
    let mut strip = "none";
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        let option = match arg {
            "-O" => "opt-level=3",
            "-g" => "debuginfo=2",
            "-C" | "--codegen" => rest.next().unwrap_or_default(),
            _ => arg
                .strip_prefix("--codegen=")
                .or_else(|| arg.strip_prefix("-C"))
                .unwrap_or_default(),
        };
        match option.split_once('=') {
            Some(("opt-level", value)) => level = value,
            Some(("debuginfo", value)) => lines = !matches!(value, "0" | "none"),
            Some(("strip", value)) => strip = value,
            _ => {}
        }
    }
    if lines && strip == "none" {
        level = "0";
    }
    let mut options = vec![format!("-Clink-arg=-O{level}")];
    if strip != "symbols" {
        options.push("-Clink-arg=-Wl,--keep-section=name".to_owned());
    }
    options
}

fn rustdoc_arguments(layout: &Layout, args: &[String]) -> Vec<String> {
    let mut options = compiler_arguments(layout, args);
    if args.iter().any(|arg| arg == "--test")
        && !args
            .iter()
            .any(|arg| arg == "--test-builder" || arg.starts_with("--test-builder="))
    {
        // The SDK compiler prepares linked doctest executables through the
        // same fork-instrumentation path as ordinary Cargo artifacts.
        let caller_start = options.len() - args.len();
        options.splice(
            caller_start..caller_start,
            ["--test-builder".to_owned(), layout.compiler.display().to_string()],
        );
    }
    options
}

fn clippy_arguments(args: &[String]) -> &[String] {
    // Cargo supplies its rustc path before compiler flags when invoking a
    // workspace wrapper. Remove it before injecting our sysroot flags: the
    // upstream driver's wrapper detection requires it to be the first arg.
    match args
        .first()
        .and_then(|arg| Path::new(arg).file_stem())
        .and_then(|name| name.to_str())
    {
        Some("rustc" | "kandelo-rustc" | "wasm32-kandelo-rustc" | "rustc-kandelo") => &args[1..],
        _ => args,
    }
}

fn rustdoc_main(args: &[String]) -> Result<i32> {
    let layout = Layout::current()?;
    let error = Command::new(&layout.rustdoc)
        .args(rustdoc_arguments(&layout, args))
        .exec();
    Err(format!("starting rustdoc: {error}"))
}

fn clippy_main(args: &[String]) -> Result<i32> {
    let layout = Layout::current()?;
    run_compiler(&layout, &layout.clippy_driver, clippy_arguments(args))
}

pub fn compiler_main(args: &[String]) -> Result<i32> {
    let layout = Layout::current()?;
    run_compiler(&layout, &layout.rustc, args)
}

fn run_compiler(layout: &Layout, compiler: &Path, args: &[String]) -> Result<i32> {
    let mut compiler_args = compiler_arguments(layout, args);
    // Before the caller's own options, whose `-Clink-arg=-O...` then wins.
    let caller_start = compiler_args.len() - args.len();
    compiler_args.splice(caller_start..caller_start, link_optimization(layout, args));
    if sdk_cargo::verbose_version_query(args) {
        return sdk_cargo::compiler_version(layout, compiler, &compiler_args);
    }
    // Queries, metadata-only compiles and builds whose recipe prepares its
    // own outputs need no post-link work. Replace this wrapper so they do not
    // keep an extra process and fork snapshot.
    if !emits_link(args) || std::env::var_os(PREPARE).is_some_and(|value| value == "0") {
        let error = Command::new(compiler).args(&compiler_args).exec();
        return Err(format!("starting {}: {error}", compiler.display()));
    }
    let reports_artifacts = option_value(args, "--error-format") == Some("json")
        && option_value(args, "--json")
            .is_some_and(|options| options.split(',').any(|option| option == "artifacts"));
    let mut outputs = Vec::new();
    let status = if reports_artifacts {
        use std::io::{BufRead, Write};
        use std::process::Stdio;
        let mut child = preparing_compiler(compiler, &compiler_args)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("starting {}: {error}", compiler.display()))?;
        let mut stderr = std::io::BufReader::new(child.stderr.take().expect("piped stderr"));
        let mut line = Vec::new();
        while stderr
            .read_until(b'\n', &mut line)
            .map_err(|error| error.to_string())?
            != 0
        {
            // Preserve Cargo's diagnostic/artifact stream byte for byte.
            std::io::stderr()
                .write_all(&line)
                .map_err(|error| error.to_string())?;
            if let Some(output) = linked_artifact(&line) {
                if !outputs.contains(&output) {
                    outputs.push(output);
                }
            }
            line.clear();
        }
        child.wait().map_err(|error| error.to_string())?
    } else {
        preparing_compiler(compiler, &compiler_args)
            .status()
            .map_err(|error| format!("starting {}: {error}", compiler.display()))?
    };
    if !status.success() {
        return Ok(status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
    }
    if reports_artifacts {
        if outputs.is_empty() {
            return Err("compiler emitted no link artifact notification".into());
        }
    } else {
        // Direct rustc callers may request human diagnostics. Ask for output
        // names only when there was no artifact stream to supply real paths.
        let names = Command::new(compiler)
            .args(&compiler_args)
            .arg("--print=file-names")
            .output()
            .map_err(|error| format!("reading Rust output names: {error}"))?;
        if !names.status.success() {
            return Err(format!(
                "reading Rust output names: {}",
                String::from_utf8_lossy(&names.stderr)
            ));
        }
        let directory = option_value(args, "--out-dir").unwrap_or(".");
        for name in String::from_utf8(names.stdout)
            .map_err(|error| error.to_string())?
            .lines()
        {
            let link_output = option_value(args, "--emit")
                .and_then(|emit| emit.split(',').find_map(|kind| kind.strip_prefix("link=")));
            outputs.push(
                link_output
                    .or_else(|| option_value(args, "-o"))
                    .map(PathBuf::from)
                    .unwrap_or_else(|| Path::new(directory).join(name)),
            );
        }
    }
    for output in outputs {
        if !is_wasm(&output)? {
            continue;
        }
        prepare(layout, &output)?;
    }
    Ok(0)
}

/// The compiler, for a link whose output `prepare` finishes. Inside Kandelo
/// the C driver rustc links through fork-instruments programs itself. It must
/// leave these alone: `prepare` also keeps names and source lines, and the
/// instrumenter refuses a program that is already instrumented.
fn preparing_compiler(compiler: &Path, args: &[String]) -> Command {
    let mut command = Command::new(compiler);
    command.args(args).env("KANDELO_CC_DEFER_FORK_INSTRUMENTATION", "1");
    command
}

/// Whether a linked output is a WebAssembly module. Build scripts and
/// proc-macros link for the build machine and stay as they are.
fn is_wasm(output: &Path) -> Result<bool> {
    use std::io::Read;
    let mut magic = [0; 8];
    let mut file = std::fs::File::open(output)
        .map_err(|error| format!("reading {}: {error}", output.display()))?;
    match file.read_exact(&mut magic) {
        Ok(()) => Ok(&magic == b"\0asm\x01\0\0\0"),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(format!("reading {}: {error}", output.display())),
    }
}

/// Every linked Wasm output needs the same preparation, including non-fork
/// executables that capture backtraces. Missing DWARF is normal for release
/// builds; invalid debug metadata is an error.
fn prepare(layout: &Layout, output: &Path) -> Result<()> {
    // rust-lld leaves its start section, unlike the C driver. The instrumenter
    // takes none.
    let linked = std::fs::read(output).map_err(|error| format!("reading {}: {error}", output.display()))?;
    if let Some(explicit) = wasm_artifact::with_explicit_start(&linked)
        .map_err(|error| format!("{}: {}", output.display(), error.0))?
    {
        std::fs::write(output, explicit).map_err(|error| format!("writing {}: {error}", output.display()))?;
    }
    let (program, arguments) = layout
        .instrumenter
        .split_first()
        .ok_or("the SDK names no fork instrumenter")?;
    // Quiet unless it fails: Cargo caches a compiler's output and replays
    // it on every later build that finds the unit fresh.
    let result = Command::new(program)
        .args(arguments)
        .arg(output)
        .arg("-o")
        .arg(output)
        .args(["--keep-names", "--debug-map-if-present"])
        .output()
        .map_err(|error| format!("starting wasm-fork-instrument: {error}"))?;
    if !result.status.success() {
        return Err(format!(
            "preparing Rust executable {} failed ({}):\n{}{}",
            output.display(),
            result.status,
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    let prepared = std::fs::read(output)
        .map_err(|error| format!("reading {}: {error}", output.display()))?;
    if let Some(stamped) = abi_contract::stamp(&prepared, env!("KANDELO_GUEST_PROGRAM_ABI_DIGEST"))? {
        std::fs::write(output, stamped)
            .map_err(|error| format!("stamping {}: {error}", output.display()))?;
    }
    Ok(())
}

fn option_value<'a>(args: &'a [String], option: &str) -> Option<&'a str> {
    args.iter().enumerate().rev().find_map(|(index, arg)| {
        if arg == option {
            args.get(index + 1).map(String::as_str)
        } else {
            arg.strip_prefix(option).and_then(|suffix| {
                suffix
                    .strip_prefix('=')
                    .or_else(|| (option == "-o" && !suffix.is_empty()).then_some(suffix))
            })
        }
    })
}

fn emits_link(args: &[String]) -> bool {
    if args.iter().any(|arg| {
        arg == "--print"
            || arg.starts_with("--print=")
            || matches!(arg.as_str(), "-vV" | "-V" | "--version" | "-h" | "--help")
    }) {
        return false;
    }
    option_value(args, "--emit").is_none_or(|emit| {
        emit.split(',')
            .any(|kind| kind.split('=').next() == Some("link"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn installed() -> Layout {
        Layout::installed()
    }

    #[test]
    fn links_this_program_prepares_are_left_uninstrumented_by_the_c_driver() {
        let command = preparing_compiler(Path::new("rustc"), &["main.rs".into()]);
        assert!(command.get_envs().any(|(name, value)| {
            name == "KANDELO_CC_DEFER_FORK_INSTRUMENTATION" && value == Some("1".as_ref())
        }));
    }
    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).into()).collect()
    }
    #[test]
    fn links_are_optimized_as_far_as_the_program_was_compiled() {
        let target = "--target=wasm32-unknown-kandelo-std";
        let native = installed();
        let mut cross = installed();
        cross.native = false;
        let names = "-Clink-arg=-Wl,--keep-section=name";
        let level = |layout: &Layout, values: &[&str]| link_optimization(layout, &args(values));
        for (options, expected) in [
            (&["a.rs"][..], "-Clink-arg=-O0"),
            (&["-O", "a.rs"], "-Clink-arg=-O3"),
            (&["-C", "opt-level=s", "a.rs"], "-Clink-arg=-Os"),
            (&["-Copt-level=1", "--codegen=opt-level=2", "a.rs"], "-Clink-arg=-O2"),
            // Source lines come from DWARF, which optimizing would drop.
            (&["-O", "-Cdebuginfo=1", "a.rs"], "-Clink-arg=-O0"),
            (&["-O", "-Cdebuginfo=1", "-Cstrip=debuginfo", "a.rs"], "-Clink-arg=-O3"),
            (&["-O", "-Cdebuginfo=0", "a.rs"], "-Clink-arg=-O3"),
        ] {
            assert_eq!(level(&native, options), [expected, names], "{options:?}");
        }
        assert_eq!(level(&native, &["-O", "-C", "strip=symbols", "a.rs"]), ["-Clink-arg=-O3"]);
        // Build scripts and proc macros of a cross build link for the build machine.
        assert!(level(&cross, &["-O", "a.rs"]).is_empty());
        assert_eq!(level(&cross, &["-O", target, "a.rs"]), ["-Clink-arg=-O3", names]);
        assert!(level(&native, &["-O", "--emit=metadata", "a.rs"]).is_empty());
    }
    #[test]
    fn doctests_use_the_preparing_compiler_and_keep_explicit_builders() {
        let options = rustdoc_arguments(&installed(), &args(&["--test", "lib.rs"]));
        assert_eq!(
            option_value(&options, "--test-builder"),
            Some("/usr/bin/rustc")
        );
        assert!(options.iter().any(|arg| arg == "-Zpanic-abort-tests"));
        let options =
            rustdoc_arguments(&installed(), &args(&["--test", "--test-builder=/custom/rustc", "lib.rs"]));
        assert_eq!(
            option_value(&options, "--test-builder"),
            Some("/custom/rustc")
        );
        assert!(!options.iter().any(|arg| arg == "/usr/bin/rustc"));
        assert!(
            !rustdoc_arguments(&installed(), &args(&["lib.rs"]))
                .iter()
                .any(|arg| arg == "--test-builder")
        );
    }
    #[test]
    fn clippy_workspace_wrappers_strip_only_the_compiler_path() {
        let wrapped = args(&["/usr/bin/rustc", "--crate-name", "demo", "--emit=metadata"]);
        assert_eq!(clippy_arguments(&wrapped), &wrapped[1..]);
        let direct = args(&["--crate-name", "demo", "src/main.rs"]);
        assert_eq!(clippy_arguments(&direct), direct);
    }
    #[test]
    fn test_harness_uses_abort_subprocesses_and_preserves_caller_options() {
        assert!(
            !compiler_arguments(&installed(), &args(&["main.rs"]))
                .iter()
                .any(|arg| arg == "-Zpanic-abort-tests")
        );
        let options = compiler_arguments(&installed(), &args(&["--test", "--sysroot=/custom", "test.rs"]));
        assert!(options.iter().any(|arg| arg == "-Zpanic-abort-tests"));
        assert!(!options.iter().any(|arg| arg == "/usr"));
        assert_eq!(options.last().unwrap(), "test.rs");
    }
    #[test]
    fn cargo_probes_and_checks_do_not_prepare_outputs() {
        for values in [
            vec!["-vV"],
            vec!["--print", "cfg"],
            vec!["--print=file-names"],
            vec!["--emit=dep-info,metadata"],
            vec!["--emit", "metadata=out.rmeta"],
        ] {
            assert!(!emits_link(&args(&values)), "{values:?}");
        }
        assert!(emits_link(&args(&["--emit=dep-info,metadata,link"])));
        assert!(emits_link(&args(&["main.rs"])));
        assert!(emits_link(&args(&["--emit=link=custom-output"])));
        assert_eq!(
            option_value(&args(&["-ocustom-output"]), "-o"),
            Some("custom-output")
        );
        assert_eq!(
            option_value(&args(&["--out-dir", "a b"]), "--out-dir"),
            Some("a b")
        );
        assert_eq!(
            option_value(&args(&["--out-dir=a b"]), "--out-dir"),
            Some("a b")
        );
    }
}

fn linked_artifact(line: &[u8]) -> Option<std::path::PathBuf> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    if value.get("$message_type")?.as_str()? != "artifact" || value.get("emit")?.as_str()? != "link"
    {
        return None;
    }
    value
        .get("artifact")?
        .as_str()
        .map(std::path::PathBuf::from)
}

#[cfg(test)]
mod artifact_tests {
    use super::*;
    #[test]
    fn compiler_artifact_paths_preserve_spaces_and_escapes() {
        assert_eq!(linked_artifact(br#"{"$message_type":"artifact","artifact":"/work/a b/quoted\".wasm","emit":"link"}"#),
            Some(std::path::PathBuf::from("/work/a b/quoted\".wasm")));
        assert_eq!(
            linked_artifact(
                br#"{"$message_type":"artifact","artifact":"/work/check.rmeta","emit":"metadata"}"#
            ),
            None
        );
        assert_eq!(
            linked_artifact(br#"{"$message_type":"diagnostic","message":"error"}"#),
            None
        );
        assert_eq!(linked_artifact(b"ordinary stderr\n"), None);
    }
}
