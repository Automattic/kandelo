//! `kandelo-cc delegate --service`: one computer's delegation service.
//!
//! The Node host (`host/src/owner/sdk-tool-delegation.ts`) starts one of these per
//! computer. It gives this program what only the host has, the guest's files
//! and connections, and this program does the rest: it prepares a native copy
//! of the guest's SDK, starts a supervisor for each connection, reports what
//! each decided, and cleans up.
//!
//! Standard input and output carry frames (`encode_frame`) of the types in
//! [`host`]. Guest connections arrive on a Unix socket in the service's
//! private directory; the host names the guest process first, as a u32 LE.
//!
//! When standard input ends, however the host went away, the service kills
//! the native tools still running and removes its directory.

use super::supervisor::{check_programs, json_string, read_frame};
use super::{SERVICE_PROGRAMS, decode_fields, encode_fields, encode_frame};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

/// Frame types between the host and the service. A request and its answer
/// carry the same u32 LE number first.
pub mod host {
    /// Host, first: fields `mount` (`ro|rw <guest> <host>`) and `program` (a
    /// guest path that may be delegated; none means every SDK tool).
    pub const CONFIG: u8 = 1;
    /// Host: a directory's entries, each as fields `name`, `mode`, `size` and,
    /// for a symbolic link, `target`.
    pub const ENTRIES: u8 = 2;
    /// Host: bytes of a file.
    pub const BYTES: u8 = 3;
    /// Host: the guest has no such directory or file.
    pub const ABSENT: u8 = 4;
    /// Service: it listens on the socket named by the payload.
    pub const READY: u8 = 16;
    /// Service: list this guest directory.
    pub const LIST: u8 = 17;
    /// Service: read up to u32 LE bytes at offset u64 LE of this guest file.
    pub const READ: u8 = 18;
    /// Service: what became of one request, as JSON (`SdkToolDecision`).
    pub const DECISION: u8 = 19;
}

/// The guest SDK the native SDK must match (docs/filesystem-layout.md).
const GUEST_SDK_DIR: &str = "/usr/lib/kandelo/wasm32posix";
/// The guest's wasm32 sysroot: the system's own `/usr`, whose `include` holds
/// the C library's headers and whose `lib` holds its libraries beside other
/// programs' directories (toolchain.rs).
pub(super) const GUEST_SYSROOT: &str = "/usr";
const GUEST_CLANG_RESOURCE_PARENT: &str = "/usr/lib/llvm/lib/clang";
/// The most the host reads at once (`MAX_VFS_FILE_RANGE_BYTES`).
const READ_BYTES: u64 = 1024 * 1024;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

unsafe extern "C" {
    fn dup2(from: i32, to: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn kill(pid: i32, signal: i32) -> i32;
}
const F_DUPFD: i32 = 0;
const SIGKILL: i32 = 9;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Entry {
    name: String,
    mode: u32,
    size: u64,
    target: Option<String>,
}

impl Entry {
    fn kind(&self) -> u32 {
        self.mode & S_IFMT
    }
}

/// The guest's filesystem.
trait GuestFiles: Sync {
    fn list(&self, path: &str) -> Result<Option<Vec<Entry>>, String>;
    fn read(&self, path: &str, offset: u64, length: u64) -> Result<Option<Vec<u8>>, String>;
}

/// The host's end of standard input and output.
struct HostLink {
    out: Mutex<File>,
    next: AtomicU32,
    waiting: Mutex<HashMap<u32, mpsc::Sender<(u8, Vec<u8>)>>>,
}

impl HostLink {
    fn send(&self, kind: u8, payload: &[u8]) -> Result<(), String> {
        let mut out = self.out.lock().unwrap();
        out.write_all(&encode_frame(kind, payload)).map_err(|error| format!("the host is gone: {error}"))
    }

    fn ask(&self, kind: u8, payload: &[u8]) -> Result<(u8, Vec<u8>), String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id, answer);
        self.send(kind, &[&id.to_le_bytes(), payload].concat())?;
        answered.recv().map_err(|_| "the host is gone".to_string())
    }

    fn answer(&self, kind: u8, payload: Vec<u8>) {
        let Some((id, rest)) = payload.split_first_chunk::<4>() else { return };
        if let Some(waiting) = self.waiting.lock().unwrap().remove(&u32::from_le_bytes(*id)) {
            let _ = waiting.send((kind, rest.to_vec()));
        }
    }
}

