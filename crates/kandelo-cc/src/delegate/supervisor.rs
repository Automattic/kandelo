//! `kandelo-cc delegate`: the build machine's half of SDK tool delegation.
//!
//! The computer's service (`service`) starts one supervisor per guest
//! connection: the guest's connection is this program's standard input and
//! output, the configuration (mounts, the native copy of the guest SDK, the
//! operator's program list) arrives on file descriptor 3, and this program
//! reports on file descriptor 4, one JSON object per line: `{"group":N}`
//! once the tool runs (the service kills that process group if the computer
//! goes away), and the decision for the request (`SdkToolDecision` in
//! host/src/owner/sdk-tool-delegation.ts).
//!
//! Everything the guest sees is decided here: whether the program is one
//! the operator listed, whether every path maps onto a host-backed mount,
//! the ACCEPT or REFUSE answer, the tool's output with host paths turned
//! back into guest paths, the signals forwarded to the tool, and how it
//! ended. The tool is this program again, running as the SDK tool the guest
//! asked for, with the translated arguments, the guest's umask and resource
//! limits, and an environment built from scratch, inside a sandbox that
//! lets it reach only the mounts, the SDK copy, the service's private
//! directories and the native toolchain (`sandbox`). A machine that cannot
//! confine the tool delegates nothing.
//!
//! Signals go to the tool's own process group, as a terminal would send
//! them; this process is outside it, so it always outlives the tool and
//! reports how the tool ended. When the guest's connection ends first, the
//! guest process is gone and the tool is killed.

use super::mapping::{self, Access, PathMap, Plan, Root, StdoutMode};
use super::{go, rustc};
use super::sandbox::{self, Policy};
use super::translate::{Translation, is_plain_path};
use super::{MAX_FRAME_PAYLOAD, Tool, decode_fields, encode_fields, encode_frame, frame};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Environment variable through which the supervisor hands the tool its
/// host-to-guest prefix maps (`host=guest` lines). Only the build machine's
/// driver reads it, and the supervisor builds the tool's environment itself,
/// so a guest cannot set it.
pub const PREFIX_MAPS_ENV: &str = "KANDELO_CC_DELEGATED_PREFIX_MAPS";

/// Environment variable that tells the tool it serves a delegated guest
/// call: it links for the guest (`crate::driver::LinkTarget::Guest`), so a
/// link prepares its program for fork as the guest's own driver would, and
/// builds for the guest (`toolchain::builds_for_guest`), so it searches the
/// guest's local directories. Only the build machine's driver reads it, and
/// the supervisor builds the tool's environment itself, so neither a guest
/// nor the operator can set it.
pub const DELEGATED_ENV: &str = "KANDELO_CC_DELEGATED";

/// Environment variable through which the supervisor hands the tool the
/// host paths of the guest's local directories it searches
/// (`toolchain::LocalDirs`), as `host=guest` lines (`mapping::local_dirs`).
/// Only the build machine's driver reads it, and only with
/// `DELEGATED_ENV`; the supervisor builds the tool's environment itself, so
/// a guest cannot set it.
pub const LOCAL_DIRS_ENV: &str = "KANDELO_CC_DELEGATED_LOCAL_DIRS";

/// Environment variable through which the supervisor hands the tool the
/// service's SDK glue cache (`crate::glue_cache`). Only the build machine's
/// driver reads it, and the supervisor builds the tool's environment itself,
/// so a guest cannot set it.
pub const GLUE_CACHE_ENV: &str = "KANDELO_CC_DELEGATED_GLUE_CACHE";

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
    fn kill(pid: i32, signal: i32) -> i32;
    fn posix_openpt(flags: i32) -> i32;
    fn grantpt(fd: i32) -> i32;
    fn unlockpt(fd: i32) -> i32;
    fn ptsname(fd: i32) -> *const std::ffi::c_char;
    fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    fn tcgetattr(fd: i32, termios: *mut u64) -> i32;
    fn tcsetattr(fd: i32, action: i32, termios: *const u64) -> i32;
    fn setsid() -> i32;
    fn poll(fds: *mut PollFd, count: NfdsT, timeout: i32) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[cfg(target_os = "macos")]
type NfdsT = std::ffi::c_uint;
#[cfg(not(target_os = "macos"))]
type NfdsT = std::ffi::c_ulong;
const POLLIN: i16 = 1;
const EIO: i32 = 5;

const O_RDWR: i32 = 2;
#[cfg(target_os = "macos")]
const O_NOCTTY: i32 = 0x20000;
#[cfg(not(target_os = "macos"))]
const O_NOCTTY: i32 = 0o400;
#[cfg(target_os = "macos")]
const TIOCSWINSZ: std::ffi::c_ulong = 0x80087467;
#[cfg(not(target_os = "macos"))]
const TIOCSWINSZ: std::ffi::c_ulong = 0x5414;
#[cfg(target_os = "macos")]
const TIOCSCTTY: std::ffi::c_ulong = 0x20007461;
#[cfg(not(target_os = "macos"))]
const TIOCSCTTY: std::ffi::c_ulong = 0x540E;
const OPOST: u64 = 1;

#[repr(C)]
struct WinSize {
    rows: u16,
    cols: u16,
    xpixel: u16,
    ypixel: u16,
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

/// What the service tells every supervisor it starts: the
/// mounts, the native copy of the guest SDK, the programs that may be
/// delegated, and the native tool's environment. Only the service writes it;
/// nothing in it comes from the guest.
#[derive(Default)]
struct Config {
    roots: Vec<Root>,
    /// Guest mount points: their host roots become prefix maps.
    mounts: Vec<String>,
    translations: Vec<(String, String)>,
    tool_env: Vec<(String, String)>,
    sysroot: Option<String>,
    glue: Option<String>,
    tmpdir: Option<String>,
    /// The service's SDK glue cache: links it runs reuse the glue objects
    /// an earlier one compiled. Like `tmpdir`, it is in the service's
    /// private directory, which no guest path maps to.
    glue_cache: Option<String>,
    /// Delegated programs: the driver name and the guest program it is.
    programs: Vec<(String, String)>,
    /// Why no run can be delegated, when the host could not prepare.
    unavailable: Option<String>,
    /// The build machine's rustc, or why it has none to offer.
    rustc: Option<Installed>,
    rustc_unavailable: Option<String>,
    /// The same for the directory of its Go tools.
    go_tools: Option<Installed>,
    go_tools_unavailable: Option<String>,
}

/// What the operator named for guests to use, and the release it says it is.
struct Installed {
    path: String,
    release: String,
}

/// A program that is not the SDK driver, and the directory it may read for
/// itself.
struct Compiler {
    program: String,
    installation: String,
}

/// How a run is delegated.
struct Decision {
    tool: Tool,
    map: PathMap,
    plan: Plan,
    /// What to run in place of the SDK driver.
    compiler: Option<Compiler>,
}

/// What the guest asked, from its OPEN frame.
#[derive(Default)]
struct Request {
    name: String,
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    cwd: String,
    umask: Option<u32>,
    rlimits: Vec<(i32, u64, u64)>,
    /// The guest's standard input is a terminal of this many rows and
    /// columns.
    stdin_terminal: Option<(u16, u16)>,
    /// The guest's standard output is a terminal of this many rows and
    /// columns.
    stdout_terminal: Option<(u16, u16)>,
    /// The guest's standard error is a terminal of this many rows and
    /// columns.
    stderr_terminal: Option<(u16, u16)>,
    /// The guest's local directories its driver searches that hold files
    /// (`toolchain::LocalDirs`).
    searched_dirs: Vec<String>,
    /// The guest's rustc that `kandelo-rustc-wrapper` was to run, by its
    /// resolved path.
    rustc: String,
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

fn installed(text: &str) -> Result<Installed, String> {
    let (path, release) = text.split_once('\n').ok_or("malformed compiler field")?;
    Ok(Installed { path: path.into(), release: release.into() })
}

fn parse_config(bytes: &[u8]) -> Result<Config, String> {
    let mut config = Config::default();
    for (key, value) in decode_fields(bytes)? {
        match key.as_str() {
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
                    config.mounts.push(guest.into());
                }
                config.roots.push(Root { guest: guest.into(), host: host.into(), writable: mode == "rw" });
            }
            "translate" => {
                let (host, guest) = value.split_once(' ').ok_or("malformed translate field")?;
                // A translation is rewritten into everything the tool prints
                // and into its prefix maps, which only plain paths survive
                // exactly (translate.rs), as for the mount roots.
                if !is_plain_path(host) || !is_plain_path(guest) {
                    config.unavailable = Some(format!(
                        "the translation {value:?} names a path with characters a rewrite would need to escape"
                    ));
                }
                config.translations.push((host.into(), guest.into()));
            }
            "program" => {
                let (name, program) = value.split_once(' ').ok_or("malformed program field")?;
                config.programs.push((name.into(), program.into()));
            }
            "tool-env" => config.tool_env.push(pair(&value)?),
            "sdk-sysroot" => config.sysroot = Some(value),
            "sdk-glue" => config.glue = Some(value),
            "tmpdir" => config.tmpdir = Some(value),
            "glue-cache" => config.glue_cache = Some(value),
            "unavailable" => config.unavailable = Some(value),
            "rustc" => config.rustc = Some(installed(&value)?),
            "rustc-unavailable" => config.rustc_unavailable = Some(value),
            "go-tools" => config.go_tools = Some(installed(&value)?),
            "go-tools-unavailable" => config.go_tools_unavailable = Some(value),
            other => return Err(format!("unknown configuration field {other:?}")),
        }
    }
    Ok(config)
}

