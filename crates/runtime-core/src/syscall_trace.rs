//! The kernel's record of the syscalls processes make.
//!
//! Every syscall a task makes is noted here, whichever path ran it: the
//! kernel Worker's channel dispatch (the host passes the arguments as the
//! program wrote them) and the in-thread kernel's direct entry (feature
//! `direct-entry`). Notes are kept in two bounded places:
//!
//! - a per-process history of the last [`HISTORY_LEN`] calls, for failure
//!   reports, kept until the host says that process's registration is gone
//!   ([`forget_process`]). It holds only the raw call (thread, number,
//!   arguments) so noting costs no clock read, allocation or guest-memory
//!   read on the syscall path; [`history`] decodes it when a report asks, so
//!   a string or buffer argument shows what guest memory holds then;
//! - a live trace ring of up to [`RING_LEN`] calls, kept only while a
//!   the computer's owner wants it (`computer_request_wire::KIND_TRACE_SYSCALLS`).
//!   These are
//!   timestamped and decoded at the call, while guest memory holds what the
//!   call saw.
//!
//! The names are the ones `dump-abi` projects into the host
//! ([`syscall_log_name`]).

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};

use wasm_posix_shared::abi::{extended_syscalls, host_intercepted};
use wasm_posix_shared::{Errno, Syscall};

use crate::process::HostIO;

/// The pointer widths (4, 8) of programs whose calls the host prints.
static LOGGED: AtomicU32 = AtomicU32::new(0);

/// Have the calls of programs with these pointer widths printed: `4 | 8` for all.
pub fn log_calls(widths: u32) {
    LOGGED.store(widths, Ordering::Relaxed);
}

/// Whether the calls of a program with this pointer width are printed.
pub fn logs_calls_of(pointer_width: u8) -> bool {
    LOGGED.load(Ordering::Relaxed) & u32::from(pointer_width) != 0
}

/// Calls kept per process for failure reports.
pub const HISTORY_LEN: usize = 30;
/// Calls the live trace keeps before dropping the oldest, so a subscriber
/// that stops draining cannot grow kernel memory without bound.
pub const RING_LEN: usize = 4096;
/// A call in the answer to the computer's owner, without its text.
const RECORD_BYTES: usize = 8 + 2 * 4 + 6 * 8 + 4;
/// Longest string argument decoded, as the host did before.
const CSTRING_MAX: usize = 256;
/// Longest `write` buffer previewed.
const PREVIEW_MAX: usize = 160;
/// `poll` entries decoded.
const POLL_FDS_MAX: usize = 8;

/// One noted syscall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `CLOCK_MONOTONIC` time of the call, in nanoseconds.
    pub t_ns: u64,
    pub pid: u32,
    pub tid: u32,
    pub nr: u32,
    /// The arguments as the program passed them.
    pub args: [i64; 6],
    /// The decoded call, as in `[pid:ttid] open("/etc/passwd", 0x0, 0o0)`.
    pub text: String,
}

/// One call as the history keeps it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Call {
    pub tid: u32,
    pub nr: u32,
    pub args: [i64; 6],
}

/// A process's last [`HISTORY_LEN`] calls, in a fixed ring.
struct History {
    calls: [Call; HISTORY_LEN],
    next: usize,
    len: usize,
}

impl History {
    fn push(&mut self, call: Call) {
        self.calls[self.next] = call;
        self.next = (self.next + 1) % HISTORY_LEN;
        self.len = (self.len + 1).min(HISTORY_LEN);
    }

    fn oldest_first(&self) -> impl Iterator<Item = Call> + '_ {
        let start = (self.next + HISTORY_LEN - self.len) % HISTORY_LEN;
        (0..self.len).map(move |i| self.calls[(start + i) % HISTORY_LEN])
    }
}

/// The trace and the per-process histories.
pub struct SyscallTrace {
    enabled: bool,
    ring: VecDeque<Entry>,
    history: BTreeMap<u32, alloc::boxed::Box<History>>,
}

