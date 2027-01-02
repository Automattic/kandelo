//! The SDK's other tools: the binutils-style pass-throughs, `strip`,
//! `configure` and `pkg-config`.

use crate::Result;
use crate::arch::{WasmArch, tool_prefix};
use crate::flags::join;
use crate::toolchain::{find_llvm_dir, find_sysroot, sdk_config_site};
use std::process::Command;

fn run_with_env(program: &str, args: &[String], env: &[(String, String)]) -> i32 {
    match Command::new(program)
        .args(args)
        .envs(env.iter().cloned())
        .status()
    {
        Ok(status) => crate::exec::exit_code(program, status),
        Err(_) => 127,
    }
}

/// `llvm-ar`, `llvm-ranlib` or `llvm-nm` from the resolved LLVM tree.
pub fn llvm_passthrough(tool: &str, args: &[String]) -> Result<i32> {
    // The binutils-style tools are arch-independent and read no libc, so they
    // resolve only the LLVM tree. Resolving a whole toolchain would validate
    // the wasm32 sysroot and make wasm64-kandelo-ar fail in a tree that has only
    // sysroot64.
    let llvm_dir = find_llvm_dir()?;
    Ok(crate::exec::run_passthrough(&join(&llvm_dir, tool), args))
}

/// `strip`, which removes nothing from a Wasm module: the linker and wasm-opt
/// decide what it keeps, and Kandelo needs custom sections that LLVM's strip
/// would remove. A caller that names an output file still gets one.
pub fn strip(args: &[String]) -> Result<i32> {
    let mut output = None;
    let mut inputs = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = |option: &str| {
            args.next()
                .cloned()
                .ok_or_else(|| format!("strip: {option} needs an argument"))
        };
        match arg.as_str() {
            "-o" | "--output-file" => output = Some(value(arg)?),
            // The other options whose argument is a word of its own.
            "-F" | "-I" | "-O" | "-K" | "-N" | "-R" => {
                value(arg)?;
            }
            "--" => inputs.extend(args.by_ref().cloned()),
            _ if arg.starts_with("--output-file=") => {
                output = Some(arg["--output-file=".len()..].to_string());
            }
            _ if arg.starts_with("-o") => output = Some(arg[2..].to_string()),
            _ if arg.starts_with('-') && arg != "-" => {}
            _ => inputs.push(arg.clone()),
        }
    }
    let Some(output) = output else {
        return Ok(0);
    };
    let [input] = inputs.as_slice() else {
        return Err("strip: -o needs exactly one input file".into());
    };
    let same = |path: &str| std::fs::canonicalize(path).ok();
    if same(input).is_some() && same(input) == same(&output) {
        return Ok(0);
    }
    std::fs::copy(input, &output)
        .map_err(|error| format!("strip: cannot copy {input} to {output}: {error}"))?;
    Ok(0)
}

/// The environment `configure` runs under: the SDK's tools and the
/// cross-compilation cache (`config.site`), unless the caller exported its own.
pub fn configure_env(arch: WasmArch) -> Result<Vec<(String, String)>> {
    let prefix = tool_prefix(arch);
    let config_site = match std::env::var("CONFIG_SITE") {
        Ok(site) if !site.is_empty() => Some(site),
        _ => sdk_config_site()?,
    };
    let mut env = vec![
        ("CC".into(), format!("{prefix}-cc")),
        ("CXX".into(), format!("{prefix}-c++")),
        ("AR".into(), format!("{prefix}-ar")),
        ("RANLIB".into(), format!("{prefix}-ranlib")),
        ("NM".into(), format!("{prefix}-nm")),
        ("STRIP".into(), format!("{prefix}-strip")),
        ("PKG_CONFIG".into(), format!("{prefix}-pkg-config")),
        ("KANDELO_TARGET_ARCH".into(), arch.as_str().to_string()),
        // WHY: no CFLAGS, CXXFLAGS or LDFLAGS here. configure inherits the
        // caller's, set or unset. configure treats a set CFLAGS, even an
        // empty one, as the caller's choice, and applies autoconf's `-g -O2`
        // default only when it is unset, so exporting "" for an unset
        // variable built such packages with no optimization.
    ];
    if let Some(site) = config_site {
        env.push(("CONFIG_SITE".into(), site));
    }
    Ok(env)
}