impl GuestFiles for HostLink {
    fn list(&self, path: &str) -> Result<Option<Vec<Entry>>, String> {
        let (kind, payload) = self.ask(host::LIST, path.as_bytes())?;
        if kind != host::ENTRIES {
            return Ok(None);
        }
        let mut entries: Vec<Entry> = Vec::new();
        for (key, value) in decode_fields(&payload)? {
            if key == "name" {
                entries.push(Entry { name: value, ..Entry::default() });
                continue;
            }
            let entry = entries.last_mut().ok_or("a directory entry has no name")?;
            let number = || value.parse::<u64>().map_err(|_| format!("malformed {key} {value:?}"));
            match key.as_str() {
                "mode" => entry.mode = number()? as u32,
                "size" => entry.size = number()?,
                "target" => entry.target = Some(value),
                _ => return Err(format!("unknown directory entry field {key}")),
            }
        }
        Ok(Some(entries))
    }

    fn read(&self, path: &str, offset: u64, length: u64) -> Result<Option<Vec<u8>>, String> {
        let request = [&offset.to_le_bytes()[..], &(length as u32).to_le_bytes(), path.as_bytes()].concat();
        let (kind, bytes) = self.ask(host::READ, &request)?;
        Ok((kind == host::BYTES).then_some(bytes))
    }
}

/// Resolve the symbolic links of a guest path; `None` if it does not exist.
fn resolve_guest_path(files: &impl GuestFiles, path: &str) -> Result<Option<String>, String> {
    let parts = |path: &str| -> VecDeque<String> {
        path.split('/').filter(|part| !part.is_empty()).map(str::to_string).collect()
    };
    let mut pending = parts(path);
    let mut resolved: Vec<String> = Vec::new();
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        match part.as_str() {
            "." => continue,
            ".." => {
                resolved.pop();
                continue;
            }
            _ => {}
        }
        let entries = files.list(&format!("/{}", resolved.join("/")))?.unwrap_or_default();
        let Some(entry) = entries.into_iter().find(|entry| entry.name == part) else { return Ok(None) };
        match entry.target.as_deref().filter(|_| entry.kind() == S_IFLNK) {
            Some(target) => {
                links += 1;
                if links > 40 {
                    return Ok(None);
                }
                if target.starts_with('/') {
                    resolved.clear();
                }
                let mut next = parts(target);
                next.append(&mut pending);
                pending = next;
            }
            None => resolved.push(part),
        }
    }
    Ok(Some(format!("/{}", resolved.join("/"))))
}

/// The target a symbolic link in the copy of the guest tree `root` gets: the
/// same file inside the copy, spelled relative to the link. A guest link that
/// leads out of the tree would name a different file on the host, so the copy
/// fails instead.
fn copied_link_target(root: &str, link: &str, target: &str) -> Result<String, String> {
    let directory = link.rsplit_once('/').map_or("", |(directory, _)| directory);
    let full = if target.starts_with('/') { target.to_string() } else { format!("{directory}/{target}") };
    let mut resolved: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(resolved.pop()),
            part => resolved.push(part),
        }
    }
    let inside: Vec<&str> = root.split('/').filter(|part| !part.is_empty()).collect();
    if !resolved.starts_with(&inside) {
        return Err(format!("the guest SDK link {link} points outside {root} (to {target})"));
    }
    let from: Vec<&str> = directory.split('/').filter(|part| !part.is_empty()).collect();
    let shared = from.iter().zip(&resolved).take_while(|(left, right)| left == right).count();
    let up = std::iter::repeat_n("..", from.len() - shared);
    let relative: Vec<&str> = up.chain(resolved[shared..].iter().copied()).collect();
    Ok(if relative.is_empty() { ".".into() } else { relative.join("/") })
}