/// Read the guest's request. The name and arguments are kept even when a
/// later field is refused, so the host can say which command it was.
fn parse_request(fields: &[(String, String)], request: &mut Request) -> Result<(), String> {
    for (key, value) in fields {
        match key.as_str() {
            "name" => request.name = value.clone(),
            "arg" => request.args.push(value.clone()),
            _ => {}
        }
    }
    let mut version = None;
    for (key, value) in fields {
        match key.as_str() {
            "name" | "arg" => {}
            "version" => version = Some(value.as_str()),
            "program" => request.program = value.clone(),
            "env" => request.env.push(pair(value)?),
            "cwd" => request.cwd = value.clone(),
            "umask" => request.umask = Some(value.parse().map_err(|_| "malformed umask")?),
            "rlimit-cpu" | "rlimit-fsize" => {
                let (cur, max) = value.split_once(' ').ok_or("malformed resource limit")?;
                let resource = if key == "rlimit-cpu" { RLIMIT_CPU } else { RLIMIT_FSIZE };
                request.rlimits.push((resource, limit_value(cur)?, limit_value(max)?));
            }
            "stdin-terminal" | "stdout-terminal" | "stderr-terminal" => {
                let size = value
                    .split_once(' ')
                    .and_then(|(rows, cols)| Some((rows.parse().ok()?, cols.parse().ok()?)))
                    .ok_or("malformed terminal size")?;
                *match key.as_str() {
                    "stdin-terminal" => &mut request.stdin_terminal,
                    "stdout-terminal" => &mut request.stdout_terminal,
                    _ => &mut request.stderr_terminal,
                } = Some(size);
            }
            "searched-dir" => {
                let local = [crate::toolchain::GUEST_LOCAL_INCLUDE_DIR, crate::toolchain::GUEST_LOCAL_LIB_DIR];
                if !local.contains(&value.as_str()) {
                    return Err(format!("{value} is not a directory the guest's driver searches by default"));
                }
                request.searched_dirs.push(value.clone());
            }
            "rustc" => request.rustc = value.clone(),
            // Everything else is the host's to say: a guest naming a mount
            // or an SDK root is refused, not merged.
            other => return Err(format!("unknown request field {other}")),
        }
    }
    if version != Some(super::PROTOCOL_VERSION) {
        return Err("the guest driver speaks another delegation protocol version".into());
    }
    Ok(())
}

/// Check the operator's program list: each must be an absolute guest path
/// whose name selects a delegable SDK tool.
pub fn check_programs(programs: &[String]) -> Result<(), String> {
    if programs.is_empty() {
        return Err("no programs to delegate".into());
    }
    for program in programs {
        if !program.starts_with('/') {
            return Err(format!("{program} is not an absolute guest path"));
        }
        let name = program.rsplit('/').next().unwrap_or(program);
        if Tool::from_driver_name(name).is_none() {
            return Err(format!("{program} does not name a delegable SDK tool"));
        }
    }
    Ok(())
}

