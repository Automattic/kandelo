//! The guest half of SDK tool delegation: ask the host to run this SDK tool
//! natively, and if it agrees, be the guest process the native tool runs as.
//!
//! The process asking is an ordinary guest process and stays one: it keeps
//! its pid, its parent waits for it, its descriptors are the ones it was
//! given. It writes what the native tool prints to its own standard output
//! and error, reads its standard input for the tool only when the tool reads
//! standard input (so it never consumes input meant for a later program),
//! forwards the terminating signals it receives, and ends the way the tool
//! ended: the same exit status, or death by the same signal. When one of its
//! output streams is closed (a pipe whose reader exited), it tells the
//! supervisor, which closes the tool's end too, so the tool meets the closed
//! pipe as the guest tool would. When its standard error is a terminal, it
//! says so, with the window size, and the tool writes to a terminal too.
//!
//! Without a delegation service (the browser host, or a Node host that did
//! not enable it) the connect is refused at once and the tool runs here.

use super::{
    MAX_FRAME_PAYLOAD, SERVICE_ADDRESS, SERVICE_PORT, encode_fields, encode_frame, frame,
    guest_signal_number,
};
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::atomic::{AtomicI32, Ordering};

const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SIG_UNBLOCK: i32 = 1;
const POLLIN: i16 = 1;
const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const O_NONBLOCK: i32 = 0o4000;
/// musl's `ioctl` takes an `int` request (`<sys/ioctl.h>`); declaring it
/// otherwise is a different wasm function type, which traps when called.
const TIOCGWINSZ: i32 = 0x5413;
const RLIMIT_CPU: i32 = 0;
const RLIMIT_FSIZE: i32 = 1;

/// Signals forwarded to the native tool: those a build system or a user
/// sends to stop or poke a compiler. A signal the process inherited as
/// ignored stays ignored, as it would for the guest tool.
const FORWARDED: &[i32] = &[1, 2, 3, 10, 12, 15];

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[repr(C)]
struct RLimit {
    cur: u64,
    max: u64,
}

#[repr(C)]
#[derive(Default)]
struct WinSize {
    rows: u16,
    cols: u16,
    xpixel: u16,
    ypixel: u16,
}

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn raise(signum: i32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
    fn umask(mask: u32) -> u32;
    fn getrlimit(resource: i32, limit: *mut RLimit) -> i32;
    fn sigemptyset(set: *mut u8) -> i32;
    fn sigaddset(set: *mut u8, signum: i32) -> i32;
    fn sigprocmask(how: i32, set: *const u8, old: *mut u8) -> i32;
    fn pipe(fds: *mut i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    fn read(fd: i32, buf: *mut u8, count: usize) -> isize;
    fn isatty(fd: i32) -> i32;
    fn ioctl(fd: i32, request: i32, ...) -> i32;
}

/// The write end of the pipe the signal handler reports signals on, one
/// byte per signal. The main loop polls the read end with the connection, so
/// a signal arriving at any moment wakes it; there is no window between
/// checking for signals and waiting in which one could be missed.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(signum: i32) {
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    let byte = signum as u8;
    // SAFETY: write is async-signal-safe. The pipe does not block: when it
    // is full, signals already wait to be forwarded and this one is dropped,
    // as a pending signal of the same number would be.
    unsafe { write(fd, &byte, 1) };
}

/// Set up the signal pipe and handlers; the pipe's read end.
fn install_forwarding() -> Option<i32> {
    let mut fds = [0i32; 2];
    // SAFETY: `fds` has room for both descriptors; the flag calls touch none
    // of this process's memory.
    unsafe {
        if pipe(fds.as_mut_ptr()) != 0 {
            return None;
        }
        for fd in fds {
            fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
        }
    }
    SIGNAL_PIPE.store(fds[1], Ordering::SeqCst);
    set_forwarding(on_signal as extern "C" fn(i32) as usize);
    Some(fds[0])
}