/// Whether an entry of the guest's `/usr/lib` belongs to its wasm32 sysroot:
/// libraries, startup objects and pkg-config files.
fn is_sysroot_library(entry: &Entry) -> bool {
    entry.kind() == S_IFREG || (entry.kind() == S_IFDIR && entry.name == "pkgconfig")
}

/// Copy a guest directory tree to a new host directory, taking only the
/// entries of the directory itself that `keep` accepts. Returns their names.
fn copy_guest_tree(
    files: &impl GuestFiles,
    guest: &str,
    destination: &Path,
    keep: impl Fn(&Entry) -> bool,
) -> Result<Vec<String>, String> {
    let list = |path: &str| files.list(path)?.ok_or_else(|| format!("the guest has no SDK at {path}"));
    let mut top = list(guest)?;
    top.retain(keep);
    let names = top.iter().map(|entry| entry.name.clone()).collect();
    let mut top = Some(top);
    let mut directories = vec![(guest.to_string(), destination.to_path_buf())];
    let mut copies = Vec::new();
    while let Some((from, to)) = directories.pop() {
        let entries = top.take().map_or_else(|| list(&from), Ok)?;
        fs::create_dir_all(&to).map_err(|error| format!("{}: {error}", to.display()))?;
        for entry in entries {
            let (from, to) = (format!("{from}/{}", entry.name), to.join(&entry.name));
            match entry.kind() {
                S_IFDIR => directories.push((from, to)),
                S_IFLNK => {
                    let target = copied_link_target(guest, &from, entry.target.as_deref().unwrap_or(""))?;
                    symlink(target, &to).map_err(|error| format!("{}: {error}", to.display()))?;
                }
                S_IFREG => copies.push((from, to, entry)),
                // Devices and sockets have no place in an SDK.
                _ => {}
            }
        }
    }
    // A few reads in flight: each is a round trip to the kernel worker.
    let next = Mutex::new(copies.iter());
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| -> Result<(), String> {
                    loop {
                        let Some((from, to, entry)) = next.lock().unwrap().next() else { return Ok(()) };
                        copy_guest_file(files, from, to, entry)?;
                    }
                })
            })
            .collect();
        workers.into_iter().try_for_each(|worker| worker.join().expect("a copy does not panic"))
    })?;
    Ok(names)
}

fn copy_guest_file(files: &impl GuestFiles, from: &str, to: &Path, entry: &Entry) -> Result<(), String> {
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < entry.size {
        let offset = bytes.len() as u64;
        match files.read(from, offset, READ_BYTES.min(entry.size - offset))? {
            Some(part) if !part.is_empty() => bytes.extend(part),
            _ => return Err(format!("the guest SDK file {from} changed while it was copied")),
        }
    }
    fs::write(to, bytes)
        .and_then(|()| fs::set_permissions(to, fs::Permissions::from_mode(entry.mode & 0o777)))
        .map_err(|error| format!("{}: {error}", to.display()))
}

struct Config {
    programs: Vec<String>,
    /// `mount` fields, passed on to each supervisor.
    mounts: Vec<String>,
}

fn parse_config(payload: &[u8]) -> Result<Config, String> {
    let mut config = Config { programs: Vec::new(), mounts: Vec::new() };
    for (key, value) in decode_fields(payload)? {
        match key.as_str() {
            "program" => config.programs.push(value),
            "mount" => config.mounts.push(value),
            _ => return Err(format!("unknown service field {key}")),
        }
    }
    if config.programs.is_empty() {
        config.programs = SERVICE_PROGRAMS.iter().map(|name| format!("/usr/bin/{name}")).collect();
    }
    check_programs(&config.programs)?;
    Ok(config)
}

fn text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| format!("{} is not UTF-8", path.display()))
}