/// Copy `input` to `output` a line at a time, rewriting each line. A
/// terminal's reading end fails (EIO) where a pipe's ends, once the tool's
/// processes have all closed it; what was read before is still relayed.
///
/// Lines already read are sent together, up to a frame, and whatever is
/// pending is sent before the relay waits for more: the guest writes each
/// frame it receives with one system call, so a frame per line made a
/// preprocessed C++ source (`c++ -E` of `<iostream>`) cost 25,000 guest
/// system calls, and a tool that pauses still has its output relayed.
fn relay_lines(input: impl Read, mut output: impl Write, rewrite: impl Fn(&[u8]) -> Vec<u8>) {
    let mut reader = BufReader::with_capacity(OUTPUT_FRAME_BYTES, input);
    let mut line = Vec::new();
    let mut pending = Vec::new();
    loop {
        line.clear();
        let more = matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0);
        if !line.is_empty() {
            pending.extend_from_slice(&rewrite(&line));
        }
        // An empty buffer means the next read may wait for the tool.
        let waiting = !more || line.is_empty() || reader.buffer().is_empty();
        if !pending.is_empty() && (waiting || pending.len() >= OUTPUT_FRAME_BYTES) {
            if output.write_all(&pending).is_err() {
                // The guest's stream is closed: stop reading, so the tool's next
                // write finds its pipe closed, as the guest tool's would.
                break;
            }
            let _ = output.flush();
            pending.clear();
        }
        if !more || line.is_empty() {
            break;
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

/// Give the tool the guest's umask and resource limits. They are set in
/// the tool's process between fork and exec, so this process, which writes
/// the guest's output and rewrites the tool's files afterwards, keeps its
/// own: a guest `ulimit -f` must stop the tool, not the report of how it
/// ended.
fn apply_limits(command: &mut Command, request: &Request) {
    let mask = request.umask;
    let limits = request.rlimits.clone();
    // SAFETY: umask, getrlimit and setrlimit are async-signal-safe, and the
    // closure only reads values moved into it.
    unsafe {
        command.pre_exec(move || {
            if let Some(mask) = mask {
                umask((mask & 0o777) as ModeT);
            }
            for &(resource, cur, max) in &limits {
                let mut current = RLimit { cur: RLIM_INFINITY, max: RLIM_INFINITY };
                if getrlimit(resource, &mut current) != 0 {
                    continue;
                }
                // Only ever lower a limit: a guest limit above the build
                // machine's own cannot be granted, and the native tool
                // keeps the host's.
                let wanted = RLimit { cur: cur.min(current.cur), max: max.min(current.max) };
                let wanted = RLimit { cur: wanted.cur.min(wanted.max), max: wanted.max };
                setrlimit(resource, &wanted);
            }
            Ok(())
        });
    }
}

/// What the native tool may read and write of what the service gives it:
/// the mounts as the guest has them, the native copy of its SDK, clang's own
/// headers, the driver, and the service's private temporary directory and
/// glue cache.
fn service_policy(config: &Config, map: &PathMap, program: &Path) -> Policy {
    let mut policy = Policy::default();
    policy.allow_system();
    for root in map.roots() {
        if root.writable {
            policy.allow_write(&root.host);
        } else {
            policy.allow_read(&root.host);
        }
    }
    for (host, _) in &config.translations {
        policy.allow_read(host);
    }
    for private in [&config.tmpdir, &config.glue_cache].into_iter().flatten() {
        policy.allow_write(private);
    }
    policy.allow_read(&program.to_string_lossy());
    policy
}

/// What the native tool may read and write: what the service gives it
/// (`service_policy`) and this machine's toolchain (sandbox.rs). The
/// compiler plugin is built here, outside the sandbox, which does not let
/// the tool write the plugin cache; the tool is told where it is.
fn sandbox_policy(config: &Config, map: &PathMap, program: &Path) -> Result<(Policy, Option<String>), String> {
    let mut policy = service_policy(config, map, program);
    // The same discovery the tool makes: this process has the operator's
    // environment, as the tool does.
    let llvm_dir = crate::toolchain::find_llvm_dir()?;
    policy.allow_read(&format!("{llvm_dir}/.."));
    for tool in ["clang", "clang++", "wasm-ld", "llvm-ar", "llvm-ranlib", "llvm-nm"] {
        // A tool directory of links (a Nix environment) names binaries in
        // their own installations.
        if let Ok(real) = std::fs::canonicalize(format!("{llvm_dir}/{tool}")) {
            if let Some(prefix) = real.parent().and_then(Path::parent) {
                policy.allow_read(&prefix.to_string_lossy());
            }
        }
    }
    let plugin = match crate::plugin::ensure_calltypes_plugin(&format!("{llvm_dir}/clang"))? {
        crate::flags::CallTypesPlugin::Library(path) => {
            policy.allow_read(&path);
            Some(path)
        }
        crate::flags::CallTypesPlugin::BuiltIn => None,
    };
    Ok((policy, plugin))
}

/// What a compiler that is not the SDK driver may read and write: the guest's
/// shared directories, and its own installation.
fn compiler_policy(map: &PathMap, compiler: &Compiler) -> Policy {
    let mut policy = Policy::default();
    policy.allow_system();
    for root in map.roots() {
        if root.writable {
            policy.allow_write(&root.host);
        } else {
            policy.allow_read(&root.host);
        }
    }
    policy.allow_read(&compiler.installation);
    policy
}

/// The tool's environment: the operator's, without anything a guest tool
/// would not have seen, plus what the guest gave its tool.
fn tool_environment(config: &Config, request: &Request, plan: &Plan, map: &PathMap) -> Vec<(String, String)> {
    let passthrough = mapping::passthrough_environment(&request.env);
    let guest_keys: Vec<&str> = passthrough.iter().map(|(k, _)| k.as_str()).collect();
    let mut env: Vec<(String, String)> = config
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
                && key != crate::driver::DEFER_FORK_INSTRUMENTATION_ENV
                && key != PREFIX_MAPS_ENV
                && key != GLUE_CACHE_ENV
                && key != DELEGATED_ENV
                && key != LOCAL_DIRS_ENV
                && key != crate::toolchain::LIBRARY_PATH_ENV
        })
        .cloned()
        .collect();
    env.extend(passthrough);
    if let Some(sysroot) = &config.sysroot {
        env.push(("WASM_POSIX_SYSROOT".into(), sysroot.clone()));
    }
    if let Some(glue) = &config.glue {
        env.push(("WASM_POSIX_GLUE_DIR".into(), glue.clone()));
    }
    // Links reuse the glue objects an earlier link of this service compiled
    // (glue_cache.rs), in place of the operator's own cache, which the
    // sandbox does not let the tool reach.
    if let Some(cache) = &config.glue_cache {
        env.push((GLUE_CACHE_ENV.into(), cache.clone()));
    }
    // Temporary files: the guest's TMPDIR when the host can reach and write
    // it, otherwise the service's private directory, which `run` maps back
    // to the guest's TMPDIR in what the tool prints.
    let guest_tmp = request.env.iter().find(|(k, _)| k == "TMPDIR").map(|(_, v)| v.as_str());
    let tmp = guest_tmp
        .filter(|t| t.starts_with('/'))
        .and_then(|t| mapping::Mapper::new(map, &request.cwd).ok()?.path(t, Access::Write).ok())
        .filter(|t| std::path::Path::new(t).is_dir())
        .or_else(|| config.tmpdir.clone());
    if let Some(tmp) = tmp {
        env.push(("TMPDIR".into(), tmp));
    }
    env.push(("WASM_POSIX_INVOKED_AS".into(), request.name.clone()));
    env.push(("PWD".into(), plan.host_cwd.clone()));
    env.push((DELEGATED_ENV.into(), "1".into()));
    let local: Vec<String> = plan.local_dirs.iter().map(|(host, guest)| format!("{host}={guest}")).collect();
    env.push((LOCAL_DIRS_ENV.into(), local.join("\n")));
    if let Some(dirs) = &plan.library_path {
        env.push((crate::toolchain::LIBRARY_PATH_ENV.into(), dirs.clone()));
    }
    // Debug info and `__FILE__` for files on the mounts, and clang's own
    // headers. Not the SDK sysroot and glue: the driver already maps those
    // to the same stable paths on both systems.
    let maps: Vec<String> = map
        .roots()
        .iter()
        .filter(|root| config.mounts.contains(&root.guest))
        .map(|root| (root.host.clone(), root.guest.clone()))
        .chain(config.translations.iter().cloned())
        .map(|(host, guest)| format!("{host}={guest}"))
        .collect();
    env.push((PREFIX_MAPS_ENV.into(), maps.join("\n")));
    env
}

/// Whether this run may be delegated, and how: the operator's program list,
/// the guest's environment, and a translation of every path it names.
/// Whether the tool can be confined is decided after this (`confine`).
fn decide(config: &Config, request: &Request) -> Result<Decision, String> {
    if let Some(reason) = &config.unavailable {
        return Err(format!("delegation is unavailable: {reason}"));
    }
    let listed: Vec<&str> = config
        .programs
        .iter()
        .filter(|(name, _)| *name == request.name)
        .map(|(_, program)| program.as_str())
        .collect();
    if listed.is_empty() {
        return Err(format!("{} is not a delegated program", request.name));
    }
    if !listed.contains(&request.program.as_str()) {
        return Err(format!("{} is not the delegated {}", request.program, request.name));
    }
    let tool = Tool::from_driver_name(&request.name)
        .ok_or_else(|| format!("{} is not a delegated SDK tool", request.name))?;
    match tool {
        Tool::Rustc => return decide_rustc(config, request),
        Tool::Go => return decide_go(config, request),
        _ => {}
    }
    if let Some(reason) = mapping::environment_refusal(&request.env) {
        return Err(reason);
    }
    let mut map = PathMap::new(config.roots.clone())?;
    if let Some(sysroot) = &config.sysroot {
        map = map.with_system_libraries(&format!("{}/lib", super::service::GUEST_SYSROOT), &format!("{sysroot}/lib"));
    }
    let mut plan = mapping::plan(tool, &request.args, &request.cwd, &map)?;
    // The guest's driver searches its local directories unasked; the tool
    // must search the same ones.
    if matches!(tool, Tool::Cc | Tool::Cxx) {
        plan.local_dirs = mapping::local_dirs(&map, &request.cwd, &request.searched_dirs)?;
        plan.library_path = mapping::library_path(&map, &request.cwd, &request.env)?;
    }
    Ok(Decision { tool, map, plan, compiler: None })
}

/// The same for the Rust compiler (`delegate::rustc`).
fn decide_rustc(config: &Config, request: &Request) -> Result<Decision, String> {
    let Some(native) = &config.rustc else {
        return Err(config.rustc_unavailable.clone().unwrap_or_else(|| "this build machine has no rustc for guests".into()));
    };
    let map = PathMap::new(config.roots.clone())?;
    let tmpdir = request.env.iter().find(|(key, _)| key == "TMPDIR").map_or("/tmp", |(_, value)| value);
    let mapper = mapping::Mapper::new(&map, &request.cwd)?;
    let plan = rustc::plan(&mapper, &request.rustc, &request.args, &request.cwd, tmpdir)?;
    rustc::check_release(rustc::sysroot(&request.rustc)?, &native.release)?;
    let program = native_path(&native.path)?;
    let installation = program.parent().and_then(Path::parent).unwrap_or(&program).to_string_lossy().into_owned();
    let compiler = Some(Compiler { program: program.to_string_lossy().into_owned(), installation });
    Ok(Decision { tool: Tool::Rustc, map, plan, compiler })
}

