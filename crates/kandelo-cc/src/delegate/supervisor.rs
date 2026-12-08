//! `kandelo-cc delegate`: the build machine's half of SDK tool delegation.
//!
//! The host service starts this program in its own process group with the
//! request on file descriptor 3 and reads its report from file descriptor 4.
//! It answers `refuse <reason>` and exits, or `accept stdin=<consume|none>`,
//! then `pid <n>` once the tool runs, then `exit <status>` or
//! `signal <NAME>` when the tool ends. The tool is this program again,
//! running as the SDK tool the guest asked for, with the translated
//! arguments, the guest's umask and resource limits, and an environment
//! built from scratch.
//!
//! Signals go to the tool's own process group, as a terminal would send
//! them; this process is outside it, so it always outlives the tool and
//! reports how the tool ended.

use super::mapping::{self, Access, PathMap, Plan, Root, StdoutMode};
use super::translate::Translation;
use super::{Tool, decode_fields};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};

/// Environment variable through which the supervisor hands the tool its
/// host-to-guest prefix maps (`host=guest` lines). Only the build machine's
/// driver reads it, and the supervisor builds the tool's environment itself,
/// so a guest cannot set it.
pub const PREFIX_MAPS_ENV: &str = "KANDELO_CC_DELEGATED_PREFIX_MAPS";

#[cfg(target_os = "macos")]
type ModeT = u16;
#[cfg(not(target_os = "macos"))]
type ModeT = u32;

#[repr(C)]
struct RLimit {
    cur: u64,
    max: u64,
}

#[cfg(target_os = "macos")]
const RLIM_INFINITY: u64 = (1 << 63) - 1;
#[cfg(not(target_os = "macos"))]
const RLIM_INFINITY: u64 = u64::MAX;
const RLIMIT_CPU: i32 = 0;
const RLIMIT_FSIZE: i32 = 1;

unsafe extern "C" {
    fn umask(mask: ModeT) -> ModeT;
    fn getrlimit(resource: i32, limit: *mut RLimit) -> i32;
    fn setrlimit(resource: i32, limit: *const RLimit) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;

/// Native signal numbers by name, for reporting how the tool ended.
#[cfg(target_os = "macos")]
const NATIVE_SIGNALS: &[(&str, i32)] = &[
    ("HUP", 1), ("INT", 2), ("QUIT", 3), ("ILL", 4), ("TRAP", 5), ("ABRT", 6), ("FPE", 8),
    ("KILL", 9), ("BUS", 10), ("SEGV", 11), ("SYS", 12), ("PIPE", 13), ("ALRM", 14), ("TERM", 15),
    ("XCPU", 24), ("XFSZ", 25), ("USR1", 30), ("USR2", 31),
];
#[cfg(not(target_os = "macos"))]
const NATIVE_SIGNALS: &[(&str, i32)] = &[
    ("HUP", 1), ("INT", 2), ("QUIT", 3), ("ILL", 4), ("TRAP", 5), ("ABRT", 6), ("BUS", 7),
    ("FPE", 8), ("KILL", 9), ("USR1", 10), ("SEGV", 11), ("USR2", 12), ("PIPE", 13), ("ALRM", 14),
    ("TERM", 15), ("XCPU", 24), ("XFSZ", 25), ("SYS", 31),
];

struct Request {
    name: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    cwd: String,
    umask: Option<u32>,
    rlimits: Vec<(i32, u64, u64)>,
    roots: Vec<Root>,
    /// Guest mount points: their host roots become prefix maps.
    mounts: Vec<String>,
    translations: Vec<(String, String)>,
    tool_env: Vec<(String, String)>,
    sysroot: Option<String>,
    glue: Option<String>,
    tmpdir: Option<String>,
}

fn pair(text: &str) -> Result<(String, String), String> {
    text.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("malformed environment entry {text:?}"))
}

fn limit_value(text: &str) -> Result<u64, String> {
    if text == "inf" {
        return Ok(RLIM_INFINITY);
    }
    text.parse().map_err(|_| format!("malformed resource limit {text:?}"))
}

