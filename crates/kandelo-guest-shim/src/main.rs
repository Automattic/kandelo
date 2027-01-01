//! `kandelo-guest-shim`: run the Kandelo guest program this path names.
//!
//! The CI base image installs this binary at every guest program path in
//! `/bin`, `/sbin`, `/usr/bin` and `/usr/sbin`. Run natively (by
//! `docker exec`, a Dockerfile `RUN` or a native JavaScript action), it
//! sends its argv, environment, working directory and standard streams to
//! the guest daemon, which runs the guest program of the same path in its
//! Kandelo computer, and exits as that program did. The first shim of a
//! container starts the daemon. See `src/lib.rs` for the protocol.
//!
//! Configuration, for tests and for images that lay things out differently:
//! `KANDELO_GUEST_SOCKET` (default `/run/kandelo/guest.sock`) and
//! `KANDELO_GUEST_DAEMON`, the daemon executable started when nothing
//! answers there (default `/opt/kandelo/bin/kandelo-guest-daemon`).

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kandelo_guest_shim::protocol::{self, kind, Exit, Start};
use kandelo_guest_shim::{resolve, signals};

const DEFAULT_SOCKET: &str = "/run/kandelo/guest.sock";
const DEFAULT_DAEMON: &str = "/opt/kandelo/bin/kandelo-guest-daemon";
/// How long a shim waits for a daemon it started to answer. Booting the
/// computer takes seconds; a first boot that seeds `/usr/local` takes longer.
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(600);

/// The exit status for a failure of the shim itself, not the guest program.
const SHIM_FAILURE: i32 = 255;

fn main() {
    let code = match run() {
        Ok(exit) => finish(exit),
        Err(message) => {
            restore_terminal();
            eprintln!("kandelo-guest-shim: {message}");
            SHIM_FAILURE
        }
    };
    std::process::exit(code);
}

struct Config {
    socket: PathBuf,
    daemon: PathBuf,
}

impl Config {
    fn from_env() -> Config {
        let get = |name: &str, default: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map_or_else(|| PathBuf::from(default), PathBuf::from)
        };
        Config {
            socket: get("KANDELO_GUEST_SOCKET", DEFAULT_SOCKET),
            daemon: get("KANDELO_GUEST_DAEMON", DEFAULT_DAEMON),
        }
    }
}

fn run() -> Result<Exit, String> {
    let argv: Vec<Vec<u8>> = std::env::args_os().map(OsString::into_vec).collect();
    let env: Vec<Vec<u8>> = std::env::vars_os()
        .map(|(name, value)| [name.as_bytes(), b"=", value.as_bytes()].concat())
        .collect();
    // A working directory that is gone or unreadable is the guest's root,
    // as the guest has no better guess.
    let cwd = std::env::current_dir()
        .map(|p| p.into_os_string().into_vec())
        .unwrap_or_else(|_| b"/".to_vec());
    let argv0 = argv.first().cloned().unwrap_or_default();
    let path_var = std::env::var_os("PATH").map(OsString::into_vec);
    let path = resolve::guest_path(&argv0, path_var.as_deref(), &cwd)
        .or_else(exec_filename)
        .ok_or_else(|| {
            format!(
                "{}: cannot tell which program to run",
                String::from_utf8_lossy(&argv0)
            )
        })?;

    let config = Config::from_env();
    let stream = connect_or_start(&config)?;

    let tty = terminal_size(libc::STDIN_FILENO);
    let start = Start {
        path,
        argv,
        env,
        cwd,
        tty,
    };

    // Relayed signals are taken by a thread that waits for them, so every
    // other thread must block them first. Blocking happens after the daemon
    // started: it must not inherit the mask.
    let mut relayed = signal_set(signals::RELAYED);
    unsafe { libc::sigaddset(&mut relayed, libc::SIGWINCH) };
    // SIGWINCH is ignored by default, and some systems (macOS) discard an
    // ignored signal even while it is blocked. With a handler it stays
    // pending for sigwait.
    unsafe {
        libc::signal(
            libc::SIGWINCH,
            ignore_signal as *const () as libc::sighandler_t,
        )
    };
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &relayed, std::ptr::null_mut()) };
    // A closed reader of the shim's output is reported to the guest program
    // as SIGPIPE; the shim itself keeps reading until the program ends.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };

    let writer = Arc::new(Mutex::new(
        stream.try_clone().map_err(|e| format!("socket: {e}"))?,
    ));
    send(&writer, kind::START, &start.encode())?;
    if tty.is_some() {
        enter_raw_mode();
    }

    {
        let writer = Arc::clone(&writer);
        std::thread::spawn(move || relay_signals(relayed, tty.is_some(), writer));
    }
    {
        let writer = Arc::clone(&writer);
        std::thread::spawn(move || relay_stdin(writer));
    }
    relay_output(stream, &writer)
}

