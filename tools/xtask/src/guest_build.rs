//! `xtask guest-build`: run a package build command inside a Kandelo machine.
//!
//! This checks the request and turns it into a plan: the mounts, the guest
//! environment and the command. The Node host then boots the machine and runs
//! it (`scripts/guest-build.ts`), because only it has host directories to
//! mount. Recipes reach this through `scripts/guest-build.sh`. See
//! docs/package-management.md, "Building inside Kandelo".

use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};

const USAGE: &str = "usage: xtask guest-build --kernel <kernel.wasm> --image <build.kandelo-disk> \
--workspace <dir> [--input <guest>=<host>]... [--env K=V]... --timeout-ms <n> --source-date-epoch <n> \
[--log <file>] [--delegate-sdk-tools <native kandelo-cc>] [--print-plan] -- <argv...>\n\
Exits with the guest command's status, or 124 when it ran out of time.";

/// Where the build's workspace appears inside the guest.
const WORKSPACE: &str = "/build";

/// Where the kernel serves its own memory (`SCRATCH_MOUNTS` in
/// crates/runtime-core/src/tmpfs.rs).
const KERNEL_TMPFS: &[&str] = &["/tmp", "/run", "/dev/shm"];

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Mount {
    mount_point: String,
    host_path: String,
    readonly: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    exclusive_native_writers: Option<bool>,
}

/// `GuestBuildPlan` in host/src/node-guest-build.ts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    kernel: String,
    image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<String>,
    workspace: String,
    mounts: Vec<Mount>,
    argv: Vec<String>,
    env: Vec<String>,
    cwd: &'static str,
    timeout_ms: u64,
    /// The native SDK driver, when SDK tools run natively
    /// (docs/sdk-guide.md, "Running SDK tools natively").
    #[serde(skip_serializing_if = "Option::is_none")]
    sdk_driver: Option<String>,
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    if args.first().is_none_or(|arg| arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let (flags, print) = match args.split_first() {
        Some((first, rest)) if first == "--print-plan" => (rest, true),
        _ => (args.as_slice(), false),
    };
    let plan = plan(flags)?;
    let json = serde_json::to_string(&plan).map_err(|error| error.to_string())?;
    if print {
        println!("{json}");
        return Ok(());
    }
    // The guest's HOME and TMPDIR; nothing in the guest creates them.
    for name in [".home", ".tmp"] {
        let path = format!("{}/{name}", plan.workspace);
        std::fs::create_dir_all(&path).map_err(|error| format!("{path}: {error}"))?;
    }
    let repo = crate::repo_root();
    // tsx opens a socket under TMPDIR, and a package build's own directory has
    // too long a name for one.
    let scratch = tempfile::Builder::new()
        .prefix("kandelo-guest-build.")
        .tempdir_in("/tmp")
        .map_err(|error| format!("/tmp: {error}"))?;
    let mut runner = Command::new("node")
        .arg(repo.join("node_modules/tsx/dist/cli.mjs"))
        .arg(repo.join("scripts/guest-build.ts"))
        .env("TMPDIR", scratch.path())
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start node: {error}"))?;
    let sent = runner.stdin.take().expect("piped").write_all(json.as_bytes());
    let status = runner.wait().map_err(|error| error.to_string())?;
    drop(scratch);
    if status.success() {
        return sent.map_err(|error| format!("send the plan: {error}"));
    }
    // The command's own status, for the recipe.
    std::process::exit(status.code().unwrap_or(1));
}