fn parse(bytes: &[u8]) -> Result<Request, String> {
    let mut request = Request {
        name: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        cwd: String::new(),
        umask: None,
        rlimits: Vec::new(),
        roots: Vec::new(),
        mounts: Vec::new(),
        translations: Vec::new(),
        tool_env: Vec::new(),
        sysroot: None,
        glue: None,
        tmpdir: None,
    };
    for (key, value) in decode_fields(bytes)? {
        match key.as_str() {
            "name" => request.name = value,
            "arg" => request.args.push(value),
            "env" => request.env.push(pair(&value)?),
            "cwd" => request.cwd = value,
            "umask" => request.umask = Some(value.parse().map_err(|_| "malformed umask")?),
            "rlimit-cpu" | "rlimit-fsize" => {
                let (cur, max) = value.split_once(' ').ok_or("malformed resource limit")?;
                let resource = if key == "rlimit-cpu" { RLIMIT_CPU } else { RLIMIT_FSIZE };
                request.rlimits.push((resource, limit_value(cur)?, limit_value(max)?));
            }
            "mount" | "sdk-root" => {
                let mut parts = value.splitn(3, ' ');
                let (mode, guest, host) = match key.as_str() {
                    "mount" => (parts.next(), parts.next(), parts.next()),
                    _ => (Some("ro"), parts.next(), parts.next()),
                };
                let (Some(mode), Some(guest), Some(host)) = (mode, guest, host) else {
                    return Err(format!("malformed {key} field"));
                };
                if key == "mount" {
                    request.mounts.push(guest.into());
                }
                request.roots.push(Root { guest: guest.into(), host: host.into(), writable: mode == "rw" });
            }
            "translate" => {
                let (host, guest) = value.split_once(' ').ok_or("malformed translate field")?;
                request.translations.push((host.into(), guest.into()));
            }
            "tool-env" => request.tool_env.push(pair(&value)?),
            "sdk-sysroot" => request.sysroot = Some(value),
            "sdk-glue" => request.glue = Some(value),
            "tmpdir" => request.tmpdir = Some(value),
            other => return Err(format!("unknown request field {other:?}")),
        }
    }
    Ok(request)
}

/// Copy `input` to `output` a line at a time, rewriting each line.
fn relay_lines(input: impl Read, mut output: impl Write, rewrite: impl Fn(&[u8]) -> Vec<u8>) {
    let mut reader = BufReader::with_capacity(64 * 1024, input);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if output.write_all(&rewrite(&line)).is_err() {
                    // The reader went away; keep draining so the tool is not
                    // blocked on a full pipe.
                    let _ = std::io::copy(&mut reader, &mut std::io::sink());
                    break;
                }
                let _ = output.flush();
            }
        }
    }
}

fn rewrite_file(path: &str, rewrite: impl Fn(&[u8]) -> Vec<u8>) -> Result<(), String> {
    let Ok(bytes) = std::fs::read(path) else { return Ok(()) };
    let rewritten = rewrite(&bytes);
    if rewritten != bytes {
        std::fs::write(path, rewritten).map_err(|error| format!("cannot rewrite {path}: {error}"))?;
    }
    Ok(())
}

fn apply_limits(request: &Request) {
    if let Some(mask) = request.umask {
        // SAFETY: umask has no memory effects.
        unsafe { umask((mask & 0o777) as ModeT) };
    }
    for &(resource, cur, max) in &request.rlimits {
        let mut current = RLimit { cur: RLIM_INFINITY, max: RLIM_INFINITY };
        // SAFETY: `current` is a valid rlimit for the call to fill.
        if unsafe { getrlimit(resource, &mut current) } != 0 {
            continue;
        }
        // Only ever lower a limit: a guest limit above the build machine's
        // own cannot be granted, and the native tool keeps the host's.
        let wanted = RLimit { cur: cur.min(current.cur), max: max.min(current.max) };
        let wanted = RLimit { cur: wanted.cur.min(wanted.max), max: wanted.max };
        // SAFETY: `wanted` is a valid rlimit.
        unsafe { setrlimit(resource, &wanted) };
    }
}