/// The configuration every supervisor reads, with the SDK it names.
fn prepare(files: &impl GuestFiles, config: &Config, work: &Path) -> Result<Vec<(String, String)>, String> {
    let mut fields: Vec<(String, String)> = Vec::new();
    // A guest driver names the program it runs as by its resolved path
    // (/proc/self/exe).
    for program in &config.programs {
        if let Some(real) = resolve_guest_path(files, program)? {
            let name = program.rsplit('/').next().unwrap_or(program);
            fields.push(("program".into(), format!("{name} {real}")));
        }
    }

    // The native SDK compiles against a copy of the guest's own sysroot and
    // glue, so both tools read the same headers and libraries. Of /usr/lib it
    // copies the sysroot's own entries, with a root for each: a path in
    // another program's directory there (llvm, perl5, ...) has no root, so a
    // command naming one runs in the guest.
    let (sysroot, glue) = (work.join("sdk/sysroot"), work.join("sdk/glue"));
    let (include, lib) = (sysroot.join("include"), sysroot.join("lib"));
    let guest_lib = format!("{GUEST_SYSROOT}/lib");
    copy_guest_tree(files, &format!("{GUEST_SYSROOT}/include"), &include, |_| true)?;
    let libraries = copy_guest_tree(files, &guest_lib, &lib, is_sysroot_library)?;
    if !libraries.iter().any(|name| name == "libc.a") {
        return Err(format!("the guest has no SDK at {guest_lib}"));
    }
    copy_guest_tree(files, &format!("{GUEST_SDK_DIR}/glue"), &glue, |_| true)?;

    // Clang's own headers: the same version on both sides, named by the guest
    // path in everything the tool writes.
    let mut versions = files.list(GUEST_CLANG_RESOURCE_PARENT)?.unwrap_or_default();
    versions.retain(|entry| entry.kind() == S_IFDIR);
    let [version] = versions.as_slice() else {
        return Err(format!(
            "the guest SDK has {} clang resource directories in {GUEST_CLANG_RESOURCE_PARENT}",
            versions.len()
        ));
    };
    let resource = native_resource_dir(&sysroot, &glue)?;
    if resource.file_name() != Some(version.name.as_ref()) {
        return Err(format!(
            "the native clang ({}) is not the guest SDK's clang {}",
            resource.display(),
            version.name
        ));
    }

    // Links reuse the SDK glue objects an earlier link compiled
    // (glue_cache.rs). The cache holds only what this computer's links
    // compiled and goes with the service.
    let (tmp, glue_cache) = (work.join("tmp"), work.join("glue-cache"));
    for directory in [&tmp, &glue_cache] {
        fs::create_dir_all(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    }
    fields.extend(config.mounts.iter().map(|mount| ("mount".into(), mount.clone())));
    fields.push(("sdk-root".into(), format!("{GUEST_SYSROOT}/include {}", text(&include)?)));
    for name in &libraries {
        fields.push(("sdk-root".into(), format!("{guest_lib}/{name} {}", text(&lib.join(name))?)));
    }
    fields.push(("sdk-root".into(), format!("{GUEST_SDK_DIR}/glue {}", text(&glue)?)));
    fields.push(("sdk-sysroot".into(), text(&sysroot)?.into()));
    fields.push(("sdk-glue".into(), text(&glue)?.into()));
    fields.push((
        "translate".into(),
        format!("{} {GUEST_CLANG_RESOURCE_PARENT}/{}", text(&resource)?, version.name),
    ));
    fields.push(("tmpdir".into(), text(&tmp)?.into()));
    fields.push(("glue-cache".into(), text(&glue_cache)?.into()));
    if let Some(rustc) = std::env::var_os(RUSTC_ENV).filter(|path| !path.is_empty()) {
        fields.push(match rustc_release(Path::new(&rustc)) {
            Ok(release) => ("rustc".into(), format!("{}\n{release}", text(Path::new(&rustc))?)),
            Err(reason) => ("rustc-unavailable".into(), reason),
        });
    }
    if let Some(tools) = std::env::var_os(GO_TOOLS_ENV).filter(|path| !path.is_empty()) {
        fields.push(match go_release(Path::new(&tools)) {
            Ok(release) => ("go-tools".into(), format!("{}\n{release}", text(Path::new(&tools))?)),
            Err(reason) => ("go-tools-unavailable".into(), reason),
        });
    }
    for (key, value) in std::env::vars_os() {
        if let (Some(key), Some(value)) = (key.to_str(), value.to_str())
            && !key.contains('=')
        {
            fields.push(("tool-env".into(), format!("{key}={value}")));
        }
    }
    Ok(fields)
}

/// Names the build machine's rustc for guests (`delegate::rustc`), in the
/// operator's environment. Absent, every rustc runs in the guest.
const RUSTC_ENV: &str = "WASM_POSIX_GUEST_RUSTC";

/// The same for the directory of its Go tools (`delegate::go`).
const GO_TOOLS_ENV: &str = "WASM_POSIX_GUEST_GO_TOOLS";

/// The one line a compiler says of itself, which starts with its name.
fn version_line(variable: &str, program: &Path, option: &str, name: &str) -> Result<String, String> {
    let failed = |detail: String| format!("cannot run {variable}, {}: {detail}", program.display());
    if !program.is_absolute() {
        return Err(failed("it is not an absolute path".into()));
    }
    let output =
        Command::new(program).arg(option).stdin(Stdio::null()).output().map_err(|error| failed(error.to_string()))?;
    let line = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !line.starts_with(name) || line.contains('\n') {
        return Err(failed(format!("{} {}", output.status, String::from_utf8_lossy(&output.stderr).trim())));
    }
    Ok(line)
}

/// The line `rustc --version` prints.
fn rustc_release(rustc: &Path) -> Result<String, String> {
    version_line(RUSTC_ENV, rustc, "--version", "rustc ")
}

/// The release in `compile version go1.28 buildID=...`.
fn go_release(tools: &Path) -> Result<String, String> {
    let line = version_line(GO_TOOLS_ENV, &tools.join("compile"), "-V=full", "compile version ")?;
    Ok(line.split(' ').nth(2).unwrap_or_default().into())
}

fn driver() -> Result<Command, String> {
    std::env::current_exe().map(Command::new).map_err(|error| format!("cannot locate the SDK driver: {error}"))
}

/// Clang's resource directory. The driver looks for a sysroot before it runs
/// clang, and an installed driver has none of its own.
fn native_resource_dir(sysroot: &Path, glue: &Path) -> Result<PathBuf, String> {
    let failed = |detail: String| format!("cannot find the native clang's resource directory: {detail}");
    let output = driver()?
        .arg("-print-resource-dir")
        .env("WASM_POSIX_INVOKED_AS", "wasm32posix-cc")
        .env("WASM_POSIX_SYSROOT", sysroot)
        .env("WASM_POSIX_GLUE_DIR", glue)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| failed(error.to_string()))?;
    let directory = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !directory.starts_with('/') {
        return Err(failed(format!("{} {}", output.status, String::from_utf8_lossy(&output.stderr).trim())));
    }
    fs::canonicalize(directory).map_err(|error| failed(error.to_string()))
}