/// The same for Go's tools (`delegate::go`), whose path is the first argument.
fn decide_go(config: &Config, request: &Request) -> Result<Decision, String> {
    let Some(native) = &config.go_tools else {
        return Err(config.go_tools_unavailable.clone().unwrap_or_else(|| "this build machine has no Go tools for guests".into()));
    };
    let (path, args) = request.args.split_first().ok_or("no Go tool is named")?;
    let map = PathMap::new(config.roots.clone())?;
    let plan = go::plan(&mapping::Mapper::new(&map, &request.cwd)?, path, args, &request.env, &request.cwd)?;
    let (root, tool) = go::tool(path)?;
    go::check_release(root, &native.release)?;
    let installation = native_path(&native.path)?.to_string_lossy().into_owned();
    let compiler = Some(Compiler { program: format!("{installation}/{tool}"), installation });
    Ok(Decision { tool: Tool::Go, map, plan, compiler })
}

/// Where an installation is, without links, which the sandbox would refuse.
fn native_path(path: &str) -> Result<std::path::PathBuf, String> {
    std::fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))
}

/// One frame from the guest; `None` at the end of its connection.
pub(super) fn read_frame(input: &mut impl Read) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    let mut filled = 0;
    while filled < header.len() {
        match input.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_le_bytes(header[1..5].try_into().unwrap()) as usize;
    if length > MAX_FRAME_PAYLOAD {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut payload = vec![0u8; length];
    input.read_exact(&mut payload)?;
    Ok(Some((header[0], payload)))
}

/// The guest's half of the connection, shared by everything that answers it.
type GuestOut = Arc<Mutex<File>>;

fn send(out: &GuestOut, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    out.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).write_all(&encode_frame(kind, payload))
}

/// Output is sent in frames no larger than this.
const OUTPUT_FRAME_BYTES: usize = 64 * 1024;

/// A standard stream of the guest process: what is written to it reaches
/// the guest's descriptor as STDOUT or STDERR frames, until the guest says
/// the descriptor is closed (a CLOSED frame).
struct GuestStream {
    out: GuestOut,
    kind: u8,
    closed: Arc<AtomicBool>,
}