/// The tool's environment: the operator's, without anything a guest tool
/// would not have seen, plus what the guest gave its tool.
fn tool_environment(request: &Request, plan: &Plan, map: &PathMap) -> Vec<(String, String)> {
    let passthrough = mapping::passthrough_environment(&request.env);
    let guest_keys: Vec<&str> = passthrough.iter().map(|(k, _)| k.as_str()).collect();
    let mut env: Vec<(String, String)> = request
        .tool_env
        .iter()
        .filter(|(key, value)| {
            // The operator's toolchain choice stays: which LLVM and which
            // compiler-facts plugin build the native SDK. Everything else a
            // guest may not set is the guest's to decide, so the operator's
            // value would make the native tool differ from the guest's.
            let operator_toolchain = matches!(key.as_str(), "WASM_POSIX_LLVM_DIR" | "WASM_POSIX_CALLTYPES_PLUGIN");
            (operator_toolchain || mapping::environment_refusal(&[(key.clone(), value.clone())]).is_none())
                && !key.starts_with("WASM_POSIX_DEP_")
                && !guest_keys.contains(&key.as_str())
                && !matches!(key.as_str(), "KANDELO_FICTIONS" | "SOURCE_DATE_EPOCH" | "TZ" | "LANG" | "TERM" | "TMPDIR" | "PWD" | "WASM_POSIX_INVOKED_AS")
                && !key.starts_with("LC_")
                && key != PREFIX_MAPS_ENV
        })
        .cloned()
        .collect();
    env.extend(passthrough);
    if let Some(sysroot) = &request.sysroot {
        env.push(("WASM_POSIX_SYSROOT".into(), sysroot.clone()));
    }
    if let Some(glue) = &request.glue {
        env.push(("WASM_POSIX_GLUE_DIR".into(), glue.clone()));
    }
    // Temporary files: the guest's TMPDIR when the host can reach and write
    // it, otherwise the service's private directory, which `run` maps back
    // to the guest's TMPDIR in what the tool prints.
    let guest_tmp = request.env.iter().find(|(k, _)| k == "TMPDIR").map(|(_, v)| v.as_str());
    let tmp = guest_tmp
        .filter(|t| t.starts_with('/'))
        .and_then(|t| mapping::Mapper::new(map, &request.cwd).ok()?.path(t, Access::Write).ok())
        .filter(|t| std::path::Path::new(t).is_dir())
        .or_else(|| request.tmpdir.clone());
    if let Some(tmp) = tmp {
        env.push(("TMPDIR".into(), tmp));
    }
    env.push(("WASM_POSIX_INVOKED_AS".into(), request.name.clone()));
    env.push(("PWD".into(), plan.host_cwd.clone()));
    // Debug info and `__FILE__` for files on the mounts, and clang's own
    // headers. Not the SDK sysroot and glue: the driver already maps those
    // to the same stable paths on both systems.
    let maps: Vec<String> = map
        .roots()
        .iter()
        .filter(|root| request.mounts.contains(&root.guest))
        .map(|root| (root.host.clone(), root.guest.clone()))
        .chain(request.translations.iter().cloned())
        .map(|(host, guest)| format!("{host}={guest}"))
        .collect();
    env.push((PREFIX_MAPS_ENV.into(), maps.join("\n")));
    env
}