/// The supervisors that run, by process, each with its tool's process group.
#[derive(Default)]
struct Running {
    closed: bool,
    groups: HashMap<i32, Option<i32>>,
}

struct Service {
    link: HostLink,
    work: PathBuf,
    running: Mutex<Running>,
    ended: Condvar,
}

impl Service {
    fn report(&self, pid: u32, decision: &str) {
        // The supervisor's object, with the guest process it was for.
        let _ = self.link.send(host::DECISION, format!("{{\"pid\":{pid},{decision}").as_bytes());
    }

    fn unanswered(&self, pid: u32, reason: &str) {
        let reason = json_string(reason);
        self.report(pid, &format!("\"name\":\"\",\"args\":[],\"delegated\":false,\"reason\":{reason}}}"));
    }

    /// Start a supervisor for one guest connection.
    ///
    /// WHY only from the accept loop: macOS cannot create a descriptor closed
    /// on exec in one step, so a process started by another thread could
    /// inherit a connection or a pipe, and its reader would never see the end.
    fn serve(self: &Arc<Self>, mut connection: UnixStream, config: &Path) -> Result<(), String> {
        let text = |error: std::io::Error| error.to_string();
        let mut pid = [0; 4];
        connection.set_read_timeout(Some(Duration::from_secs(5))).map_err(text)?;
        connection.read_exact(&mut pid).map_err(text)?;
        connection.set_read_timeout(None).map_err(text)?;
        let pid = u32::from_le_bytes(pid);

        let start = || -> Result<_, String> {
            let config = File::open(config).map_err(text)?;
            let (reports, report) = std::io::pipe().map_err(text)?;
            let mut command = driver()?;
            command
                .arg("delegate")
                .env("WASM_POSIX_INVOKED_AS", "kandelo-cc")
                .stdin(OwnedFd::from(connection.try_clone().map_err(text)?))
                .stdout(OwnedFd::from(connection))
                .stderr(Stdio::null());
            let (config_fd, report_fd) = (config.as_raw_fd(), report.as_raw_fd());
            // SAFETY: fcntl and dup2 are async-signal-safe. Both descriptors
            // stay open in the parent until `spawn` returns, and are copied
            // out of the way before 3 and 4 are replaced.
            unsafe {
                command.pre_exec(move || {
                    let (config, report) = (fcntl(config_fd, F_DUPFD, 10), fcntl(report_fd, F_DUPFD, 10));
                    if config < 0 || report < 0 || dup2(config, 3) < 0 || dup2(report, 4) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // The supervisor keeps 3 and 4 from its tool; it does not
                    // know of these.
                    for copy in [config, report] {
                        fcntl(copy, 2, 1);
                    }
                    Ok(())
                });
            }
            let mut running = self.running.lock().unwrap();
            if running.closed {
                return Err("the computer is going away".into());
            }
            let child = command.spawn().map_err(text)?;
            running.groups.insert(child.id() as i32, None);
            Ok((child, reports))
        };
        // Closing the connection unanswered runs the tool in the guest.
        let (child, reports) = start().map_err(|error| {
            let reason = format!("cannot start the native SDK driver: {error}");
            self.unanswered(pid, &reason);
            reason
        })?;
        let service = self.clone();
        std::thread::spawn(move || service.follow(pid, child, reports));
        Ok(())
    }