impl Write for GuestStream {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let n = bytes.len().min(OUTPUT_FRAME_BYTES);
        send(&self.out, self.kind, &bytes[..n])?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Start the tool in a session of its own, so its process group is its
/// own (signals go to it, as a terminal would send them) and it has no
/// controlling terminal but the one it is given: `/dev/tty` cannot reach
/// the operator's terminal. A terminal the tool is given on descriptor
/// `controlling_terminal` becomes its controlling terminal, as the guest
/// terminal is the guest tool's.
fn start_session(command: &mut Command, controlling_terminal: Option<i32>) {
    // SAFETY: setsid and ioctl are async-signal-safe and touch no memory
    // of the parent.
    unsafe {
        command.pre_exec(move || {
            let attach = |fd| ioctl(fd, TIOCSCTTY, 0) != 0;
            if setsid() < 0 || controlling_terminal.is_some_and(attach) {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A terminal for the tool, `rows` by `cols`, that passes
/// output through unchanged (no newline translation): the supervisor's end,
/// to read, and the tool's end.
fn open_terminal(rows: u16, cols: u16) -> std::io::Result<(File, File)> {
    let error = std::io::Error::last_os_error;
    // SAFETY: each call is checked before its result is used; the
    // descriptors are owned by the returned files. `ptsname` is called
    // before any other thread of this process uses it.
    unsafe {
        let controller = posix_openpt(O_RDWR | O_NOCTTY);
        if controller < 0 {
            return Err(error());
        }
        let controller = File::from_raw_fd(controller);
        let fd = std::os::fd::AsRawFd::as_raw_fd(&controller);
        fcntl(fd, F_SETFD, FD_CLOEXEC);
        if grantpt(fd) != 0 || unlockpt(fd) != 0 {
            return Err(error());
        }
        let name = ptsname(fd);
        if name.is_null() {
            return Err(error());
        }
        let name = std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned();
        let tool_end = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open(&name)?;
        let tool_fd = std::os::fd::AsRawFd::as_raw_fd(&tool_end);
        // termios is opaque here: its output flags are the second field,
        // `unsigned long` on macOS and `unsigned int` on Linux.
        let mut termios = [0u64; 32];
        if tcgetattr(tool_fd, termios.as_mut_ptr()) != 0 {
            return Err(error());
        }
        if cfg!(target_os = "macos") {
            termios[1] &= !OPOST;
        } else {
            let words = termios.as_mut_ptr() as *mut u32;
            *words.add(1) &= !(OPOST as u32);
        }
        if tcsetattr(tool_fd, 0, termios.as_ptr()) != 0 {
            return Err(error());
        }
        let size = WinSize { rows, cols, xpixel: 0, ypixel: 0 };
        if (rows, cols) != (0, 0) && ioctl(fd, TIOCSWINSZ, &size as *const WinSize) != 0 {
            return Err(error());
        }
        Ok((controller, tool_end))
    }
}

/// The supervisor's end of a terminal the tool writes to. It holds the
/// tool's end open too: macOS discards what is still queued in a terminal
/// once the last descriptor of the tool's end closes, so the tool's final
/// output could be lost if the tool exited before it was read. Reading
/// ends once `finished` is readable (its writer is dropped when the tool
/// has exited) and nothing more is queued. Dropping this hangs the
/// terminal up, as when a guest terminal goes away.
struct TerminalOutput {
    controller: File,
    _tool_end: File,
    finished: std::io::PipeReader,
}

impl Read for TerminalOutput {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::os::fd::AsRawFd;
        loop {
            let mut fds = [
                PollFd { fd: self.controller.as_raw_fd(), events: POLLIN, revents: 0 },
                PollFd { fd: self.finished.as_raw_fd(), events: POLLIN, revents: 0 },
            ];
            // SAFETY: `fds` is a valid array of two pollfd structures.
            if unsafe { poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            // Queued output is read before the end is noticed.
            if fds[0].revents != 0 {
                return match self.controller.read(buf) {
                    Err(error) if error.raw_os_error() == Some(EIO) => Ok(0),
                    result => result,
                };
            }
            if fds[1].revents != 0 {
                return Ok(0);
            }
        }
    }
}

/// How the native tool ended, for the guest and the host's report.
enum Outcome {
    Status(i32),
    Signal(&'static str),
}

/// JSON text for `value`, for the host's report.
pub(super) fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Report what was decided for this request, once, as one JSON line the
/// host hands to its operator (`SdkToolDecision` in the host service).
fn report_decision(report: &mut File, request: &Request, outcome: Result<&Outcome, &str>) {
    let args: Vec<String> = request.args.iter().map(|arg| json_string(arg)).collect();
    let tail = match outcome {
        Ok(Outcome::Status(status)) => format!("\"delegated\":true,\"exit\":{{\"status\":{status}}}"),
        Ok(Outcome::Signal(name)) => format!("\"delegated\":true,\"exit\":{{\"signal\":{}}}", json_string(name)),
        Err(reason) => format!("\"delegated\":false,\"reason\":{}", json_string(reason)),
    };
    let _ = writeln!(report, "{{\"name\":{},\"args\":[{}],{tail}}}", json_string(&request.name), args.join(","));
}

/// The guest signals a guest process forwards to its tool (client.rs).
const FORWARDED: &[u32] = &[1, 2, 3, 10, 12, 15];

fn native_signal(guest: u32) -> Option<i32> {
    if !FORWARDED.contains(&guest) {
        return None;
    }
    let name = super::guest_signal_name(guest)?;
    NATIVE_SIGNALS.iter().find(|(n, _)| *n == name).map(|(_, number)| *number)
}

const SIGKILL: i32 = 9;

/// Whether the tool has been waited for, and whether the guest left first.
#[derive(Default)]
struct RunState {
    finished: bool,
    guest_gone: bool,
}

/// Read the guest's frames while the tool runs: its standard input, the
/// signals it receives, and the end of its connection, which means the
/// guest process is gone and nothing waits for the tool any more.
fn serve_guest(
    mut input: File,
    mut stdin: Option<ChildStdin>,
    group: i32,
    state: Arc<Mutex<RunState>>,
    closed: [Arc<AtomicBool>; 2],
    mut answers: Option<UnixStream>,
) {
    loop {
        let frame = read_frame(&mut input).ok().flatten();
        let Some((kind, payload)) = frame else {
            let mut state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !state.finished {
                state.guest_gone = true;
                // SAFETY: signals the tool's own process group.
                unsafe { kill(-group, SIGKILL) };
            }
            return;
        };
        match kind {
            frame::STDIN => {
                if let Some(pipe) = stdin.as_mut() {
                    if pipe.write_all(&payload).is_err() {
                        stdin = None;
                    }
                }
            }
            frame::STDIN_EOF => stdin = None,
            frame::ANSWER => {
                // A compiler that has ended needs no answer.
                if let Some(answers) = answers.as_mut() {
                    let _ = answers.write_all(&payload);
                }
            }
            frame::CLOSED if matches!(payload.as_slice(), [1] | [2]) => {
                closed[payload[0] as usize - 1].store(true, Ordering::SeqCst);
            }
            frame::SIGNAL if payload.len() == 4 => {
                let guest = u32::from_le_bytes(payload[..4].try_into().unwrap());
                if let Some(signal) = native_signal(guest) {
                    let state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !state.finished {
                        // SAFETY: signals the tool's own process group, as
                        // a terminal would.
                        unsafe { kill(-group, signal) };
                    }
                }
            }
            _ => {}
        }
    }
}

/// The native tool's arguments, and the response file that holds them when
/// there are many; it is removed when dropped.
///
/// WHY: the plan's arguments no longer have the guest's response files, whose
/// paths were translated. A large link can have more arguments than the build
/// machine accepts for one program: rustc's compiler library has 44,000, in
/// 3 MB, and Linux accepts 2 MB by default. Only the service's private
/// directory is sure to be readable in the tool's sandbox.
fn native_args(config: &Config, args: &[String]) -> Result<(Vec<String>, Option<crate::driver::TempDir>), String> {
    match &config.tmpdir {
        Some(tmpdir) => crate::driver::compiler_command_args_in(Path::new(tmpdir), args),
        None => Ok((args.to_vec(), None)),
    }
}

fn run(config: &Config, mut input: File, out: GuestOut, report: &mut File) -> Result<(), String> {
    let mut request = Request::default();
    let open = match read_frame(&mut input) {
        Ok(Some((frame::OPEN, payload))) => payload,
        // No request (a connection that ended, or not this protocol): no
        // command to decide about.
        _ => return Ok(()),
    };
    let program = std::env::current_exe().map_err(|error| format!("cannot locate the SDK driver: {error}"))?;
    let decided = decode_fields(&open)
        .map_err(|_| "malformed request".to_string())
        .and_then(|fields| parse_request(&fields, &mut request))
        .and_then(|()| decide(config, &request))
        .and_then(|decision| {
            let (policy, plugin) = match &decision.compiler {
                Some(compiler) => (compiler_policy(&decision.map, compiler), None),
                None => sandbox_policy(config, &decision.map, &program)?,
            };
            let confinement = sandbox::prepare(&policy)?;
            Ok((decision, confinement, plugin))
        });
    let (Decision { tool, map, plan, compiler }, confinement, plugin) = match decided {
        Ok(decided) => decided,
        Err(reason) => {
            let reason = reason.replace('\n', " ");
            report_decision(report, &request, Err(&reason));
            let _ = send(&out, frame::REFUSE, reason.as_bytes());
            return Ok(());
        }
    };
    let mut env = match compiler {
        Some(_) => rustc::environment(&request.env),
        None => tool_environment(config, &request, &plan, &map),
    };
    if let Some(plugin) = plugin {
        env.retain(|(key, _)| key != crate::plugin::CALLTYPES_PLUGIN_ENV);
        env.push((crate::plugin::CALLTYPES_PLUGIN_ENV.into(), plugin));
    }
    // A tool can name one of its temporary files, as wasm-ld does in a
    // warning about clang's temporary object for a compile-and-link. In the
    // service's private directory that name is a host path; the guest tool
    // would have named its own TMPDIR (clang uses /tmp when it is unset).
    let private_tmp = config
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
    let translation = if compiler.is_some() {
        // Its paths are the guest's own.
        Translation::new([])
    } else {
        Translation::new(
            map.roots()
                .iter()
                .map(|root| (root.host.clone(), root.guest.clone()))
                .chain(config.translations.iter().cloned())
                .chain(private_tmp),
        )
    };
    // The native rustc's stream to the guest: this process's end and its.
    let channel = match (tool == Tool::Rustc).then(UnixStream::pair).transpose() {
        Ok(channel) => channel,
        Err(error) => return Err(format!("cannot open a stream for rustc: {error}")),
    };
    let (requests, compiler_end) = channel.unzip();
    if let Some(end) = &compiler_end {
        env.push((rustc::GUEST_FD_ENV.into(), std::os::fd::AsRawFd::as_raw_fd(end).to_string()));
    }
    let consume = if plan.reads_stdin { "consume" } else { "none" };
    send(&out, frame::ACCEPT, &encode_fields([("stdin", consume)])).map_err(|e| e.to_string())?;
    let closed = [Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))];
    let mut stderr = GuestStream { out: out.clone(), kind: frame::STDERR, closed: closed[1].clone() };

    // Each of the guest's standard streams that is a terminal is a terminal
    // for the native tool too, of the same size: a compiler colours its
    // diagnostics when standard error is a terminal and wraps them to the
    // width of the one on standard output. The supervisor reads the tool's
    // output from its end of each, unchanged. A tool that reads its standard
    // input reads the guest's input, relayed through a pipe; otherwise its
    // standard input shares standard error's terminal when the two are the
    // same size, as they are when both are the guest's terminal.
    let open = |size: Option<(u16, u16)>| size.map(|(rows, cols)| open_terminal(rows, cols)).transpose();
    let stdin_terminal = request.stdin_terminal.filter(|_| !plan.reads_stdin);
    let terminals = (|| {
        let (finished_reader, finished) = std::io::pipe()?;
        let output = |size| -> std::io::Result<Option<(TerminalOutput, File)>> {
            let Some((controller, tool_end)) = open(size)? else { return Ok(None) };
            let _tool_end = tool_end.try_clone()?;
            Ok(Some((TerminalOutput { controller, _tool_end, finished: finished_reader.try_clone()? }, tool_end)))
        };
        let stderr_pair = output(request.stderr_terminal)?;
        let stdout_pair = output(request.stdout_terminal)?;
        let stdin_pair = match (&stderr_pair, stdin_terminal) {
            (Some((_, tool_end)), Some(size)) if Some(size) == request.stderr_terminal => {
                Some((None, tool_end.try_clone()?))
            }
            (_, size) => open(size)?.map(|(controller, tool_end)| (Some(controller), tool_end)),
        };
        std::io::Result::Ok((stdin_pair, stdout_pair, stderr_pair, finished))
    })();
    let (stdin_pair, stdout_pair, stderr_pair, finished) = match terminals {
        Ok(pairs) => pairs,
        Err(error) => {
            let _ = writeln!(stderr, "{}: cannot open a terminal for the SDK driver: {error}", request.name);
            return finish(report, &out, &request, Outcome::Status(127));
        }
    };
    let controlling_terminal = [(2, stderr_pair.is_some()), (1, stdout_pair.is_some()), (0, stdin_pair.is_some())]
        .into_iter()
        .find_map(|(fd, terminal)| terminal.then_some(fd));
    let split = |pair: Option<(TerminalOutput, File)>| match pair {
        Some((reader, tool_end)) => (Some(reader), Stdio::from(tool_end)),
        None => (None, Stdio::piped()),
    };
    let (stderr_reader, tool_stderr) = split(stderr_pair);
    let (stdout_reader, tool_stdout) = split(stdout_pair);
    // Nothing is written to a terminal of the tool's own standard input;
    // its supervisor end stays open while the tool runs.
    let (_stdin_controller, tool_stdin) = match stdin_pair {
        Some((controller, tool_end)) => (controller, Stdio::from(tool_end)),
        None if plan.reads_stdin => (None, Stdio::piped()),
        None => (None, Stdio::null()),
    };
    let arguments = match compiler {
        // Argument files have another form for these.
        Some(_) => Ok((plan.args.clone(), None)),
        None => native_args(config, &plan.args),
    };
    let (args, _response_file) = match arguments {
        Ok(args) => args,
        Err(error) => {
            let _ = writeln!(stderr, "{}: cannot run the SDK driver: {error}", request.name);
            return finish(report, &out, &request, Outcome::Status(127));
        }
    };
    let program = compiler.map_or(program, |compiler| compiler.program.into());
    let mut command = sandbox::command(&confinement, &program);
    apply_limits(&mut command, &request);
    if let Some(end) = &compiler_end {
        let fd = std::os::fd::AsRawFd::as_raw_fd(end);
        // SAFETY: fcntl is async-signal-safe; `end` is open until the
        // command has started.
        unsafe {
            command.pre_exec(move || match fcntl(fd, F_SETFD, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            });
        }
    }
    start_session(&mut command, controlling_terminal);
    command
        .args(&args)
        .current_dir(&plan.host_cwd)
        .env_clear()
        .envs(env)
        .stdin(tool_stdin)
        .stdout(tool_stdout)
        .stderr(tool_stderr);
    let spawned = command.spawn();
    // The command holds the terminal's tool end; closing it here leaves the
    // tool's processes as its only writers, so reading it ends with them.
    drop(command);
    drop(compiler_end);
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            let _ = writeln!(stderr, "{}: cannot run the SDK driver: {error}", request.name);
            return finish(report, &out, &request, Outcome::Status(127));
        }
    };
    let group = child.id() as i32;
    // The host kills this group if the computer goes away while it runs.
    writeln!(report, "{{\"group\":{group}}}").map_err(|e| e.to_string())?;

    let state = Arc::new(Mutex::new(RunState::default()));
    if let Some(mut requests) = requests.as_ref().and_then(|stream| stream.try_clone().ok()) {
        let out = out.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![0; OUTPUT_FRAME_BYTES];
            while let Ok(n @ 1..) = requests.read(&mut bytes) {
                if send(&out, frame::REQUEST, &bytes[..n]).is_err() {
                    break;
                }
            }
        });
    }
    {
        let stdin = child.stdin.take();
        let state = state.clone();
        let closed = closed.clone();
        std::thread::spawn(move || serve_guest(input, stdin, group, state, closed, requests));
    }
    let stderr_source: Option<Box<dyn Read + Send>> = match stderr_reader {
        Some(reader) => Some(Box::new(reader)),
        None => child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    };
    let stdout_source: Option<Box<dyn Read + Send>> = match stdout_reader {
        Some(reader) => Some(Box::new(reader)),
        None => child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    };
    let stderr_relay = stderr_source.map(|source| {
        let t = translation.clone();
        let stream = GuestStream { out: out.clone(), kind: frame::STDERR, closed: closed[1].clone() };
        std::thread::spawn(move || relay_lines(source, stream, |line| t.paths(line)))
    });
    let stdout_relay = stdout_source.map(|mut pipe| {
        let t = translation.clone();
        let mode = plan.stdout;
        let mut stream = GuestStream { out: out.clone(), kind: frame::STDOUT, closed: closed[0].clone() };
        std::thread::spawn(move || match mode {
            // A rule's layout depends on every name in it, so the rules are
            // laid out once the tool has written them all.
            StdoutMode::DependencyRules => {
                let mut rules = Vec::new();
                let _ = pipe.read_to_end(&mut rules);
                let _ = stream.write_all(&t.dependency_rules(&rules));
            }
            StdoutMode::LineMarkers => relay_lines(pipe, stream, |line| t.line_marker(line)),
            StdoutMode::Paths => relay_lines(pipe, stream, |line| t.paths(line)),
            // Stops at a closed guest stream, as `relay_lines` does.
            StdoutMode::Raw => {
                let _ = std::io::copy(&mut pipe, &mut stream);
            }
        })
    });
    let status = child.wait().map_err(|error| format!("waiting for the SDK driver: {error}"));
    // The tool has exited: its terminals' readers stop once they are empty.
    drop(finished);
    let guest_gone = {
        let mut state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.finished = true;
        state.guest_gone
    };
    for relay in [stderr_relay, stdout_relay].into_iter().flatten() {
        let _ = relay.join();
    }
    if guest_gone {
        report_decision(report, &request, Ok(&Outcome::Signal("KILL")));
        return Ok(());
    }
    let mut outcome = match status {
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => Outcome::Status(code),
            (None, Some(signal)) => match NATIVE_SIGNALS.iter().find(|(_, n)| *n == signal) {
                Some((name, _)) => Outcome::Signal(name),
                None => Outcome::Status(1),
            },
            _ => Outcome::Status(1),
        },
        Err(message) => {
            let _ = writeln!(stderr, "{}: the native SDK tool failed: {message}", request.name);
            Outcome::Status(1)
        }
    };
    let rewritten = plan
        .rewrite_dependencies
        .iter()
        .try_for_each(|path| rewrite_file(path, |rules| translation.dependency_rules(rules)))
        .and_then(|()| {
            plan.rewrite_line_markers.iter().try_for_each(|path| {
                rewrite_file(path, |text| {
                    text.split_inclusive(|&b| b == b'\n').flat_map(|line| translation.line_marker(line)).collect()
                })
            })
        });
    if let Err(message) = rewritten {
        let _ = writeln!(stderr, "{}: the native SDK tool failed: {message}", request.name);
        if matches!(outcome, Outcome::Status(0)) {
            outcome = Outcome::Status(1);
        }
    }
    finish(report, &out, &request, outcome)
}