fn plan(args: &[String]) -> Result<Plan, String> {
    let mut single = BTreeMap::new();
    let mut inputs = Vec::new();
    let mut extra_env: Vec<(&str, &str)> = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(flag) = args.next().filter(|arg| *arg != "--") {
        if !flag.starts_with("--") {
            return Err(format!("expected a flag or -- before the command, got {flag:?}"));
        }
        let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let pair = || {
            value.split_once('=').filter(|(key, _)| !key.is_empty()).ok_or_else(|| {
                format!("{flag} expects a name and a value joined by '=', got {value:?}")
            })
        };
        match flag {
            "--kernel" | "--image" | "--workspace" | "--timeout-ms" | "--source-date-epoch" | "--log"
            | "--delegate-sdk-tools" => {
                if single.insert(flag, value).is_some() {
                    return Err(format!("{flag} given twice"));
                }
            }
            "--input" => inputs.push(pair()?),
            "--env" => extra_env.push(pair()?),
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    let argv: Vec<String> = args.map(str::to_string).collect();
    let required = |flag: &str| single.get(flag).copied().ok_or_else(|| format!("{flag} is required"));
    let number = |flag: &str| -> Result<u64, String> {
        let value = required(flag)?;
        value.parse().map_err(|_| format!("{flag} expects a non-negative integer, got {value:?}"))
    };
    let absolute = |label: &str, path: &str| {
        if path.starts_with('/') { Ok(path.to_string()) } else { Err(format!("{label} must be an absolute path: {path}")) }
    };

    let workspace = absolute("--workspace", required("--workspace")?)?;
    let epoch = number("--source-date-epoch")?;
    let timeout_ms = number("--timeout-ms")?;
    if timeout_ms == 0 {
        return Err("--timeout-ms must be positive".into());
    }
    if !argv.first().is_some_and(|program| program.starts_with('/')) {
        return Err("an absolute guest program must follow --".into());
    }

    // WHY exclusive: the workspace is the caller's private copy, and the caller
    // waits for the run, so no host process writes it meanwhile. Without that
    // the host filesystem refuses O_APPEND writes, because it could not report
    // where one ended, and every build log would fail.
    let mut mounts = vec![Mount {
        mount_point: WORKSPACE.into(),
        host_path: workspace.clone(),
        readonly: false,
        exclusive_native_writers: Some(true),
    }];
    for (guest, host) in inputs {
        check_input_path(guest)?;
        if mounts.iter().any(|mount| mount.mount_point == guest) {
            return Err(format!("{guest} is already mounted"));
        }
        if under(guest, WORKSPACE) {
            return Err(format!("{guest} is inside the {WORKSPACE} workspace"));
        }
        mounts.push(Mount {
            mount_point: guest.into(),
            host_path: absolute("--input's host directory", host)?,
            readonly: true,
            exclusive_native_writers: None,
        });
    }
    Ok(Plan {
        kernel: required("--kernel")?.into(),
        image: required("--image")?.into(),
        log: single.get("--log").map(|log| log.to_string()),
        workspace,
        mounts,
        argv,
        env: environment(epoch, &extra_env)?,
        cwd: WORKSPACE,
        timeout_ms,
        sdk_driver: single.get("--delegate-sdk-tools").map(|path| absolute("--delegate-sdk-tools", path)).transpose()?,
    })
}

fn under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn check_input_path(guest: &str) -> Result<(), String> {
    let parts: Vec<&str> = guest.split('/').skip(1).collect();
    if !guest.starts_with('/') || parts.is_empty() || parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
        return Err(format!("--input's guest path must be absolute and normalized: {guest}"));
    }
    // Build images link /var/run to /run and /var/lock to /run/lock, and a
    // mount is found by its canonical path.
    let canonical = [("/var/run", "/run"), ("/var/lock", "/run/lock")]
        .iter()
        .find(|(alias, _)| under(guest, alias))
        .map_or_else(|| guest.to_string(), |(alias, real)| format!("{real}{}", &guest[alias.len()..]));
    // The kernel would show its own tmpfs there instead of the input, and one
    // at exactly /tmp would replace the machine's /tmp with a read-only input.
    let shadow = KERNEL_TMPFS.iter().find(|prefix| under(&canonical, prefix));
    match shadow {
        Some(prefix) => Err(format!("{guest} is under the in-kernel tmpfs at {prefix}")),
        None => Ok(()),
    }
}

/// WHY HOME and TMPDIR are on the workspace: /tmp and /root are in the
/// kernel's own memory, where a large build's scratch files compete with every
/// file the machine holds. On the workspace they are ordinary host files.
///
/// WHY KANDELO_CC_DEFER_FORK_INSTRUMENTATION: the guest SDK prepares a program
/// for fork when it links it, so that it runs as linked. A package build hands
/// its programs to install_local_binary, which does that with the recipe's
/// settings and refuses a program that already is (docs/sdk-guide.md).
fn environment(epoch: u64, extra: &[(&str, &str)]) -> Result<Vec<String>, String> {
    let mut env: Vec<(&str, String)> = vec![
        ("PATH", "/usr/bin:/bin".into()),
        ("HOME", format!("{WORKSPACE}/.home")),
        ("TMPDIR", format!("{WORKSPACE}/.tmp")),
        ("LC_ALL", "C".into()),
        ("TZ", "UTC0".into()),
        ("SOURCE_DATE_EPOCH", epoch.to_string()),
        ("KANDELO_CC_DEFER_FORK_INSTRUMENTATION", "1".into()),
    ];
    let base = env.len();
    for (key, value) in extra {
        let name = !key.starts_with(|c: char| c.is_ascii_digit())
            && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if !name {
            return Err(format!("invalid environment entry: {key}"));
        }
        if let Some(position) = env.iter().position(|(own, _)| own == key) {
            return Err(if position < base {
                format!("{key} is set by the runner and cannot be replaced")
            } else {
                format!("--env {key} given twice")
            });
        }
        env.push((key, value.to_string()));
    }
    Ok(env.into_iter().map(|(key, value)| format!("{key}={value}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUIRED: &str = "--kernel /k --image /i --workspace /w --timeout-ms 1000 --source-date-epoch 7";

    fn try_plan(flags: &str, command: &[&str]) -> Result<Plan, String> {
        let words = flags.split_whitespace().chain(command.iter().copied());
        plan(&words.map(str::to_string).collect::<Vec<_>>())
    }

    #[track_caller]
    fn refused(flags: &str, expected: &str) {
        let error = try_plan(&format!("{REQUIRED} {flags}"), &["--", "/bin/sh"]).unwrap_err();
        assert!(error.contains(expected), "{flags}: {error}");
    }

    #[test]
    fn a_request_becomes_mounts_environment_and_command() {
        let flags = format!("{REQUIRED} --log /l --delegate-sdk-tools /d/cc --input /deps/zlib=/z --env CC=cc");
        let plan = try_plan(&flags, &["--env", "CFLAGS=-O2 -g", "--", "/bin/sh", "-c", "make -- -j2"]).unwrap();
        assert_eq!((plan.kernel.as_str(), plan.image.as_str(), plan.timeout_ms), ("/k", "/i", 1000));
        assert_eq!((plan.log.as_deref(), plan.sdk_driver.as_deref()), (Some("/l"), Some("/d/cc")));
        assert_eq!(plan.argv, ["/bin/sh", "-c", "make -- -j2"]);
        let mount = |guest: &str, host: &str, readonly, exclusive_native_writers| Mount {
            mount_point: guest.into(),
            host_path: host.into(),
            readonly,
            exclusive_native_writers,
        };
        assert_eq!(plan.mounts, [mount("/build", "/w", false, Some(true)), mount("/deps/zlib", "/z", true, None)]);
        assert_eq!(
            plan.env,
            [
                "PATH=/usr/bin:/bin",
                "HOME=/build/.home",
                "TMPDIR=/build/.tmp",
                "LC_ALL=C",
                "TZ=UTC0",
                "SOURCE_DATE_EPOCH=7",
                "KANDELO_CC_DEFER_FORK_INSTRUMENTATION=1",
                "CC=cc",
                "CFLAGS=-O2 -g",
            ]
        );
    }

    #[test]
    fn an_input_is_not_mounted_where_the_guest_could_not_see_it() {
        for path in ["/tmp", "/tmp/x", "/run/x", "/var/run", "/var/run/x", "/var/lock/x", "/dev/shm/x"] {
            refused(&format!("--input {path}=/x"), "tmpfs");
        }
        for path in ["/var/log", "/var/tmp", "/var/runtime", "/var/locks"] {
            try_plan(&format!("{REQUIRED} --input {path}=/x"), &["--", "/bin/sh"]).unwrap();
        }
        refused("--input /build=/x", "already mounted");
        refused("--input /a=/x --input /a=/y", "already mounted");
        refused("--input /build/a=/x", "inside the /build workspace");
        for path in ["/", "a", "/a/", "/a//b", "/a/../b"] {
            refused(&format!("--input {path}=/x"), "normalized");
        }
        refused("--input /a=x", "absolute path");
    }

    #[test]
    fn mistakes_are_named() {
        refused("--bogus x", "unknown flag --bogus");
        refused("stray", "before the command");
        refused("--input nohost", "--input expects");
        refused("--kernel /again", "--kernel given twice");
        refused("--env PATH=/x", "PATH is set by the runner");
        refused("--env A=1 --env A=2", "--env A given twice");
        refused("--env 1A=x", "invalid environment entry");
        refused("--delegate-sdk-tools cc", "absolute path");
        assert!(try_plan("--kernel", &[]).unwrap_err().contains("--kernel needs a value"));
        assert!(try_plan("--kernel /k --workspace /w --timeout-ms 1 --source-date-epoch 0", &["--", "/bin/sh"])
            .unwrap_err()
            .contains("--image is required"));
        for command in [&["--"][..], &["--", "sh"]] {
            assert!(try_plan(REQUIRED, command).unwrap_err().contains("absolute guest program"));
        }
        for (from, to, expected) in [
            ("--timeout-ms 1000", "--timeout-ms soon", "non-negative integer"),
            ("--timeout-ms 1000", "--timeout-ms 0", "must be positive"),
            ("--source-date-epoch 7", "--source-date-epoch -1", "non-negative integer"),
            ("--workspace /w", "--workspace w", "absolute path"),
        ] {
            let error = try_plan(&REQUIRED.replace(from, to), &["--", "/bin/sh"]).unwrap_err();
            assert!(error.contains(expected), "{to}: {error}");
        }
    }
}