/// Give each forwarded signal this action, unless the process ignores it.
fn set_forwarding(action: usize) {
    for &signum in FORWARDED {
        // SAFETY: plain disposition changes; `on_signal` only touches an atomic.
        unsafe {
            let previous = signal(signum, SIG_IGN);
            if previous != SIG_IGN {
                signal(signum, action);
            }
        }
    }
}

/// The window size of descriptor `fd`, when it is a terminal.
fn terminal_size(fd: i32) -> Option<String> {
    let mut size = WinSize::default();
    // SAFETY: isatty reads nothing of ours; `size` is a valid winsize for
    // the ioctl to fill.
    unsafe {
        if isatty(fd) != 1 {
            return None;
        }
        ioctl(fd, TIOCGWINSZ, &mut size as *mut WinSize);
    }
    Some(format!("{} {}", size.rows, size.cols))
}

/// Die of `signum` as the native tool did, so `wait` reports the signal.
fn die_by_signal(signum: i32) -> ! {
    // SAFETY: restoring the default action and unblocking the signal so that
    // raising it ends the process.
    unsafe {
        signal(signum, SIG_DFL);
        let mut set = [0u8; 128];
        sigemptyset(set.as_mut_ptr());
        sigaddset(set.as_mut_ptr(), signum);
        sigprocmask(SIG_UNBLOCK, set.as_ptr(), std::ptr::null_mut());
        raise(signum);
    }
    std::process::exit(128 + signum)
}

fn limit(resource: i32) -> String {
    let mut value = RLimit { cur: u64::MAX, max: u64::MAX };
    // SAFETY: `value` is a valid rlimit for the call to fill.
    unsafe { getrlimit(resource, &mut value) };
    let text = |v: u64| if v == u64::MAX { "inf".to_string() } else { v.to_string() };
    format!("{} {}", text(value.cur), text(value.max))
}

fn request(name: &str, args: &[String], more: &[(&str, &str)]) -> Option<Vec<u8>> {
    let cwd = std::env::current_dir().ok()?.into_os_string().into_string().ok()?;
    let program = std::fs::read_link("/proc/self/exe").ok()?.into_os_string().into_string().ok()?;
    let mut env = Vec::new();
    for (key, value) in std::env::vars_os() {
        // A variable that is not text cannot be carried; run here instead.
        env.push(format!("{}={}", key.into_string().ok()?, value.into_string().ok()?));
    }
    // SAFETY: umask has no memory effects; the old mask is restored at once.
    let mask = unsafe {
        let mask = umask(0o022);
        umask(mask);
        mask
    };
    let umask_text = mask.to_string();
    let (cpu, fsize) = (limit(RLIMIT_CPU), limit(RLIMIT_FSIZE));
    let terminals = [terminal_size(0), terminal_size(1), terminal_size(2)];
    let mut fields: Vec<(&str, &str)> = vec![
        ("version", super::PROTOCOL_VERSION),
        ("name", name),
        ("program", &program),
        ("cwd", &cwd),
        ("umask", &umask_text),
        ("rlimit-cpu", &cpu),
        ("rlimit-fsize", &fsize),
    ];
    for (key, size) in ["stdin-terminal", "stdout-terminal", "stderr-terminal"].into_iter().zip(&terminals) {
        if let Some(size) = size {
            fields.push((key, size));
        }
    }
    // The local directories this driver searches without being asked
    // (`toolchain::LocalDirs`) that hold files: the supervisor delegates
    // only when the native tool can search them too.
    if super::Tool::from_driver_name(name).is_some_and(|tool| matches!(tool, super::Tool::Cc | super::Tool::Cxx)) {
        for dir in [crate::toolchain::GUEST_LOCAL_INCLUDE_DIR, crate::toolchain::GUEST_LOCAL_LIB_DIR] {
            if std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some()) {
                fields.push(("searched-dir", dir));
            }
        }
    }
    fields.extend(more);
    fields.extend(args.iter().map(|arg| ("arg", arg.as_str())));
    fields.extend(env.iter().map(|entry| ("env", entry.as_str())));
    if fields.iter().any(|(_, value)| value.contains('\0')) {
        return None;
    }
    Some(encode_fields(fields))
}

