//! The shim against a fake guest daemon: what it sends, how it relays the
//! program's streams, signals and exit, and how concurrent shims start one
//! daemon between them.

use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use kandelo_guest_shim::protocol::{self, kind, Exit, Frame, Start};

const SHIM: &str = env!("CARGO_BIN_EXE_kandelo-guest-shim");

fn temp_dir(name: &str) -> PathBuf {
    // Unix socket paths are short (104 bytes on macOS): stay near /tmp.
    let dir = PathBuf::from("/tmp").join(format!("kgs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn shim(socket: &Path) -> Command {
    let mut command = Command::new(SHIM);
    command
        .env("KANDELO_GUEST_SOCKET", socket)
        .env("KANDELO_GUEST_DAEMON", "/nonexistent/daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn read(stream: &mut UnixStream) -> Frame {
    protocol::read_frame(stream).unwrap().expect("frame")
}

fn send(stream: &mut UnixStream, kind: u8, payload: &[u8]) {
    protocol::write_frame(stream, kind, payload).unwrap();
}

/// Serve one connection with `script`, given the decoded `START`.
fn serve_one<F>(listener: UnixListener, script: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce(&mut UnixStream, Start) + Send + 'static,
{
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let frame = read(&mut stream);
        assert_eq!(frame.kind, kind::START);
        let start = Start::decode(&frame.payload).unwrap();
        script(&mut stream, start);
    })
}

fn exit(stream: &mut UnixStream, status: i32, signal: u32) {
    send(stream, kind::EXIT, &Exit { status, signal }.encode());
}

#[test]
fn sends_the_program_path_argv_environment_and_directory() {
    let dir = temp_dir("start");
    let socket = dir.join("s");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(SHIM, bin.join("frob")).unwrap();
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let work = work.canonicalize().unwrap();

    let (tx, rx) = mpsc::channel();
    let server = serve_one(
        UnixListener::bind(&socket).unwrap(),
        move |stream, start| {
            tx.send(start).unwrap();
            send(stream, kind::STARTED, &1u32.to_le_bytes());
            exit(stream, 0, 0);
        },
    );
    let output = shim(&socket)
        .arg0("frob")
        .args(["a b", ""])
        .env("PATH", &bin)
        .env("SHIM_TEST", "value=with=equals")
        .current_dir(&work)
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    let start = rx.recv().unwrap();
    assert_eq!(
        start.path,
        bin.join("frob").into_os_string().into_encoded_bytes()
    );
    assert_eq!(
        start.argv,
        vec![b"frob".to_vec(), b"a b".to_vec(), b"".to_vec()]
    );
    assert!(start.env.contains(&b"SHIM_TEST=value=with=equals".to_vec()));
    assert_eq!(start.cwd, work.into_os_string().into_encoded_bytes());
    assert_eq!(start.tty, None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn relays_output_and_exits_with_the_program_status() {
    let dir = temp_dir("output");
    let socket = dir.join("s");
    let server = serve_one(UnixListener::bind(&socket).unwrap(), |stream, _| {
        send(stream, kind::STDOUT, b"to stdout\n");
        send(stream, kind::STDERR, b"to stderr\n");
        send(stream, kind::STDOUT, b"more\n");
        exit(stream, 7, 0);
    });
    let output = shim(&socket).arg("x").output().unwrap();
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stdout, b"to stdout\nmore\n");
    assert_eq!(output.stderr, b"to stderr\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_status_above_128_without_a_signal_is_an_exit_code() {
    let dir = temp_dir("code130");
    let socket = dir.join("s");
    let server = serve_one(UnixListener::bind(&socket).unwrap(), |stream, _| {
        exit(stream, 130, 0)
    });
    let status = shim(&socket).status().unwrap();
    server.join().unwrap();
    assert_eq!(status.code(), Some(130));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn relays_standard_input_and_its_end() {
    let dir = temp_dir("stdin");
    let socket = dir.join("s");
    let (tx, rx) = mpsc::channel();
    let server = serve_one(UnixListener::bind(&socket).unwrap(), move |stream, _| {
        let mut input = Vec::new();
        loop {
            let frame = read(stream);
            match frame.kind {
                kind::STDIN => input.extend_from_slice(&frame.payload),
                kind::STDIN_EOF => break,
                other => panic!("unexpected frame {other}"),
            }
        }
        tx.send(input).unwrap();
        exit(stream, 0, 0);
    });
    let mut child = shim(&socket).stdin(Stdio::piped()).spawn().unwrap();
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    child.stdin.as_mut().unwrap().write_all(&big).unwrap();
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    server.join().unwrap();
    assert!(status.success());
    assert_eq!(rx.recv().unwrap(), big);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn relays_a_signal_and_dies_of_it() {
    let dir = temp_dir("signal");
    let socket = dir.join("s");
    let (started_tx, started_rx) = mpsc::channel();
    let (signal_tx, signal_rx) = mpsc::channel();
    let server = serve_one(UnixListener::bind(&socket).unwrap(), move |stream, _| {
        started_tx.send(()).unwrap();
        // Standard input (here /dev/null) ends first.
        let frame = loop {
            let frame = read(stream);
            if frame.kind != kind::STDIN_EOF {
                break frame;
            }
        };
        assert_eq!(frame.kind, kind::SIGNAL);
        let signal = protocol::decode_signal(&frame.payload).unwrap();
        signal_tx.send(signal).unwrap();
        exit(stream, 128 + signal as i32, signal);
    });
    let child = shim(&socket).spawn().unwrap();
    started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let output = child.wait_with_output().unwrap();
    server.join().unwrap();
    assert_eq!(
        signal_rx.recv().unwrap(),
        15,
        "SIGTERM in Kandelo's numbering"
    );
    assert_eq!(output.status.signal(), Some(libc::SIGTERM));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn sends_the_terminal_size_and_resizes() {
    let dir = temp_dir("tty");
    let socket = dir.join("s");
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        },
        0
    );
    let (started_tx, started_rx) = mpsc::channel();
    let (resize_tx, resize_rx) = mpsc::channel();
    let server = serve_one(
        UnixListener::bind(&socket).unwrap(),
        move |stream, start| {
            started_tx.send(start.tty).unwrap();
            loop {
                let frame = read(stream);
                if frame.kind == kind::RESIZE {
                    resize_tx
                        .send(protocol::decode_resize(&frame.payload).unwrap())
                        .unwrap();
                    break;
                }
            }
            exit(stream, 0, 0);
        },
    );
    let slave_file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(slave) };
    let child = shim(&socket).stdin(slave_file).spawn().unwrap();
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Some((30, 100))
    );
    size.ws_row = 40;
    size.ws_col = 120;
    unsafe { libc::ioctl(master, libc::TIOCSWINSZ, &size) };
    unsafe { libc::kill(child.id() as i32, libc::SIGWINCH) };
    let output = child.wait_with_output().unwrap();
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(resize_rx.recv().unwrap(), (40, 120));
    unsafe { libc::close(master) };
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn reports_a_daemon_error_and_a_lost_daemon() {
    let dir = temp_dir("errors");
    let socket = dir.join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read(&mut stream);
        send(
            &mut stream,
            kind::ERROR,
            b"/usr/bin/nope: No such file or directory",
        );
        let (mut stream, _) = listener.accept().unwrap();
        read(&mut stream);
        drop(stream);
    });
    let refused = shim(&socket).output().unwrap();
    let lost = shim(&socket).output().unwrap();
    server.join().unwrap();
    assert_eq!(refused.status.code(), Some(255));
    assert!(String::from_utf8_lossy(&refused.stderr)
        .contains("/usr/bin/nope: No such file or directory"));
    assert_eq!(lost.status.code(), Some(255));
    assert!(String::from_utf8_lossy(&lost.stderr).contains("closed the connection"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn reports_a_daemon_that_exits_while_starting() {
    let dir = temp_dir("dies");
    let socket = dir.join("s");
    let output = shim(&socket)
        .env("KANDELO_GUEST_DAEMON", "/usr/bin/false")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(255));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exited while starting"),
        "{output:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A daemon executable for the lazy-start tests: a script that runs this
/// test binary's `fake_daemon_process`.
fn fake_daemon(dir: &Path) -> PathBuf {
    let script = dir.join("daemon");
    let exe = std::env::current_exe().unwrap();
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nFAKE_DAEMON_DIR='{}' exec '{}' --exact fake_daemon_process --ignored --nocapture\n",
            dir.display(),
            exe.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    script
}

fn daemon_starts(dir: &Path) -> Vec<i32> {
    std::fs::read_to_string(dir.join("starts"))
        .unwrap_or_default()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

/// The fake daemon: records that it started, takes its time to boot (so
/// concurrent shims race), replaces a stale socket, then answers every
/// `START` by printing the arguments.
#[test]
#[ignore = "run by the lazy-start tests as a daemon process"]
fn fake_daemon_process() {
    let Some(dir) = std::env::var_os("FAKE_DAEMON_DIR").map(PathBuf::from) else {
        return;
    };
    let socket = PathBuf::from(std::env::var_os("KANDELO_GUEST_SOCKET").expect("socket"));
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("starts"))
        .unwrap()
        .write_all(format!("{}\n", std::process::id()).as_bytes())
        .unwrap();
    std::fs::write(
        dir.join("preload"),
        std::env::var("LD_PRELOAD").unwrap_or_default(),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        std::thread::spawn(move || {
            let start = Start::decode(&read(&mut stream).payload).unwrap();
            let mut line = start.argv[1..].join(&b' ');
            line.push(b'\n');
            send(&mut stream, kind::STDOUT, &line);
            exit(&mut stream, 0, 0);
        });
    }
}

fn stop_daemons(dir: &Path) {
    for pid in daemon_starts(dir) {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

#[test]
fn concurrent_shims_start_one_daemon() {
    let dir = temp_dir("lazy");
    let socket = dir.join("run/guest.sock");
    let daemon = fake_daemon(&dir);
    let children: Vec<_> = (0..8)
        .map(|i| {
            shim(&socket)
                .env("KANDELO_GUEST_DAEMON", &daemon)
                .arg(format!("shim-{i}"))
                .spawn()
                .unwrap()
        })
        .collect();
    let outputs: Vec<_> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    let starts = daemon_starts(&dir);
    stop_daemons(&dir);
    for (i, output) in outputs.iter().enumerate() {
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, format!("shim-{i}\n").as_bytes());
    }
    assert_eq!(starts.len(), 1, "one daemon for all shims");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_stale_socket_starts_a_new_daemon() {
    let dir = temp_dir("stale");
    let socket = dir.join("guest.sock");
    // A socket nothing listens on any more, as a daemon that died leaves.
    drop(UnixListener::bind(&socket).unwrap());
    let daemon = fake_daemon(&dir);
    let output = shim(&socket)
        .env("KANDELO_GUEST_DAEMON", &daemon)
        .arg("again")
        .output()
        .unwrap();
    let second = shim(&socket)
        .env("KANDELO_GUEST_DAEMON", &daemon)
        .arg("reused")
        .output()
        .unwrap();
    let starts = daemon_starts(&dir);
    let preload = std::fs::read_to_string(dir.join("preload")).unwrap();
    stop_daemons(&dir);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(preload, "/opt/kandelo/lib/libjemalloc.so.2");
    assert_eq!(output.stdout, b"again\n");
    assert_eq!(second.stdout, b"reused\n");
    assert_eq!(starts.len(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}