impl Default for SyscallTrace {
    fn default() -> Self {
        Self::new()
    }
}

impl SyscallTrace {
    pub const fn new() -> Self {
        Self { enabled: false, ring: VecDeque::new(), history: BTreeMap::new() }
    }

    /// Add a call to `pid`'s history.
    pub fn remember(&mut self, pid: u32, call: Call) {
        self.history
            .entry(pid)
            .or_insert_with(|| alloc::boxed::Box::new(History { calls: [Call::default(); HISTORY_LEN], next: 0, len: 0 }))
            .push(call);
    }

    /// Add a decoded call to the live trace, if it is on.
    pub fn record(&mut self, entry: Entry) {
        if self.enabled {
            if self.ring.len() == RING_LEN {
                self.ring.pop_front();
            }
            self.ring.push_back(entry);
        }
    }

    /// Turn the live trace on or off; turning it off drops what it held.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.ring.clear();
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// `pid`'s recent calls, oldest first.
    pub fn history_calls(&self, pid: u32) -> alloc::vec::Vec<Call> {
        self.history.get(&pid).map_or_else(alloc::vec::Vec::new, |h| h.oldest_first().collect())
    }

    /// The host retired `pid`'s registration: drop its history.
    pub fn forget_process(&mut self, pid: u32) {
        self.history.remove(&pid);
    }

    /// Move the oldest calls to `out`, as many as it has room for, in the form
    /// of `computer_request_wire::KIND_TRACE_SYSCALLS`. Returns how many bytes.
    pub fn take(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        let mut used = 0;
        while let Some(entry) = self.ring.front() {
            let text = entry.text.as_bytes();
            let end = used + RECORD_BYTES + text.len();
            let Some(record) = out.get_mut(used..end) else {
                if used == 0 {
                    return Err(Errno::EOVERFLOW);
                }
                break;
            };
            let numbers = [entry.pid, entry.nr].into_iter().flat_map(u32::to_le_bytes);
            let args = entry.args.into_iter().flat_map(i64::to_le_bytes);
            let length = (text.len() as u32).to_le_bytes();
            let bytes = entry.t_ns.to_le_bytes().into_iter().chain(numbers).chain(args).chain(length);
            for (place, byte) in record.iter_mut().zip(bytes.chain(text.iter().copied())) {
                *place = byte;
            }
            used = end;
            self.ring.pop_front();
        }
        Ok(used)
    }
}

struct TraceGlobal(UnsafeCell<SyscallTrace>);
// SAFETY: the kernel serializes every entry (the kernel lock with the
// in-thread kernel, the kernel Worker's single thread otherwise), and no
// reference escapes `with`.
unsafe impl Sync for TraceGlobal {}

#[cfg(not(test))]
static TRACE: TraceGlobal = TraceGlobal(UnsafeCell::new(SyscallTrace::new()));

#[cfg(test)]
std::thread_local! {
    static TEST_TRACE: core::cell::RefCell<SyscallTrace> = core::cell::RefCell::new(SyscallTrace::new());
}

pub fn with<R>(f: impl FnOnce(&mut SyscallTrace) -> R) -> R {
    #[cfg(test)]
    {
        TEST_TRACE.with(|t| f(&mut t.borrow_mut()))
    }
    #[cfg(not(test))]
    {
        // SAFETY: see `TraceGlobal`.
        f(unsafe { &mut *TRACE.0.get() })
    }
}

/// Note one syscall of `pid`/`tid` with the arguments the program passed.
/// It always enters the process's history as a raw call; only while the live
/// trace is on is it also timestamped and decoded, now, while guest memory
/// holds what the call saw.
pub fn note(host: &mut dyn HostIO, pid: u32, tid: u32, nr: u32, args: [i64; 6]) {
    let enabled = with(|trace| {
        trace.remember(pid, Call { tid, nr, args });
        trace.enabled()
    });
    if !enabled {
        return;
    }
    let t_ns = crate::wait_park::now_ns(host).map_or(0, |ns| ns.max(0) as u64);
    let text = describe(host, pid, tid, nr, &args);
    with(|trace| trace.record(Entry { t_ns, pid, tid, nr, args, text }));
}