fn run(bytes: &[u8], report: &mut File) -> Result<(), String> {
    let request = parse(bytes)?;
    let refuse = |report: &mut File, reason: &str| -> Result<(), String> {
        writeln!(report, "refuse {}", reason.replace('\n', " ")).map_err(|e| e.to_string())
    };
    let Some(tool) = Tool::from_driver_name(&request.name) else {
        return refuse(report, &format!("{} is not a delegated SDK tool", request.name));
    };
    if let Some(reason) = mapping::environment_refusal(&request.env) {
        return refuse(report, &reason);
    }
    let map = match PathMap::new(request.roots.clone()) {
        Ok(map) => map,
        Err(reason) => return refuse(report, &reason),
    };
    let plan = match mapping::plan(tool, &request.args, &request.cwd, &map) {
        Ok(plan) => plan,
        Err(reason) => return refuse(report, &reason),
    };
    let env = tool_environment(&request, &plan, &map);
    // A tool can name one of its temporary files, as wasm-ld does in a
    // warning about clang's temporary object for a compile-and-link. In the
    // service's private directory that name is a host path; the guest tool
    // would have named its own TMPDIR (clang uses /tmp when it is unset).
    let private_tmp = request
        .tmpdir
        .clone()
        .filter(|private| env.iter().any(|(key, value)| key == "TMPDIR" && value == private))
        .map(|private| {
            let guest = request
                .env
                .iter()
                .find(|(key, _)| key == "TMPDIR")
                .map(|(_, value)| value.trim_end_matches('/'))
                .filter(|value| value.starts_with('/'))
                .unwrap_or("/tmp");
            (private, guest.to_string())
        });
    let translation = Translation::new(
        map.roots()
            .iter()
            .map(|root| (root.host.clone(), root.guest.clone()))
            .chain(request.translations.iter().cloned())
            .chain(private_tmp),
    );
    let program = std::env::current_exe().map_err(|error| format!("cannot locate the SDK driver: {error}"))?;

    writeln!(report, "accept stdin={}", if plan.reads_stdin { "consume" } else { "none" })
        .map_err(|e| e.to_string())?;
    apply_limits(&request);

    let mut command = Command::new(&program);
    command
        .args(&plan.args)
        .current_dir(&plan.host_cwd)
        .env_clear()
        .envs(env)
        .process_group(0)
        .stdin(if plan.reads_stdin { Stdio::inherit() } else { Stdio::null() })
        .stdout(if plan.stdout == StdoutMode::Raw { Stdio::inherit() } else { Stdio::piped() })
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{}: cannot run the SDK driver: {error}", request.name);
            writeln!(report, "exit 127").map_err(|e| e.to_string())?;
            return Ok(());
        }
    };
    writeln!(report, "pid {}", child.id()).map_err(|e| e.to_string())?;

    let stderr = child.stderr.take().map(|pipe| {
        let t = translation.clone();
        std::thread::spawn(move || relay_lines(pipe, std::io::stderr(), |line| t.paths(line)))
    });
    let stdout = child.stdout.take().map(|mut pipe| {
        let t = translation.clone();
        let mode = plan.stdout;
        std::thread::spawn(move || match mode {
            // A rule's layout depends on every name in it, so the rules are
            // laid out once the tool has written them all.
            StdoutMode::DependencyRules => {
                let mut rules = Vec::new();
                let _ = pipe.read_to_end(&mut rules);
                let mut stdout = std::io::stdout();
                let _ = stdout.write_all(&t.dependency_rules(&rules));
                let _ = stdout.flush();
            }
            StdoutMode::LineMarkers => relay_lines(pipe, std::io::stdout(), |line| t.line_marker(line)),
            _ => relay_lines(pipe, std::io::stdout(), |line| t.paths(line)),
        })
    });
    let status = child.wait().map_err(|error| format!("waiting for the SDK driver: {error}"))?;
    for relay in [stderr, stdout].into_iter().flatten() {
        let _ = relay.join();
    }
    for path in &plan.rewrite_dependencies {
        rewrite_file(path, |rules| translation.dependency_rules(rules))?;
    }
    for path in &plan.rewrite_line_markers {
        rewrite_file(path, |text| {
            text.split_inclusive(|&b| b == b'\n').flat_map(|line| translation.line_marker(line)).collect()
        })?;
    }
    let line = match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(signal)) => match NATIVE_SIGNALS.iter().find(|(_, n)| *n == signal) {
            Some((name, _)) => format!("signal {name}"),
            None => "exit 1".into(),
        },
        _ => "exit 1".into(),
    };
    writeln!(report, "{line}").map_err(|e| e.to_string())
}

/// Entry point for `kandelo-cc delegate`.
pub fn supervisor_main() -> i32 {
    // SAFETY: the host service opens descriptors 3 (request) and 4 (report)
    // for this process; nothing else in it owns them. The tool must not
    // inherit the report: the service reads it to its end.
    let (mut input, mut report) = unsafe {
        fcntl(3, F_SETFD, FD_CLOEXEC);
        fcntl(4, F_SETFD, FD_CLOEXEC);
        (File::from_raw_fd(3), File::from_raw_fd(4))
    };
    let mut request = Vec::new();
    if let Err(error) = input.read_to_end(&mut request) {
        let _ = writeln!(report, "error cannot read the request: {error}");
        return 1;
    }
    drop(input);
    match run(&request, &mut report) {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(report, "error {}", message.replace('\n', " "));
            1
        }
    }
}