    /// Pass a supervisor's reports on until it ends.
    fn follow(&self, pid: u32, mut child: Child, reports: std::io::PipeReader) {
        let id = child.id() as i32;
        let mut decided = false;
        let mut failure = None;
        for line in BufReader::new(reports).lines().map_while(Result::ok) {
            if let Some(group) = line.strip_prefix("{\"group\":").and_then(|rest| rest.strip_suffix('}')) {
                self.running.lock().unwrap().groups.insert(id, group.parse().ok());
            } else if let Some(error) = line.strip_prefix("{\"error\":").and_then(|rest| rest.strip_suffix('}')) {
                failure = Some(error.to_string());
            } else if let Some(decision) = line.strip_prefix('{') {
                decided = true;
                self.report(pid, decision);
            }
        }
        let status = child.wait();
        let mut running = self.running.lock().unwrap();
        running.groups.remove(&id);
        self.ended.notify_all();
        let closed = running.closed;
        drop(running);
        let failed = failure.is_some() || !status.as_ref().is_ok_and(|status| status.success());
        if !decided && !closed && failed {
            let detail = failure.unwrap_or_else(|| status.map_or_else(|e| e.to_string(), |s| s.to_string()));
            self.unanswered(pid, &format!("the native SDK driver failed: {detail}"));
        }
    }

    fn close(&self) {
        let mut running = self.running.lock().unwrap();
        running.closed = true;
        for (supervisor, group) in &running.groups {
            // SAFETY: signals the tool's own process group and a child that
            // has not been waited for, so neither number is reused.
            unsafe {
                if let Some(group) = group {
                    kill(-group, SIGKILL);
                }
                kill(*supervisor, SIGKILL);
            }
        }
        let patience = Duration::from_secs(5);
        drop(self.ended.wait_timeout_while(running, patience, |running| !running.groups.is_empty()));
        let _ = fs::remove_dir_all(&self.work);
    }
}

/// A directory only this user can enter, for the socket, the SDK copy and the
/// tools' temporary files.
fn private_directory() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let base = fs::canonicalize(&base).map_err(|error| format!("{}: {error}", base.display()))?;
    // A Unix socket's path may be no longer than 104 bytes on macOS.
    let base = if base.as_os_str().len() > 60 { PathBuf::from("/tmp") } else { base };
    let base = fs::canonicalize(&base).map_err(|error| format!("{}: {error}", base.display()))?;
    for attempt in 0..100 {
        let path = base.join(format!("kandelo-sdk-delegation-{}-{attempt}", std::process::id()));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    Err(format!("no free name for a private directory in {}", base.display()))
}

