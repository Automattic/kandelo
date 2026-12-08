//! `kandelo-cc delegate`: the build machine's half of SDK tool delegation.
//!
//! The Node host's delegation service starts one supervisor per guest
//! connection and only moves bytes: the guest's connection is this
//! program's standard input and output, the host's configuration (mounts,
//! the native copy of the guest SDK, the operator's program list) arrives
//! on file descriptor 3, and this program reports to the host on file
//! descriptor 4, one JSON object per line: `{"group":N}` once the tool runs
//! (the host kills that process group if the machine goes away), and the
//! decision for the request (`SdkToolDecision` in the host service).
//!
//! Everything the guest sees is decided here: whether the program is one
//! the operator listed, whether every path maps onto a host-backed mount,
//! the ACCEPT or REFUSE answer, the tool's output with host paths turned
//! back into guest paths, the signals forwarded to the tool, and how it
//! ended. The tool is this program again, running as the SDK tool the guest
//! asked for, with the translated arguments, the guest's umask and resource
//! limits, and an environment built from scratch.
//!
//! Signals go to the tool's own process group, as a terminal would send
//! them; this process is outside it, so it always outlives the tool and
//! reports how the tool ended. When the guest's connection ends first, the
//! guest process is gone and the tool is killed.

use super::mapping::{self, Access, PathMap, Plan, Root, StdoutMode};
use super::translate::Translation;
use super::{MAX_FRAME_PAYLOAD, Tool, decode_fields, encode_fields, encode_frame, frame};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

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
    fn kill(pid: i32, signal: i32) -> i32;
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

/// What the operator's host service tells every supervisor it starts: the
/// mounts, the native copy of the guest SDK, the programs that may be
/// delegated, and the native tool's environment. Only the host writes it;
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
    /// Delegated programs: the driver name and the guest program it is.
    programs: Vec<(String, String)>,
    /// Why no run can be delegated, when the host could not prepare.
    unavailable: Option<String>,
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
            "unavailable" => config.unavailable = Some(value),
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
                && key != PREFIX_MAPS_ENV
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
fn decide(config: &Config, request: &Request) -> Result<(Tool, PathMap, Plan), String> {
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
    if let Some(reason) = mapping::environment_refusal(&request.env) {
        return Err(reason);
    }
    let map = PathMap::new(config.roots.clone())?;
    let plan = mapping::plan(tool, &request.args, &request.cwd, &map)?;
    Ok((tool, map, plan))
}

/// One frame from the guest; `None` at the end of its connection.
fn read_frame(input: &mut impl Read) -> std::io::Result<Option<(u8, Vec<u8>)>> {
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
/// the guest's descriptor as STDOUT or STDERR frames.
struct GuestStream {
    out: GuestOut,
    kind: u8,
}

impl Write for GuestStream {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let n = bytes.len().min(OUTPUT_FRAME_BYTES);
        send(&self.out, self.kind, &bytes[..n])?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// How the native tool ended, for the guest and the host's report.
enum Outcome {
    Status(i32),
    Signal(&'static str),
}

/// JSON text for `value`, for the host's report.
fn json_string(value: &str) -> String {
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
fn serve_guest(mut input: File, mut stdin: Option<ChildStdin>, group: i32, state: Arc<Mutex<RunState>>) {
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

fn run(config: &Config, mut input: File, out: GuestOut, report: &mut File) -> Result<(), String> {
    let mut request = Request::default();
    let open = match read_frame(&mut input) {
        Ok(Some((frame::OPEN, payload))) => payload,
        // No request (a connection that ended, or not this protocol): no
        // command to decide about.
        _ => return Ok(()),
    };
    let decided = decode_fields(&open)
        .map_err(|_| "malformed request".to_string())
        .and_then(|fields| parse_request(&fields, &mut request))
        .and_then(|()| decide(config, &request));
    let (_tool, map, plan) = match decided {
        Ok(decided) => decided,
        Err(reason) => {
            let reason = reason.replace('\n', " ");
            report_decision(report, &request, Err(&reason));
            let _ = send(&out, frame::REFUSE, reason.as_bytes());
            return Ok(());
        }
    };
    let env = tool_environment(config, &request, &plan, &map);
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
    let translation = Translation::new(
        map.roots()
            .iter()
            .map(|root| (root.host.clone(), root.guest.clone()))
            .chain(config.translations.iter().cloned())
            .chain(private_tmp),
    );
    let program = std::env::current_exe().map_err(|error| format!("cannot locate the SDK driver: {error}"))?;

    let consume = if plan.reads_stdin { "consume" } else { "none" };
    send(&out, frame::ACCEPT, &encode_fields([("stdin", consume)])).map_err(|e| e.to_string())?;
    apply_limits(&request);
    let mut stderr = GuestStream { out: out.clone(), kind: frame::STDERR };

    let mut command = Command::new(&program);
    command
        .args(&plan.args)
        .current_dir(&plan.host_cwd)
        .env_clear()
        .envs(env)
        .process_group(0)
        .stdin(if plan.reads_stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = writeln!(stderr, "{}: cannot run the SDK driver: {error}", request.name);
            return finish(report, &out, &request, Outcome::Status(127));
        }
    };
    let group = child.id() as i32;
    // The host kills this group if the machine goes away while it runs.
    writeln!(report, "{{\"group\":{group}}}").map_err(|e| e.to_string())?;

    let state = Arc::new(Mutex::new(RunState::default()));
    {
        let stdin = child.stdin.take();
        let state = state.clone();
        std::thread::spawn(move || serve_guest(input, stdin, group, state));
    }
    let stderr_relay = child.stderr.take().map(|pipe| {
        let t = translation.clone();
        let stream = GuestStream { out: out.clone(), kind: frame::STDERR };
        std::thread::spawn(move || relay_lines(pipe, stream, |line| t.paths(line)))
    });
    let stdout_relay = child.stdout.take().map(|mut pipe| {
        let t = translation.clone();
        let mode = plan.stdout;
        let mut stream = GuestStream { out: out.clone(), kind: frame::STDOUT };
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
            StdoutMode::Raw => {
                if std::io::copy(&mut pipe, &mut stream).is_err() {
                    let _ = std::io::copy(&mut pipe, &mut std::io::sink());
                }
            }
        })
    });
    let status = child.wait().map_err(|error| format!("waiting for the SDK driver: {error}"));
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
    // SAFETY: the host service opens these descriptors for this process and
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

    fn fields(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_guest_cannot_name_host_fields() {
        let mut request = Request::default();
        let result = parse_request(
            &fields(&[("version", "1"), ("name", "cc"), ("arg", "-c"), ("mount", "rw / /")]),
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
    fn only_forwarded_signals_reach_the_tool() {
        assert_eq!(native_signal(2), Some(2));
        assert_eq!(native_signal(9), None);
        assert_eq!(native_signal(19), None);
    }
}