/// Tell the host and the guest how the tool ended. The guest process exits
/// with the same status or dies of the same signal.
fn finish(report: &mut File, out: &GuestOut, request: &Request, outcome: Outcome) -> Result<(), String> {
    report_decision(report, request, Ok(&outcome));
    let mut exit = [0u8; 5];
    match outcome {
        Outcome::Status(status) => exit[1..].copy_from_slice(&((status & 0xff) as u32).to_le_bytes()),
        Outcome::Signal(name) => {
            exit[0] = 1;
            exit[1..].copy_from_slice(&super::guest_signal_number(name).unwrap_or(9).to_le_bytes());
        }
    }
    send(out, frame::EXIT, &exit).map_err(|e| e.to_string())
}

/// Entry point for `kandelo-cc delegate`.
pub fn supervisor_main() -> i32 {
    // SAFETY: the service opens these descriptors for this process and
    // nothing else in it owns them: 0 and 1 are the guest's connection, 3
    // the host's configuration and 4 the host's report. The tool must
    // inherit none of them; `Command` gives it its own 0 and 1.
    let (input, out, mut config_input, mut report) = unsafe {
        fcntl(3, F_SETFD, FD_CLOEXEC);
        fcntl(4, F_SETFD, FD_CLOEXEC);
        (File::from_raw_fd(0), File::from_raw_fd(1), File::from_raw_fd(3), File::from_raw_fd(4))
    };
    let mut bytes = Vec::new();
    let config = config_input
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read the configuration: {error}"))
        .and_then(|_| parse_config(&bytes));
    drop(config_input);
    let config = match config {
        Ok(config) => config,
        Err(message) => {
            let _ = writeln!(report, "{{\"error\":{}}}", json_string(&message));
            return 1;
        }
    };
    match run(&config, input, Arc::new(Mutex::new(out)), &mut report) {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(report, "{{\"error\":{}}}", json_string(&message));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delegate::mapping::Root;

    fn fields(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_guest_cannot_name_host_fields() {
        let mut request = Request::default();
        let result = parse_request(
            &fields(&[("version", super::super::PROTOCOL_VERSION), ("name", "cc"), ("arg", "-c"), ("mount", "rw / /")]),
            &mut request,
        );
        assert_eq!(result.unwrap_err(), "unknown request field mount");
        assert_eq!((request.name.as_str(), request.args.as_slice()), ("cc", ["-c".to_string()].as_slice()));
        let mut request = Request::default();
        assert!(parse_request(&fields(&[("version", "0"), ("name", "cc")]), &mut request)
            .unwrap_err()
            .contains("protocol version"));
    }

    #[test]
    fn only_listed_programs_are_delegated() {
        let config = Config {
            programs: vec![("cc".into(), "/usr/bin/kandelo-cc".into())],
            ..Config::default()
        };
        let request = |name: &str, program: &str| Request {
            name: name.into(),
            program: program.into(),
            cwd: "/".into(),
            ..Request::default()
        };
        let refusal = |r: Request| decide(&config, &r).err().unwrap();
        assert_eq!(refusal(request("c++", "/usr/bin/kandelo-cc")), "c++ is not a delegated program");
        assert_eq!(refusal(request("cc", "/tmp/cc")), "/tmp/cc is not the delegated cc");
        let unavailable = Config { unavailable: Some("no SDK".into()), ..Config::default() };
        let spaced = parse_config(b"translate=/opt/my llvm/lib/clang/23 /usr/lib/llvm/lib/clang/23\0").unwrap();
        assert!(spaced.unavailable.unwrap().contains("characters a rewrite would need to escape"));
        assert_eq!(decide(&unavailable, &request("cc", "/usr/bin/kandelo-cc")).err().unwrap(), "delegation is unavailable: no SDK");
    }

    #[test]
    fn operator_programs_must_select_delegable_tools() {
        assert!(check_programs(&["/usr/bin/cc".into(), "/usr/bin/wasm32posix-ar".into()]).is_ok());
        assert!(check_programs(&["/bin/sh".into()]).unwrap_err().contains("does not name a delegable SDK tool"));
        assert!(check_programs(&["usr/bin/cc".into()]).unwrap_err().contains("absolute guest path"));
        assert!(check_programs(&[]).is_err());
    }

    #[test]
    fn decisions_are_json() {
        assert_eq!(json_string("a\"b\\c\nd\u{1}"), r#""a\"b\\c\nd\u0001""#);
    }

    #[test]
    fn the_tools_terminal_passes_output_through_unchanged() {
        let (mut controller, mut tool_end) = open_terminal(24, 50).unwrap();
        tool_end.write_all(b"a\nb\n").unwrap();
        let mut bytes = [0u8; 4];
        controller.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"a\nb\n");
        let mut size = WinSize { rows: 0, cols: 0, xpixel: 0, ypixel: 0 };
        #[cfg(target_os = "macos")]
        const TIOCGWINSZ: std::ffi::c_ulong = 0x40087468;
        #[cfg(not(target_os = "macos"))]
        const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
        // SAFETY: `size` is a valid winsize for the ioctl to fill.
        unsafe { ioctl(std::os::fd::AsRawFd::as_raw_fd(&tool_end), TIOCGWINSZ, &mut size as *mut WinSize) };
        assert_eq!((size.rows, size.cols), (24, 50));
    }

    #[test]
    fn a_terminals_last_output_is_relayed_after_the_tool_exits() {
        let (controller, mut tool_end) = open_terminal(24, 50).unwrap();
        let (finished, finished_writer) = std::io::pipe().unwrap();
        let reader = TerminalOutput { controller, _tool_end: tool_end.try_clone().unwrap(), finished };
        // The tool writes an unfinished line and exits before any of it is
        // read.
        tool_end.write_all(b"a\nlast").unwrap();
        drop(tool_end);
        drop(finished_writer);
        let mut relayed = Vec::new();
        relay_lines(reader, &mut relayed, |line| line.to_vec());
        assert_eq!(relayed, b"a\nlast");
    }

    /// Records each write the relay makes.
    struct Writes(Vec<Vec<u8>>);

    impl Write for Writes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.push(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_already_read_are_relayed_together() {
        let text: Vec<u8> = (0..20_000).flat_map(|n| format!("# {n} \"a.h\"\n").into_bytes()).collect();
        let mut writes = Writes(Vec::new());
        relay_lines(&text[..], &mut writes, |line| line.to_vec());
        assert_eq!(writes.0.concat(), text);
        // One write for each buffer the relay reads, not one for each line.
        assert!(writes.0.len() <= text.len().div_ceil(OUTPUT_FRAME_BYTES) + 1, "{} writes", writes.0.len());
    }

    #[test]
    fn a_line_is_relayed_before_the_relay_waits_for_more() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let (sent, received) = std::sync::mpsc::channel::<Vec<u8>>();
        struct Channel(std::sync::mpsc::Sender<Vec<u8>>);
        impl Write for Channel {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.send(bytes.to_vec());
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let relay = std::thread::spawn(move || relay_lines(reader, Channel(sent), |line| line.to_vec()));
        writer.write_all(b"first\n").unwrap();
        // The tool has not written more, and has not exited.
        let first = received.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(first, b"first\n");
        writer.write_all(b"second").unwrap();
        drop(writer);
        relay.join().unwrap();
        assert_eq!(received.try_iter().collect::<Vec<_>>().concat(), b"second");
    }

    #[test]
    fn a_closed_guest_stream_stops_the_relay() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let (guest_read, guest_write) = std::io::pipe().unwrap();
        // SAFETY: the pipe's write end, owned by the new file.
        let out: GuestOut = Arc::new(Mutex::new(unsafe { File::from_raw_fd(std::os::fd::IntoRawFd::into_raw_fd(guest_write)) }));
        let closed = Arc::new(AtomicBool::new(true));
        let stream = GuestStream { out, kind: frame::STDOUT, closed };
        let relay = std::thread::spawn(move || relay_lines(reader, stream, |line| line.to_vec()));
        writer.write_all(b"one\n").unwrap();
        relay.join().unwrap();
        // The relay stopped and closed its end: the tool's next write fails.
        assert_eq!(writer.write_all(b"two\n").unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        drop(guest_read);
    }

    /// A service's directories: a mount, its private temporary directory
    /// and its glue cache.
    struct ServiceDirs(std::path::PathBuf);

    impl ServiceDirs {
        fn new(name: &str) -> ServiceDirs {
            let dir = std::env::temp_dir().join(format!("kandelo-cc-supervisor-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["mount", "tmp", "glue-cache"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            std::fs::write(dir.join("mount/a.c"), "int a;\n").unwrap();
            ServiceDirs(std::fs::canonicalize(&dir).unwrap())
        }

        fn path(&self, sub: &str) -> String {
            self.0.join(sub).to_string_lossy().into_owned()
        }

        fn config(&self, operator_env: &[&str]) -> Config {
            let mut fields = vec![
                ("mount".to_string(), format!("rw /work {}", self.path("mount"))),
                ("tmpdir".to_string(), self.path("tmp")),
                ("glue-cache".to_string(), self.path("glue-cache")),
            ];
            fields.extend(operator_env.iter().map(|entry| ("tool-env".to_string(), entry.to_string())));
            parse_config(&encode_fields(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())))).unwrap()
        }
    }

    impl Drop for ServiceDirs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_tool_uses_the_services_glue_cache_and_only_the_service_names_it() {
        let dirs = ServiceDirs::new("glue-cache-env");
        let operator_cache = format!("{GLUE_CACHE_ENV}=/operator/cache");
        let config = dirs.config(&["PATH=/usr/bin", &operator_cache, "XDG_CACHE_HOME=/operator/xdg"]);
        let map = PathMap::new(config.roots.clone()).unwrap();
        let request = Request {
            name: "cc".into(),
            cwd: "/work".into(),
            env: fields(&[(GLUE_CACHE_ENV, "/work"), ("PATH", "/usr/bin")]),
            ..Request::default()
        };
        let plan = Plan {
            args: Vec::new(),
            host_cwd: dirs.path("mount"),
            reads_stdin: false,
            stdout: StdoutMode::Raw,
            rewrite_dependencies: Vec::new(),
            rewrite_line_markers: Vec::new(),
            local_dirs: Vec::new(),
            library_path: None,
        };
        let env = tool_environment(&config, &request, &plan, &map);
        let caches: Vec<&str> =
            env.iter().filter(|(key, _)| key == GLUE_CACHE_ENV).map(|(_, value)| value.as_str()).collect();
        assert_eq!(caches, [dirs.path("glue-cache")]);

        // Without a service cache the tool has none of its own to name.
        let config = Config { glue_cache: None, ..dirs.config(&[&operator_cache]) };
        let env = tool_environment(&config, &request, &plan, &map);
        assert!(!env.iter().any(|(key, _)| key == GLUE_CACHE_ENV), "{env:?}");
    }

    #[test]
    fn a_long_command_reaches_the_tool_in_a_response_file() {
        let dirs = ServiceDirs::new("long-command");
        let config = dirs.config(&[]);
        let short = vec!["-c".to_string(), "a file.c".into()];
        let (args, file) = native_args(&config, &short).unwrap();
        assert_eq!(args, short);
        assert!(file.is_none());

        // More than any system accepts for one program.
        let long: Vec<String> =
            (0..100_000).map(|n| format!("-Wl,--export=a \"quoted\" \\ name{n:040}")).collect();
        let (args, file) = native_args(&config, &long).unwrap();
        let [arg] = args.as_slice() else { panic!("{} arguments", args.len()) };
        let path = arg.strip_prefix('@').unwrap();
        assert!(path.starts_with(&dirs.path("tmp")), "{path}");
        let contents = std::fs::read_to_string(path).unwrap();
        assert_eq!(crate::flags::tokenize_gnu_response_file(&contents), long);
        drop(file);
        assert!(!Path::new(path).exists());
    }

    #[test]
    fn the_tool_links_for_the_guest_with_the_guests_fork_choice() {
        use crate::driver::DEFER_FORK_INSTRUMENTATION_ENV as DEFER;
        let dirs = ServiceDirs::new("delegated-env");
        let operator = [format!("{DELEGATED_ENV}=0"), format!("{DEFER}=1")];
        let config = dirs.config(&["PATH=/usr/bin", &operator[0], &operator[1]]);
        let map = PathMap::new(config.roots.clone()).unwrap();
        let plan = Plan {
            args: Vec::new(),
            host_cwd: dirs.path("mount"),
            reads_stdin: false,
            stdout: StdoutMode::Raw,
            rewrite_dependencies: Vec::new(),
            rewrite_line_markers: Vec::new(),
            local_dirs: Vec::new(),
            library_path: None,
        };
        let values = |env: &[(String, String)], name: &str| -> Vec<String> {
            env.iter().filter(|(key, _)| key == name).map(|(_, value)| value.clone()).collect()
        };
        // The guest cannot name the delegation mark, and the operator's
        // choices do not reach the tool: the guest's driver would not see them.
        let request = Request {
            name: "cc".into(),
            cwd: "/work".into(),
            env: fields(&[(DELEGATED_ENV, "0"), ("PATH", "/usr/bin")]),
            ..Request::default()
        };
        let env = tool_environment(&config, &request, &plan, &map);
        assert_eq!(values(&env, DELEGATED_ENV), ["1"]);
        assert!(values(&env, DEFER).is_empty(), "{env:?}");
        // The guest's own choice to defer fork instrumentation does.
        let request = Request { env: fields(&[(DEFER, "1")]), ..request };
        let env = tool_environment(&config, &request, &plan, &map);
        assert_eq!(values(&env, DELEGATED_ENV), ["1"]);
        assert_eq!(values(&env, DEFER), ["1"]);
    }

    #[test]
    fn the_tool_may_write_the_services_glue_cache_but_the_guest_cannot_name_it() {
        let dirs = ServiceDirs::new("glue-cache-policy");
        let config = dirs.config(&[]);
        let map = PathMap::new(config.roots.clone()).unwrap();
        let policy = service_policy(&config, &map, Path::new("/bin/sh"));
        for writable in ["mount", "tmp", "glue-cache"] {
            assert!(policy.write.contains(&dirs.path(writable)), "{writable}: {policy:?}");
        }
        // Only a mount's guest paths reach the host, and the cache is in
        // none: a guest command that names its host path is refused.
        let args = |output: String| ["-c".to_string(), "a.c".into(), "-o".into(), output];
        assert!(mapping::plan(Tool::Cc, &args("a.o".into()), "/work", &map).is_ok());
        for output in [format!("{}/x.o", dirs.path("glue-cache")), "/work/../glue-cache/x.o".into()] {
            let refusal = mapping::plan(Tool::Cc, &args(output.clone()), "/work", &map).err();
            assert!(refusal.is_some(), "{output} was mapped");
        }
    }

    #[test]
    fn the_guest_reports_only_its_local_directories() {
        let request = |dir: &str| {
            let mut request = Request::default();
            let fields = fields(&[("version", super::super::PROTOCOL_VERSION), ("name", "cc"), ("searched-dir", dir)]);
            parse_request(&fields, &mut request).map(|()| request.searched_dirs)
        };
        assert_eq!(request("/usr/local/include").unwrap(), ["/usr/local/include"]);
        assert_eq!(request("/usr/local/lib").unwrap(), ["/usr/local/lib"]);
        assert!(request("/usr/include").is_err());
    }

    #[test]
    fn the_tool_builds_for_the_guest_and_searches_what_the_supervisor_names() {
        let dirs = ServiceDirs::new("local-dirs-env");
        let operator = [format!("{DELEGATED_ENV}=0"), format!("{LOCAL_DIRS_ENV}=/opt/include=/usr/local/include")];
        let mut config = dirs.config(&["PATH=/usr/bin", &operator[0], &operator[1]]);
        config.programs = vec![("cc".into(), "/usr/bin/cc".into()), ("wasm32posix-ar".into(), "/usr/bin/wasm32posix-ar".into())];
        let request = |name: &str, args: &[&str], searched: &[&str]| Request {
            name: name.into(),
            program: format!("/usr/bin/{name}"),
            cwd: "/work".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: fields(&[(DELEGATED_ENV, "0"), (LOCAL_DIRS_ENV, "/work=/usr/local/lib"), ("PATH", "/usr/bin")]),
            searched_dirs: searched.iter().map(|d| d.to_string()).collect(),
            ..Request::default()
        };
        let values = |env: &[(String, String)], name: &str| -> Vec<String> {
            env.iter().filter(|(key, _)| key == name).map(|(_, value)| value.clone()).collect()
        };
        // Neither the guest nor the operator names what the tool searches.
        let empty = request("cc", &["-c", "a.c"], &[]);
        let Decision { map, plan, .. } = decide(&config, &empty).unwrap();
        let env = tool_environment(&config, &empty, &plan, &map);
        assert_eq!(values(&env, DELEGATED_ENV), ["1"]);
        assert_eq!(values(&env, LOCAL_DIRS_ENV), [""]);
        // Directories off the mounts that hold files in the guest: the run
        // stays there.
        let holding = request("cc", &["-c", "a.c"], &["/usr/local/include"]);
        let refusal = decide(&config, &holding).err().unwrap();
        assert!(refusal.contains("/usr/local/include"), "{refusal}");
        // An archiver searches nothing.
        let ar = request("wasm32posix-ar", &["rc", "liba.a", "a.c"], &["/usr/local/lib"]);
        assert!(decide(&config, &ar).is_ok());
        // A host-backed /usr/local is searched at its host path.
        std::fs::create_dir_all(dirs.0.join("prefix/include")).unwrap();
        config.roots.push(Root { guest: "/usr/local".into(), host: dirs.path("prefix"), writable: true });
        let Decision { map, plan, .. } = decide(&config, &holding).unwrap();
        let env = tool_environment(&config, &holding, &plan, &map);
        assert_eq!(
            values(&env, LOCAL_DIRS_ENV),
            [format!("{0}/include=/usr/local/include\n{0}/lib=/usr/local/lib", dirs.path("prefix"))]
        );
    }

    #[test]
    fn only_forwarded_signals_reach_the_tool() {
        assert_eq!(native_signal(2), Some(2));
        assert_eq!(native_signal(9), None);
        assert_eq!(native_signal(19), None);
    }
}