pub fn set_enabled(enabled: bool) {
    with(|trace| trace.set_enabled(enabled));
}

/// `pid`'s recent calls, oldest first, one indented line each, decoded now:
/// string and buffer arguments show what guest memory holds at this point.
pub fn history(host: &mut dyn HostIO, pid: u32) -> String {
    let calls = with(|trace| trace.history_calls(pid));
    let mut out = String::new();
    for (i, call) in calls.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str("  ");
        out.push_str(&describe(host, pid, call.tid, call.nr, &call.args));
    }
    out
}

/// The last call of thread `tid` of `pid`, as in [`history`].
pub fn last_call(host: &mut dyn HostIO, pid: u32, tid: u32) -> String {
    with(|trace| trace.history_calls(pid)).iter().rev().find(|call| call.tid == tid)
        .map_or_else(String::new, |call| describe(host, pid, tid, call.nr, &call.args))
}

/// The arguments that the program of `proc` started with, as `argv=["ls","-l"]`.
pub fn arguments(proc: &crate::process::Process) -> String {
    let arguments: alloc::vec::Vec<String> =
        proc.argv.iter().map(|argument| format!("{:?}", String::from_utf8_lossy(argument))).collect();
    format!("argv=[{}]", arguments.join(","))
}

pub fn forget_process(pid: u32) {
    with(|trace| trace.forget_process(pid));
}

/// The name a syscall number is logged under: the snake-case form of its
/// `Syscall` or extended-syscall name, with a few Linux spellings, or the
/// host-intercepted call's name.
pub fn syscall_log_name(nr: u32) -> Option<String> {
    let name = match Syscall::from_u32(nr) {
        Some(syscall) => format!("{syscall:?}"),
        None => match extended_syscalls::SYSCALLS.iter().find(|s| s.number == nr) {
            Some(syscall) => syscall.name.to_string(),
            None => return host_intercepted_name(nr).map(ToString::to_string),
        },
    };
    Some(match name.as_str() {
        "Seek" => "lseek".to_string(),
        "GetEnv" => "getenv".to_string(),
        "SetEnv" => "setenv".to_string(),
        "UnsetEnv" => "unsetenv".to_string(),
        "Statfs" => "statfs64".to_string(),
        "Fstatfs" => "fstatfs64".to_string(),
        "Llseek" => "_llseek".to_string(),
        _ => pascal_to_snake_case(&name),
    })
}

/// The calls the host catches before kernel dispatch.
pub fn host_intercepted_name(nr: u32) -> Option<&'static str> {
    Some(match nr {
        host_intercepted::SYS_EXECVE => "execve",
        host_intercepted::SYS_FORK => "fork",
        host_intercepted::SYS_VFORK => "vfork",
        host_intercepted::SYS_SPAWN => "spawn",
        host_intercepted::SYS_EXECVEAT => "execveat",
        _ => return None,
    })
}

