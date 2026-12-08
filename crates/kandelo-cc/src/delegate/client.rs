//! The guest half of SDK tool delegation: ask the host to run this SDK tool
//! natively, and if it agrees, be the guest process the native tool runs as.
//!
//! The process asking is an ordinary guest process and stays one: it keeps
//! its pid, its parent waits for it, its descriptors are the ones it was
//! given. It writes what the native tool prints to its own standard output
//! and error, reads its standard input for the tool only when the tool reads
//! standard input (so it never consumes input meant for a later program),
//! forwards the terminating signals it receives, and ends the way the tool
//! ended: the same exit status, or death by the same signal.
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
use std::sync::atomic::{AtomicU32, Ordering};

const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SIG_UNBLOCK: i32 = 1;
const POLLIN: i16 = 1;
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

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn raise(signum: i32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
    fn umask(mask: u32) -> u32;
    fn getrlimit(resource: i32, limit: *mut RLimit) -> i32;
    fn sigemptyset(set: *mut u8) -> i32;
    fn sigaddset(set: *mut u8, signum: i32) -> i32;
    fn sigprocmask(how: i32, set: *const u8, old: *mut u8) -> i32;
}

/// Signals received and not yet forwarded, one bit per signal number.
static PENDING: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_signal(signum: i32) {
    PENDING.fetch_or(1 << signum, Ordering::SeqCst);
}

fn install_forwarding() {
    for &signum in FORWARDED {
        // SAFETY: plain disposition changes; `on_signal` only touches an atomic.
        unsafe {
            let previous = signal(signum, SIG_IGN);
            if previous != SIG_IGN {
                signal(signum, on_signal as extern "C" fn(i32) as usize);
            }
        }
    }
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

fn request(name: &str, args: &[String]) -> Option<Vec<u8>> {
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
    let mut fields: Vec<(&str, &str)> = vec![
        ("version", super::PROTOCOL_VERSION),
        ("name", name),
        ("program", &program),
        ("cwd", &cwd),
        ("umask", &umask_text),
        ("rlimit-cpu", &cpu),
        ("rlimit-fsize", &fsize),
    ];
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

/// Ask the host to run this tool natively. `None`: run it here, as before.
/// Otherwise the process ends here with the native tool's status, and this
/// returns that exit status for the caller to exit with.
pub fn run(name: &str, args: &[String]) -> Option<i32> {
    let address = SocketAddrV4::new(Ipv4Addr::from(SERVICE_ADDRESS), SERVICE_PORT);
    let open = request(name, args)?;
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
    let mut reading_stdin = super::decode_fields(&accepted)
        .ok()?
        .iter()
        .any(|(key, value)| key == "stdin" && value == "consume");

    // From here on this process is the native tool's guest process.
    install_forwarding();
    let mut stdout = raw_fd(1);
    let mut stderr = raw_fd(2);
    let mut stdin = raw_fd(0);
    let (mut stdout_open, mut stderr_open) = (true, true);
    loop {
        while let Some((kind, payload)) = frames.next() {
            match kind {
                frame::STDOUT if stdout_open => stdout_open = stdout.write_all(&payload).is_ok(),
                frame::STDERR if stderr_open => stderr_open = stderr.write_all(&payload).is_ok(),
                frame::STDOUT | frame::STDERR => {}
                frame::EXIT if payload.len() == 5 => {
                    let value = u32::from_le_bytes(payload[1..5].try_into().unwrap());
                    if payload[0] == 1 {
                        die_by_signal(value as i32);
                    }
                    return Some(value as i32);
                }
                _ => {
                    let _ = stderr.write_all(format!("{name}: malformed reply from the native SDK tool\n").as_bytes());
                    return Some(1);
                }
            }
        }
        let pending = PENDING.swap(0, Ordering::SeqCst);
        for signum in 1..32 {
            if pending & (1 << signum) != 0 && guest_signal_number_known(signum) {
                let _ = stream.write_all(&encode_frame(frame::SIGNAL, &(signum as u32).to_le_bytes()));
            }
        }
        let mut fds = [
            PollFd { fd: stream.as_raw_fd(), events: POLLIN, revents: 0 },
            PollFd { fd: 0, events: POLLIN, revents: 0 },
        ];
        let count = if reading_stdin { 2 } else { 1 };
        // SAFETY: `fds` holds `count` valid entries.
        let ready = unsafe { poll(fds.as_mut_ptr(), count, -1) };
        if ready < 0 {
            continue; // EINTR: forward the signal on the next turn.
        }
        if fds[0].revents != 0 {
            match read_some(&mut stream, &mut frames) {
                Ok(0) | Err(_) => {
                    let _ = stderr.write_all(
                        format!("{name}: the native SDK tool ended without reporting a status\n").as_bytes(),
                    );
                    return Some(1);
                }
                Ok(_) => {}
            }
        }
        if reading_stdin && fds[1].revents != 0 {
            let mut chunk = [0u8; 64 * 1024];
            match stdin.read(&mut chunk) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => {
                    reading_stdin = false;
                    let _ = stream.write_all(&encode_frame(frame::STDIN_EOF, &[]));
                }
                Ok(n) => {
                    let _ = stream.write_all(&encode_frame(frame::STDIN, &chunk[..n]));
                }
            }
        }
    }
}

fn guest_signal_number_known(signum: i32) -> bool {
    super::guest_signal_name(signum as u32).and_then(guest_signal_number).is_some()
}