fn send(writer: &Mutex<UnixStream>, kind: u8, payload: &[u8]) -> Result<(), String> {
    let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
    protocol::write_frame(&mut *stream, kind, payload)
        .map_err(|e| format!("lost the guest daemon: {e}"))
}

/// Write the program's output to the shim's own descriptors until `EXIT`.
fn relay_output(mut stream: UnixStream, writer: &Mutex<UnixStream>) -> Result<Exit, String> {
    let mut closed = [false, false];
    loop {
        let frame = match protocol::read_frame(&mut stream) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                return Err(
                    "the guest daemon closed the connection before the program exited".into(),
                )
            }
            Err(error) => return Err(format!("lost the guest daemon: {error}")),
        };
        match frame.kind {
            kind::STARTED => {}
            kind::STDOUT | kind::STDERR => {
                let index = usize::from(frame.kind == kind::STDERR);
                if closed[index] {
                    continue;
                }
                let fd = if index == 0 {
                    libc::STDOUT_FILENO
                } else {
                    libc::STDERR_FILENO
                };
                let mut file = ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
                if let Err(error) = file.write_all(&frame.payload) {
                    closed[index] = true;
                    if error.kind() == io::ErrorKind::BrokenPipe {
                        // As a native program writing to a closed pipe would
                        // be, the guest program is sent SIGPIPE.
                        let _ = send(writer, kind::SIGNAL, &protocol::encode_signal(13));
                    }
                }
            }
            kind::EXIT => {
                return Exit::decode(&frame.payload).map_err(|e| format!("bad EXIT frame: {e}"))
            }
            kind::ERROR => return Err(String::from_utf8_lossy(&frame.payload).into_owned()),
            other => {
                return Err(format!(
                    "unexpected frame kind {other} from the guest daemon"
                ))
            }
        }
    }
}

/// Send standard input as it arrives, then its end.
///
/// The shim reads its input whether or not the guest program does, so a
/// native caller cannot share one input stream between a shim and a later
/// command the way it could with a native program.
fn relay_stdin(writer: Arc<Mutex<UnixStream>>) {
    let mut stdin = ManuallyDrop::new(unsafe { File::from_raw_fd(libc::STDIN_FILENO) });
    let mut buffer = vec![0u8; protocol::STDIN_CHUNK];
    loop {
        match stdin.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if send(&writer, kind::STDIN, &buffer[..n]).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let _ = send(&writer, kind::STDIN_EOF, &[]);
}

fn relay_signals(set: libc::sigset_t, tty: bool, writer: Arc<Mutex<UnixStream>>) {
    loop {
        let mut signal: libc::c_int = 0;
        if unsafe { libc::sigwait(&set, &mut signal) } != 0 {
            continue;
        }
        let sent = if signal == libc::SIGWINCH {
            if !tty {
                continue;
            }
            match terminal_size(libc::STDIN_FILENO) {
                Some((rows, cols)) => {
                    send(&writer, kind::RESIZE, &protocol::encode_resize(rows, cols))
                }
                None => continue,
            }
        } else {
            match signals::to_kandelo(signal) {
                Some(number) => send(&writer, kind::SIGNAL, &protocol::encode_signal(number)),
                None => continue,
            }
        };
        if sent.is_err() {
            return;
        }
    }
}

/// The exit status to leave with. A program that died of a signal is
/// reported the same way: the shim raises that signal on itself.
fn finish(exit: Exit) -> i32 {
    restore_terminal();
    let _ = io::stdout().flush();
    if let Some(signal) = (exit.signal != 0)
        .then(|| signals::to_native(exit.signal))
        .flatten()
    {
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            let set = signal_set(&[signal]);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            libc::raise(signal);
        }
        // Still here: the signal's default action does not end a process
        // (SIGCHLD, SIGCONT), or this is a container's process 1, which
        // ignores signals it has no handler for.
    }
    exit.status & 0xff
}

extern "C" fn ignore_signal(_: libc::c_int) {}

fn signal_set(signals: &[libc::c_int]) -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &signal in signals {
            libc::sigaddset(&mut set, signal);
        }
        set
    }
}

/// The path the kernel executed, for a shim started under a name that is
/// not on `PATH` (`exec -a`). Linux only.
fn exec_filename() -> Option<Vec<u8>> {
    #[cfg(target_os = "linux")]
    unsafe {
        let name = libc::getauxval(libc::AT_EXECFN) as *const libc::c_char;
        if !name.is_null() {
            let bytes = std::ffi::CStr::from_ptr(name).to_bytes();
            if bytes.first() == Some(&b'/') {
                return Some(bytes.to_vec());
            }
        }
    }
    None
}