fn pascal_to_snake_case(name: &str) -> String {
    let chars: alloc::vec::Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (idx, ch) in chars.iter().copied().enumerate() {
        if ch.is_ascii_uppercase() {
            if idx > 0 {
                let prev = chars[idx - 1];
                let next = chars.get(idx + 1).copied();
                if prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || next.is_some_and(|next| next.is_ascii_lowercase())
                {
                    out.push('_');
                }
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Decode one call the way the host's log did.
pub fn describe(host: &mut dyn HostIO, pid: u32, tid: u32, nr: u32, a: &[i64; 6]) -> String {
    let mut out = String::new();
    let _ = if tid != 0 && tid != pid {
        write!(out, "[{pid}:t{tid}] ")
    } else {
        write!(out, "[{pid}] ")
    };
    let hex = |v: i64| v as u64;
    let flags = |v: i64| v as u32;
    let s = |host: &mut dyn HostIO, ptr: i64| cstring(host, pid, ptr as u64);
    let _ = match nr {
        n if n == Syscall::Open as u32 => {
            let path = s(host, a[0]);
            write!(out, "open(\"{path}\", 0x{:x}, 0o{:o})", flags(a[1]), flags(a[2]))
        }
        n if n == Syscall::Openat as u32 => {
            let path = s(host, a[1]);
            write!(out, "openat({}, \"{path}\", 0x{:x}, 0o{:o})", a[0], flags(a[2]), flags(a[3]))
        }
        n if n == Syscall::Stat as u32 => write!(out, "stat(\"{}\")", s(host, a[0])),
        n if n == Syscall::Lstat as u32 => write!(out, "lstat(\"{}\")", s(host, a[0])),
        n if n == Syscall::Fstatat as u32 => {
            let path = s(host, a[1]);
            write!(out, "fstatat({}, \"{path}\", 0x{:x})", a[0], flags(a[3]))
        }
        n if n == Syscall::Access as u32 => write!(out, "access(\"{}\", {})", s(host, a[0]), a[1]),
        n if n == Syscall::Faccessat as u32 => {
            let path = s(host, a[1]);
            write!(out, "faccessat({}, \"{path}\", {})", a[0], a[2])
        }
        n if n == Syscall::Chdir as u32 => write!(out, "chdir(\"{}\")", s(host, a[0])),
        n if n == Syscall::Opendir as u32 => write!(out, "opendir(\"{}\")", s(host, a[0])),
        n if n == Syscall::Readlink as u32 => write!(out, "readlink(\"{}\", {})", s(host, a[0]), a[2]),
        n if n == Syscall::Readlinkat as u32 => {
            let path = s(host, a[1]);
            write!(out, "readlinkat({}, \"{path}\", {})", a[0], a[3])
        }
        n if n == Syscall::Realpath as u32 => write!(out, "realpath(\"{}\")", s(host, a[0])),
        n if n == Syscall::Read as u32 => write!(out, "read({}, {})", a[0], a[2]),
        n if n == Syscall::Write as u32 => {
            let preview = preview(host, pid, a[1] as u64, a[2]);
            write!(out, "write({}, {}, {preview})", a[0], a[2])
        }
        n if n == Syscall::Close as u32 => write!(out, "close({})", a[0]),
        n if n == Syscall::Fstat as u32 => write!(out, "fstat({})", a[0]),
        n if n == Syscall::Fcntl as u32 => write!(out, "fcntl({}, {}, {})", a[0], a[1], a[2]),
        n if n == Syscall::Mmap as u32 => write!(
            out,
            "mmap(0x{:x}, {}, {}, 0x{:x}, {}, {})",
            hex(a[0]),
            a[1],
            a[2],
            flags(a[3]),
            a[4],
            a[5]
        ),
        n if n == Syscall::Pread as u32 => {
            write!(out, "pread({}, 0x{:x}, {}, {})", a[0], hex(a[1]), a[2], a[3])
        }
        n if n == Syscall::Pwrite as u32 => {
            write!(out, "pwrite({}, 0x{:x}, {}, {})", a[0], hex(a[1]), a[2], a[3])
        }
        n if n == Syscall::Ftruncate as u32 => write!(out, "ftruncate({}, {})", a[0], a[1]),
        n if n == Syscall::Truncate as u32 => write!(out, "truncate(0x{:x}, {})", hex(a[0]), a[1]),
        extended_syscalls::SYS_FALLOCATE => {
            write!(out, "fallocate({}, {}, {}, {})", a[0], a[1], a[2], a[3])
        }
        n if n == Syscall::Munmap as u32 => write!(out, "munmap(0x{:x}, {})", hex(a[0]), a[1]),
        n if n == Syscall::Brk as u32 => write!(out, "brk(0x{:x})", hex(a[0])),
        host_intercepted::SYS_EXECVE => write!(out, "execve(\"{}\")", s(host, a[0])),
        host_intercepted::SYS_FORK => write!(out, "fork()"),
        host_intercepted::SYS_VFORK => write!(out, "vfork()"),
        extended_syscalls::SYS_CLONE => write!(out, "clone(0x{:x})", flags(a[0])),
        n if n == Syscall::Exit as u32 => write!(out, "exit({})", a[0]),
        n if n == Syscall::Poll as u32 => {
            let fds = poll_fds(host, pid, a[0] as u64, a[1]);
            write!(out, "poll({}, {}, [{fds}])", a[1], a[2])
        }
        n if n == Syscall::Ioctl as u32 => write!(out, "ioctl({}, 0x{:x})", a[0], flags(a[1])),
        _ => {
            let name = syscall_log_name(nr).unwrap_or_else(|| format!("syscall_{nr}"));
            write!(out, "{name}({}, {}, {})", a[0], a[1], a[2])
        }
    };
    out
}

/// A NUL-terminated string at guest `ptr`, up to [`CSTRING_MAX`] bytes.
fn cstring(host: &mut dyn HostIO, pid: u32, ptr: u64) -> String {
    if ptr == 0 {
        return "(null)".to_string();
    }
    let mut bytes = alloc::vec::Vec::new();
    let mut chunk = [0u8; 32];
    while bytes.len() < CSTRING_MAX {
        let want = chunk.len().min(CSTRING_MAX - bytes.len());
        let at = ptr + bytes.len() as u64;
        if host.proc_read_bytes(pid as i32, at, &mut chunk[..want]) < 0 {
            // Near the end of guest memory a whole chunk may not exist:
            // continue a byte at a time until it fails.
            let mut byte = [0u8; 1];
            if host.proc_read_bytes(pid as i32, at, &mut byte) < 0 {
                if bytes.is_empty() {
                    return "<unreadable>".to_string();
                }
                break;
            }
            if byte[0] == 0 {
                break;
            }
            bytes.push(byte[0]);
            continue;
        }
        match chunk[..want].iter().position(|&b| b == 0) {
            Some(end) => {
                bytes.extend_from_slice(&chunk[..end]);
                break;
            }
            None => bytes.extend_from_slice(&chunk[..want]),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A quoted, escaped preview of up to [`PREVIEW_MAX`] bytes at guest `ptr`.
fn preview(host: &mut dyn HostIO, pid: u32, ptr: u64, len: i64) -> String {
    if ptr == 0 || len <= 0 {
        return "\"\"".to_string();
    }
    let mut buf = alloc::vec![0u8; (len as usize).min(PREVIEW_MAX)];
    if host.proc_read_bytes(pid as i32, ptr, &mut buf) < 0 {
        return "\"<unreadable>\"".to_string();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Up to [`POLL_FDS_MAX`] `struct pollfd` entries at guest `ptr`.
fn poll_fds(host: &mut dyn HostIO, pid: u32, ptr: u64, nfds: i64) -> String {
    if ptr == 0 || nfds <= 0 {
        return String::new();
    }
    let size = core::mem::size_of::<wasm_posix_shared::WasmPollFd>();
    let shown = (nfds as usize).min(POLL_FDS_MAX);
    let mut out = String::new();
    for i in 0..shown {
        let mut raw = [0u8; 8];
        if host.proc_read_bytes(pid as i32, ptr + (i * size) as u64, &mut raw[..size]) < 0 {
            break;
        }
        let fd = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let events = u16::from_le_bytes([raw[4], raw[5]]);
        let revents = u16::from_le_bytes([raw[6], raw[7]]);
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{fd:{fd},events:0x{events:x},revents:0x{revents:x}}}");
    }
    if nfds as usize > shown {
        out.push_str(",...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscalls::tests::MockHostIO;

    fn host_with(at: usize, bytes: &[u8]) -> MockHostIO {
        let mut host = MockHostIO::new();
        host.proc_memory[at..at + bytes.len()].copy_from_slice(bytes);
        host
    }

    #[test]
    fn decodes_calls_from_guest_memory_as_the_host_log_did() {
        let mut host = host_with(0x100, b"/etc/passwd\0");
        let open = describe(&mut host, 7, 7, Syscall::Open as u32, &[0x100, 0x241, 0o644, 0, 0, 0]);
        assert_eq!(open, "[7] open(\"/etc/passwd\", 0x241, 0o644)");
        let other_thread = describe(&mut host, 7, 9, Syscall::Close as u32, &[3, 0, 0, 0, 0, 0]);
        assert_eq!(other_thread, "[7:t9] close(3)");
        let null = describe(&mut host, 7, 7, Syscall::Stat as u32, &[0; 6]);
        assert_eq!(null, "[7] stat(\"(null)\")");
        let unreadable = describe(&mut host, 7, 7, Syscall::Chdir as u32, &[1 << 40, 0, 0, 0, 0, 0]);
        assert_eq!(unreadable, "[7] chdir(\"<unreadable>\")");
    }

    #[test]
    fn previews_writes_escaped_and_bounded() {
        let mut host = host_with(0x200, b"hi \"you\"\n\x01");
        let write = describe(&mut host, 1, 1, Syscall::Write as u32, &[1, 0x200, 10, 0, 0, 0]);
        assert_eq!(write, "[1] write(1, 10, \"hi \\\"you\\\"\\n\\u0001\")");
        let long = describe(&mut host, 1, 1, Syscall::Write as u32, &[1, 0x1000, 4096, 0, 0, 0]);
        // 160 zero bytes, each escaped.
        assert_eq!(long.matches("\\u0000").count(), PREVIEW_MAX);
    }

    #[test]
    fn decodes_poll_entries() {
        let mut fds = alloc::vec::Vec::new();
        for (fd, events) in [(3i32, 1u16), (4, 4)] {
            fds.extend_from_slice(&fd.to_le_bytes());
            fds.extend_from_slice(&events.to_le_bytes());
            fds.extend_from_slice(&0u16.to_le_bytes());
        }
        let mut host = host_with(0x300, &fds);
        let poll = describe(&mut host, 2, 2, Syscall::Poll as u32, &[0x300, 2, -1, 0, 0, 0]);
        assert_eq!(poll, "[2] poll(2, -1, [{fd:3,events:0x1,revents:0x0},{fd:4,events:0x4,revents:0x0}])");
    }

    #[test]
    fn names_follow_the_abi_spelling() {
        assert_eq!(syscall_log_name(Syscall::Seek as u32).as_deref(), Some("lseek"));
        assert_eq!(syscall_log_name(Syscall::ClockGettime as u32).as_deref(), Some("clock_gettime"));
        assert_eq!(syscall_log_name(extended_syscalls::SYS_LLSEEK).as_deref(), Some("_llseek"));
        assert_eq!(syscall_log_name(host_intercepted::SYS_FORK).as_deref(), Some("fork"));
        assert_eq!(syscall_log_name(999_999), None);
        let mut host = MockHostIO::new();
        let fallback = describe(&mut host, 1, 1, Syscall::Getpid as u32, &[0; 6]);
        assert_eq!(fallback, "[1] getpid(0, 0, 0)");
    }

    fn entry(pid: u32, nr: u32, text: &str) -> Entry {
        Entry { t_ns: 5, pid, tid: pid, nr, args: [1, -2, 3, 0, 0, 0], text: text.to_string() }
    }

    #[test]
    fn keeps_the_last_calls_per_process_until_forgotten() {
        let close = Syscall::Close as u32;
        for fd in 0..35 {
            with(|trace| trace.remember(4, Call { tid: 4, nr: close, args: [fd, 0, 0, 0, 0, 0] }));
        }
        with(|trace| trace.remember(5, Call { tid: 6, nr: close, args: [9, 0, 0, 0, 0, 0] }));
        let mut host = MockHostIO::new();
        let history = history(&mut host, 4);
        let lines: alloc::vec::Vec<&str> = history.lines().collect();
        assert_eq!(lines.len(), HISTORY_LEN);
        assert_eq!(lines[0], "  [4] close(5)");
        assert_eq!(lines[HISTORY_LEN - 1], "  [4] close(34)");
        forget_process(4);
        assert_eq!(super::history(&mut host, 4), "");
        assert_eq!(super::history(&mut host, 5), "  [5:t6] close(9)");
    }

    #[test]
    fn arguments_are_told_apart() {
        let mut proc = crate::process::Process::new(3);
        proc.argv = crate::process::ProcessStrings::copy_from(&[&b"a b"[..], b"", b"\"\xff"]).unwrap();
        assert_eq!(arguments(&proc), "argv=[\"a b\",\"\",\"\\\"\u{fffd}\"]");
    }

    #[test]
    fn history_decodes_guest_memory_when_read() {
        let mut host = host_with(0x100, b"/tmp/a\0");
        note(&mut host, 3, 3, Syscall::Open as u32, [0x100, 0, 0, 0, 0, 0]);
        host.proc_memory[0x100..0x107].copy_from_slice(b"/tmp/b\0");
        assert_eq!(history(&mut host, 3), "  [3] open(\"/tmp/b\", 0x0, 0o0)");
        forget_process(3);
    }

    #[test]
    fn noting_reads_no_clock_or_memory_while_the_live_trace_is_off() {
        let mut host = host_with(0x100, b"/tmp/a\0");
        let before = host.clock_gettime_calls;
        note(&mut host, 8, 8, Syscall::Open as u32, [0x100, 0, 0, 0, 0, 0]);
        assert_eq!(host.clock_gettime_calls, before);
        set_enabled(true);
        note(&mut host, 8, 8, Syscall::Open as u32, [0x100, 0, 0, 0, 0, 0]);
        assert_eq!(host.clock_gettime_calls, before + 1);
        let mut out = [0u8; 1024];
        let count = with(|trace| trace.take(&mut out)).unwrap();
        assert_eq!(&out[RECORD_BYTES..count], b"[8] open(\"/tmp/a\", 0x0, 0o0)");
        set_enabled(false);
        forget_process(8);
    }

    #[test]
    fn the_live_trace_fills_only_while_on_and_drains_whole_records() {
        let mut trace = SyscallTrace::new();
        trace.record(entry(1, 2, "before"));
        assert!(trace.history_calls(1).is_empty(), "the live trace is not the history");
        let mut out = [0u8; 4096];
        assert_eq!(trace.take(&mut out), Ok(0), "off by default");

        trace.set_enabled(true);
        trace.record(entry(1, 2, "close(3)"));
        trace.record(entry(1, 3, "read(0, 10)"));
        // Room for one record only: the second stays queued.
        let first = RECORD_BYTES + "close(3)".len();
        assert_eq!(trace.take(&mut out[..first - 1]), Err(Errno::EOVERFLOW));
        assert_eq!(trace.take(&mut out[..first + 8]), Ok(first));
        assert_eq!(u64::from_le_bytes(out[0..8].try_into().unwrap()), 5);
        assert_eq!(out[8..16], [1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(i64::from_le_bytes(out[24..32].try_into().unwrap()), -2);
        assert_eq!(out[64..68], [8, 0, 0, 0]);
        assert_eq!(&out[RECORD_BYTES..first], b"close(3)");
        assert_eq!(trace.take(&mut out), Ok(RECORD_BYTES + "read(0, 10)".len()));
        assert_eq!(trace.take(&mut out), Ok(0));

        for i in 0..RING_LEN + 10 {
            trace.record(entry(1, i as u32, "x"));
        }
        trace.set_enabled(false);
        assert_eq!(trace.take(&mut out), Ok(0), "turning it off drops the ring");
    }
}