/// Entry point for `kandelo-cc delegate --service`.
pub fn service_main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    // SAFETY: nothing else in this process owns its standard input and output.
    let (mut input, out) = unsafe { (File::from_raw_fd(0), File::from_raw_fd(1)) };
    let config = match read_frame(&mut input) {
        Ok(Some((host::CONFIG, payload))) => parse_config(&payload)?,
        _ => return Err("the host sent no configuration".into()),
    };
    let work = private_directory()?;
    let socket = work.join("socket");
    let listener = UnixListener::bind(&socket).map_err(|error| {
        let _ = fs::remove_dir_all(&work);
        format!("{}: {error}", socket.display())
    })?;
    let link = HostLink { out: Mutex::new(out), next: AtomicU32::new(0), waiting: Mutex::default() };
    let service = Arc::new(Service { link, work, running: Mutex::default(), ended: Condvar::new() });
    service.link.send(host::READY, text(&socket)?.as_bytes())?;
    {
        let service = service.clone();
        std::thread::spawn(move || {
            while let Ok(Some((kind, payload))) = read_frame(&mut input) {
                service.link.answer(kind, payload);
            }
            service.close();
            std::process::exit(0);
        });
    }
    // A private file rather than a pipe: each supervisor reads it to its end.
    let prepared = service.work.join("config");
    for connection in listener.incoming() {
        let connection = connection.map_err(|error| format!("{}: {error}", socket.display()))?;
        if !prepared.exists() {
            // The supervisor refuses with this reason, naming the command.
            let fields = prepare(&service.link, &config, &service.work)
                .unwrap_or_else(|reason| vec![("unavailable".into(), reason)]);
            let fields = encode_fields(fields.iter().map(|(key, value)| (key.as_str(), value.as_str())));
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&prepared)
                .and_then(|mut file| file.write_all(&fields))
                .map_err(|error| format!("{}: {error}", prepared.display()))?;
        }
        // A connection that cannot be served has been reported and closed.
        let _ = service.serve(connection, &prepared);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guest filesystem held in a map: a directory, a link or file bytes.
    #[derive(Default)]
    struct Tree(HashMap<String, (u32, Vec<u8>)>);

    impl Tree {
        fn with(mut self, path: &str, mode: u32, contents: &str) -> Self {
            self.0.insert(path.into(), (mode, contents.into()));
            self
        }
    }

    impl GuestFiles for Tree {
        fn list(&self, path: &str) -> Result<Option<Vec<Entry>>, String> {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let entries: Vec<_> = self
                .0
                .iter()
                .filter_map(|(path, (mode, contents))| {
                    let name = path.strip_prefix(&prefix).filter(|name| !name.contains('/'))?;
                    let target = (mode & S_IFMT == S_IFLNK).then(|| String::from_utf8(contents.clone()).unwrap());
                    Some(Entry { name: name.into(), mode: *mode, size: contents.len() as u64, target })
                })
                .collect();
            Ok((!entries.is_empty()).then_some(entries))
        }

        fn read(&self, path: &str, offset: u64, length: u64) -> Result<Option<Vec<u8>>, String> {
            let (_, contents) = &self.0[path];
            Ok(Some(contents[offset as usize..].iter().copied().take((length as usize).min(3)).collect()))
        }
    }

    #[test]
    fn links_stay_inside_the_copy() {
        let root = "/usr/lib/kandelo/wasm32posix/sysroot";
        let target = |link: &str, target: &str| copied_link_target(root, &format!("{root}/{link}"), target);
        assert_eq!(target("lib/libc.so", "libc.a").unwrap(), "libc.a");
        assert_eq!(target("lib/x.a", &format!("{root}/include/x.h")).unwrap(), "../include/x.h");
        assert_eq!(target("lib", ".").unwrap(), ".");
        assert!(target("lib/x.a", "/etc/passwd").unwrap_err().contains("points outside"));
        assert!(target("lib/x.a", "../../../../../../etc/passwd").unwrap_err().contains("points outside"));
        assert!(target("lib/x.a", &format!("{root}-other/x")).unwrap_err().contains("points outside"));
    }

    #[test]
    fn a_guest_tree_is_copied_with_its_modes_and_links() {
        let tree = Tree::default()
            .with("/sdk/lib", S_IFDIR | 0o755, "")
            .with("/sdk/lib/libc.a", S_IFREG | 0o640, "archive bytes")
            .with("/sdk/lib/empty", S_IFREG | 0o600, "")
            .with("/sdk/lib/libm.a", S_IFLNK | 0o777, "/sdk/lib/libc.a")
            .with("/sdk/lib/null", 0o020666, "");
        let work = private_directory().unwrap();
        assert_eq!(copy_guest_tree(&tree, "/sdk", &work.join("copy"), |_| true).unwrap(), ["lib"]);
        let lib = work.join("copy/lib");
        assert_eq!(fs::read(lib.join("libm.a")).unwrap(), b"archive bytes");
        assert_eq!(fs::read_link(lib.join("libm.a")).unwrap(), Path::new("libc.a"));
        assert_eq!(fs::metadata(lib.join("libc.a")).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read(lib.join("empty")).unwrap(), b"");
        assert!(!lib.join("null").exists());
        assert!(copy_guest_tree(&tree, "/none", &work.join("none"), |_| true).unwrap_err().contains("no SDK at /none"));
        fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn only_the_sysroots_own_libraries_are_copied() {
        let tree = Tree::default()
            .with("/usr/lib/libc.a", S_IFREG | 0o644, "archive")
            .with("/usr/lib/pkgconfig", S_IFDIR | 0o755, "")
            .with("/usr/lib/pkgconfig/zlib.pc", S_IFREG | 0o644, "Name: zlib")
            .with("/usr/lib/perl5", S_IFDIR | 0o755, "")
            .with("/usr/lib/perl5/pkgconfig", S_IFDIR | 0o755, "");
        let work = private_directory().unwrap();
        let mut names = copy_guest_tree(&tree, "/usr/lib", &work.join("lib"), is_sysroot_library).unwrap();
        names.sort();
        assert_eq!(names, ["libc.a", "pkgconfig"]);
        assert_eq!(fs::read(work.join("lib/pkgconfig/zlib.pc")).unwrap(), b"Name: zlib");
        assert!(!work.join("lib/perl5").exists());
        fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn a_program_is_named_by_its_resolved_path() {
        let tree = Tree::default()
            .with("/usr", S_IFDIR | 0o755, "")
            .with("/usr/bin", S_IFDIR | 0o755, "")
            .with("/usr/bin/cc", S_IFLNK | 0o777, "../lib/driver")
            .with("/usr/bin/loop", S_IFLNK | 0o777, "loop")
            .with("/usr/lib", S_IFLNK | 0o777, "/opt")
            .with("/opt", S_IFDIR | 0o755, "")
            .with("/opt/driver", S_IFREG | 0o755, "x");
        assert_eq!(resolve_guest_path(&tree, "/usr/bin/cc").unwrap().as_deref(), Some("/opt/driver"));
        assert_eq!(resolve_guest_path(&tree, "/usr/bin/c++").unwrap(), None);
        assert_eq!(resolve_guest_path(&tree, "/usr/bin/loop").unwrap(), None);
    }

    #[test]
    fn the_host_may_name_programs_or_take_them_all() {
        let config = |fields: &[(&str, &str)]| parse_config(&encode_fields(fields.iter().copied()));
        assert_eq!(config(&[]).unwrap().programs.len(), SERVICE_PROGRAMS.len());
        assert_eq!(config(&[("program", "/usr/bin/cc")]).unwrap().programs, ["/usr/bin/cc"]);
        assert!(config(&[("program", "/bin/sh")]).err().unwrap().contains("delegable SDK tool"));
        assert!(config(&[("program", "usr/bin/cc")]).err().unwrap().contains("absolute guest path"));
        assert!(config(&[("other", "x")]).is_err());
    }
}