/// `--host` is what the SDK's commands begin with, not the canonical name:
/// configure looks for `ar` and the like under exactly the name it is given.
pub fn configure_args(user_args: &[String], arch: WasmArch) -> Vec<String> {
    let host = tool_prefix(arch);
    let mut args = vec![format!("--host={host}"), "--prefix=/usr".to_string()];
    args.extend_from_slice(user_args);
    args
}

pub fn configure(arch: WasmArch, user_args: &[String]) -> Result<i32> {
    if user_args == ["--print-host"] {
        println!("{}", tool_prefix(arch));
        return Ok(0);
    }
    Ok(run_with_env(
        "./configure",
        &configure_args(user_args, arch),
        &configure_env(arch)?,
    ))
}

/// Anything under `kandelo/...` (the dep cache root) or a sysroot is
/// wasm-targeted, and so is a relative path: it names the caller's own build
/// tree (Ruby's `make install` checks its generated `ruby.tmp.pc` with
/// `PKG_CONFIG_PATH=.`), never a host package, which Nix lists by absolute
/// store path. Everything else is host-targeted (Nix-store host .pc files,
/// /usr/lib/pkgconfig, …) and is dropped.
fn is_kandelo_path(p: &str) -> bool {
    !p.starts_with('/')
        || p.contains("kandelo/")
        || p.contains("/sysroot/")
        || p.contains("/sysroot64/")
        || p.ends_with("/sysroot/lib/pkgconfig")
        || p.ends_with("/sysroot64/lib/pkgconfig")
}

/// The environment `pkg-config` runs under.
///
/// PKG_CONFIG_PATH is honoured from the caller but FILTERED to wasm-targeted
/// paths: Nix's pkg-config wrapper fills it with host buildInputs' .pc dirs,
/// which would otherwise win over the dependency flags a package build sets.
/// A path the resolver listed in KANDELO_DEP_PKG_CONFIG_PATH (every
/// dependency it installed for this package) is wasm-targeted by provenance,
/// whatever its cache root is called.
///
/// PKG_CONFIG_SYSROOT_DIR is intentionally not set: every .pc file the SDK
/// produces has absolute paths in `prefix=`, so prepending a sysroot would
/// corrupt the emitted -I/-L flags.
pub fn pkg_config_env(
    caller_path: &str,
    resolver_paths: &str,
    sysroot: &str,
) -> Vec<(String, String)> {
    let resolver: std::collections::HashSet<&str> = resolver_paths
        .split(':')
        .filter(|p| !p.is_empty())
        .collect();
    let filtered: Vec<&str> = caller_path
        .split(':')
        .filter(|p| !p.is_empty() && (is_kandelo_path(p) || resolver.contains(p)))
        .collect();
    vec![
        (
            "PKG_CONFIG_LIBDIR".into(),
            format!("{sysroot}/lib/pkgconfig:{sysroot}/share/pkgconfig"),
        ),
        ("PKG_CONFIG_PATH".into(), filtered.join(":")),
    ]
}

pub fn pkg_config(arch: WasmArch, args: &[String]) -> Result<i32> {
    let sysroot = find_sysroot(arch)?;
    let env = pkg_config_env(
        &std::env::var("PKG_CONFIG_PATH").unwrap_or_default(),
        &std::env::var("KANDELO_DEP_PKG_CONFIG_PATH").unwrap_or_default(),
        &sysroot,
    );
    Ok(run_with_env("pkg-config", args, &env))
}