fn terminal_size(fd: libc::c_int) -> Option<(u16, u16)> {
    if unsafe { libc::isatty(fd) } != 1 {
        return None;
    }
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } != 0 {
        return Some((24, 80));
    }
    Some((size.ws_row, size.ws_col))
}

static SAVED_TERMINAL: Mutex<Option<libc::termios>> = Mutex::new(None);

/// Pass every byte to the guest's terminal, which has its own line
/// discipline: the native one must not echo or edit as well.
fn enter_raw_mode() {
    unsafe {
        let mut attributes: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut attributes) != 0 {
            return;
        }
        *SAVED_TERMINAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(attributes);
        libc::cfmakeraw(&mut attributes);
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &attributes);
    }
}

fn restore_terminal() {
    if let Some(attributes) = SAVED_TERMINAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &attributes) };
    }
}

/// Connect to the daemon, starting it if nothing answers.
///
/// Shims that find no daemon take an exclusive lock beside the socket, so
/// exactly one starts it while the rest wait; each tries to connect again
/// once it holds the lock.
fn connect_or_start(config: &Config) -> Result<UnixStream, String> {
    if let Ok(stream) = UnixStream::connect(&config.socket) {
        return Ok(stream);
    }
    let dir = config.socket.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let lock_path = with_suffix(&config.socket, ".lock");
    let lock = OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(&lock_path)
        .map_err(|e| format!("cannot open {}: {e}", lock_path.display()))?;
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(format!("cannot lock {}: {error}", lock_path.display()));
        }
    }
    if let Ok(stream) = UnixStream::connect(&config.socket) {
        return Ok(stream);
    }
    let log = with_suffix(&config.socket, ".log");
    let daemon = start_daemon(config, &log)?;
    let deadline = Instant::now() + DAEMON_START_TIMEOUT;
    loop {
        if let Ok(stream) = UnixStream::connect(&config.socket) {
            return Ok(stream);
        }
        let mut status = 0;
        if unsafe { libc::waitpid(daemon, &mut status, libc::WNOHANG) } == daemon {
            return Err(format!(
                "the guest daemon {} exited while starting; see {}",
                config.daemon.display(),
                log.display()
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the guest daemon did not answer in time; see {}",
                log.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The daemon's memory allocator, jemalloc, which the image's Dockerfile puts
/// there. Every guest process runs in a thread of the daemon. glibc's
/// allocator gives threads heaps of their own and can shrink a heap only from
/// its end, so it kept what finished processes had freed: 17 minutes into one
/// Homebrew build it held 3.2 GB, 3.0 GB of it free. jemalloc returns free
/// pages wherever they are.
const ALLOCATOR: &CStr = c"LD_PRELOAD=/opt/kandelo/lib/libjemalloc.so.2";

/// Start the daemon in a session of its own, detached from the shim's
/// terminal and standard streams, with its output appended to `log`. Its
/// environment is only the socket path and [`ALLOCATOR`], so it does
/// not depend on which command happened to start it.
fn start_daemon(config: &Config, log: &Path) -> Result<libc::pid_t, String> {
    let c = |bytes: &OsStr| {
        CString::new(bytes.as_bytes()).map_err(|_| "a path contains a NUL byte".to_string())
    };
    let program = c(config.daemon.as_os_str())?;
    let log = c(log.as_os_str())?;
    let devnull = c(OsStr::new("/dev/null"))?;
    let root = c(OsStr::new("/"))?;
    let mut socket_env = OsString::from("KANDELO_GUEST_SOCKET=");
    socket_env.push(config.socket.as_os_str());
    let socket_env = c(&socket_env)?;
    let argv = [program.as_ptr(), std::ptr::null()];
    let envp = [socket_env.as_ptr(), ALLOCATOR.as_ptr(), std::ptr::null()];
    // Everything the child needs is prepared before fork: between fork and
    // exec it makes only async-signal-safe calls.
    match unsafe { libc::fork() } {
        -1 => Err(format!(
            "cannot start the guest daemon: {}",
            io::Error::last_os_error()
        )),
        0 => unsafe {
            libc::setsid();
            libc::chdir(root.as_ptr());
            let input = libc::open(devnull.as_ptr(), libc::O_RDONLY);
            let output = libc::open(
                log.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                0o644,
            );
            if input >= 0 {
                libc::dup2(input, 0);
            }
            if output >= 0 {
                libc::dup2(output, 1);
                libc::dup2(output, 2);
            }
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::execve(program.as_ptr(), argv.as_ptr(), envp.as_ptr());
            libc::_exit(127)
        },
        pid => Ok(pid),
    }
}