struct Frames {
    buffer: Vec<u8>,
}

impl Frames {
    /// The next complete frame, if one has arrived. A frame longer than the
    /// protocol allows is returned with an unknown type, which ends the run.
    fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        if self.buffer.len() < 5 {
            return None;
        }
        let length = u32::from_le_bytes(self.buffer[1..5].try_into().unwrap()) as usize;
        if length > MAX_FRAME_PAYLOAD {
            return Some((0, Vec::new()));
        }
        if self.buffer.len() < 5 + length {
            return None;
        }
        let kind = self.buffer[0];
        let payload = self.buffer[5..5 + length].to_vec();
        self.buffer.drain(..5 + length);
        Some((kind, payload))
    }
}

fn read_some(stream: &mut TcpStream, frames: &mut Frames) -> std::io::Result<usize> {
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(n) => {
                frames.buffer.extend_from_slice(&chunk[..n]);
                return Ok(n);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn raw_fd(fd: i32) -> ManuallyDrop<std::fs::File> {
    // SAFETY: borrows a standard descriptor without taking ownership; the
    // ManuallyDrop never closes it.
    ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// A native tool this process stands for.
pub struct Session {
    name: String,
    stream: TcpStream,
    frames: Frames,
    signals: Option<i32>,
    reading_stdin: bool,
    /// Whether standard output and error can still be written.
    open: [bool; 2],
}

/// What a native tool needs its guest process for.
pub enum Event {
    /// It ended, and this process is to exit with this status.
    Exit(i32),
    /// Bytes of the native rustc's stream to the guest (`super::rustc`).
    Request(Vec<u8>),
}

/// Ask the host to run this tool natively. `None`: run it here, as before.
/// Otherwise the process ends here with the native tool's status, and this
/// returns that exit status for the caller to exit with.
pub fn run(name: &str, args: &[String]) -> Option<i32> {
    let mut session = Session::start(name, args, &[])?;
    match session.next() {
        Event::Exit(status) => Some(status),
        Event::Request(_) => Some(session.malformed()),
    }
}

impl Session {
    /// Ask the host to run this tool natively. `None`: run it here. `more`
    /// are fields of the request only some tools have.
    pub fn start(name: &str, args: &[String], more: &[(&str, &str)]) -> Option<Session> {
        let address = SocketAddrV4::new(Ipv4Addr::from(SERVICE_ADDRESS), SERVICE_PORT);
        let open = request(name, args, more)?;
        let mut stream = TcpStream::connect(address).ok()?;
        stream.write_all(&encode_frame(frame::OPEN, &open)).ok()?;

        let mut frames = Frames { buffer: Vec::new() };
        let accepted = loop {
            if let Some((kind, payload)) = frames.next() {
                break match kind {
                    frame::ACCEPT => payload,
                    // The host records why; the guest only runs the tool here.
                    _ => return None,
                };
            }
            match read_some(&mut stream, &mut frames) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
        };
        let reading_stdin = super::decode_fields(&accepted)
            .ok()?
            .iter()
            .any(|(key, value)| key == "stdin" && value == "consume");

        // From here on this process is the native tool's guest process.
        let signals = install_forwarding();
        Some(Session { name: name.into(), stream, frames, signals, reading_stdin, open: [true, true] })
    }

    /// Send bytes of the guest's half of the native rustc's stream.
    pub fn answer(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        bytes.chunks(MAX_FRAME_PAYLOAD).try_for_each(|part| self.stream.write_all(&encode_frame(frame::ANSWER, part)))
    }

    fn complain(&self, problem: &str) -> i32 {
        let _ = raw_fd(2).write_all(format!("{}: {problem}\n", self.name).as_bytes());
        1
    }

    fn malformed(&self) -> i32 {
        self.complain("malformed reply from the native SDK tool")
    }

    /// Relay the tool's streams and this process's signals until the tool
    /// needs more of this process.
    pub fn next(&mut self) -> Event {
        loop {
            while let Some((kind, payload)) = self.frames.next() {
                match kind {
                    frame::STDOUT | frame::STDERR => {
                        let fd = if kind == frame::STDOUT { 1 } else { 2 };
                        let open = &mut self.open[fd as usize - 1];
                        if *open && raw_fd(fd).write_all(&payload).is_err() {
                            // The stream's reader is gone. The tool learns it
                            // when it next writes, as the guest tool would.
                            *open = false;
                            let _ = self.stream.write_all(&encode_frame(frame::CLOSED, &[fd as u8]));
                        }
                    }
                    frame::EXIT if payload.len() == 5 => {
                        let value = u32::from_le_bytes(payload[1..5].try_into().unwrap());
                        if payload[0] == 1 {
                            die_by_signal(value as i32);
                        }
                        return Event::Exit(value as i32);
                    }
                    frame::REQUEST => return Event::Request(payload),
                    _ => return Event::Exit(self.malformed()),
                }
            }
            let mut fds = [
                PollFd { fd: self.stream.as_raw_fd(), events: POLLIN, revents: 0 },
                PollFd { fd: self.signals.unwrap_or(-1), events: POLLIN, revents: 0 },
                PollFd { fd: if self.reading_stdin { 0 } else { -1 }, events: POLLIN, revents: 0 },
            ];
            // SAFETY: `fds` holds three entries; poll ignores negative ones.
            let ready = unsafe { poll(fds.as_mut_ptr(), 3, -1) };
            if ready < 0 {
                continue; // EINTR: the handler has written to the signal pipe.
            }
            if fds[1].revents != 0 {
                let mut received = [0u8; 64];
                // SAFETY: reads into `received`; the pipe does not block.
                let n = unsafe { read(fds[1].fd, received.as_mut_ptr(), received.len()) };
                for &signum in &received[..n.max(0) as usize] {
                    if guest_signal_number_known(signum as i32) {
                        let _ = self.stream.write_all(&encode_frame(frame::SIGNAL, &(signum as u32).to_le_bytes()));
                    }
                }
            }
            if fds[0].revents != 0 {
                match read_some(&mut self.stream, &mut self.frames) {
                    Ok(0) | Err(_) => {
                        return Event::Exit(self.complain("the native SDK tool ended without reporting a status"));
                    }
                    Ok(_) => {}
                }
            }
            if self.reading_stdin && fds[2].revents != 0 {
                let mut chunk = [0u8; 64 * 1024];
                match raw_fd(0).read(&mut chunk) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Ok(0) | Err(_) => {
                        self.reading_stdin = false;
                        let _ = self.stream.write_all(&encode_frame(frame::STDIN_EOF, &[]));
                    }
                    Ok(n) => {
                        let _ = self.stream.write_all(&encode_frame(frame::STDIN, &chunk[..n]));
                    }
                }
            }
        }
    }

    /// Run `work`, during which this process waits for another program. The
    /// signals a build sends end this process then, as they end a guest
    /// rustc that waits for its linker; the host sees its connection end and
    /// stops the native tool.
    pub fn without_forwarding<T>(&mut self, work: impl FnOnce() -> T) -> T {
        set_forwarding(SIG_DFL);
        let done = work();
        set_forwarding(on_signal as extern "C" fn(i32) as usize);
        done
    }
}

fn guest_signal_number_known(signum: i32) -> bool {
    super::guest_signal_name(signum as u32).and_then(guest_signal_number).is_some()
}
