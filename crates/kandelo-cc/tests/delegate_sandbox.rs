//! A delegated compile under the operating system sandbox, with the real
//! toolchain: `kandelo-cc delegate` driven the way the Node host's service
//! drives it (the guest connection on standard input and output, the
//! configuration on descriptor 3, the report on descriptor 4).
//!
//! The sandbox's unit test checks the policy layer with a shell. These check
//! the policy the supervisor builds for a run: that it lets the SDK driver,
//! clang and its compiler plugin do a compile, and that the compile still
//! cannot read host files outside the mounts. Each denied read is first
//! shown to succeed without the sandbox, so a denial is the sandbox's doing.
//!
//! They need the toolchain the SDK driver finds (clang and the LLVM inputs
//! of its compiler plugin): run them in `scripts/dev-shell.sh`, or with
//! `bash scripts/ci-pr-check.sh sdk-sandbox-linux` (or `-macos`). The SDK is
//! a stand-in: the compiles here need one header from it, not musl.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use kandelo_cc::delegate::{PROTOCOL_VERSION, encode_fields, encode_frame, frame};

unsafe extern "C" {
    fn dup2(from: i32, to: i32) -> i32;
}

/// The guest's directory, a host directory outside it, and the stand-in SDK.
struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("kandelo-cc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["mount", "outside", "tmp", "sdk/include", "sdk/lib"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // The driver requires a sysroot with a C library; nothing here links.
        std::fs::write(dir.join("sdk/lib/libc.a"), "").unwrap();
        std::fs::write(
            dir.join("sdk/include/kandelo-test.h"),
            "int sdk_value(void);\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("outside/secret.h"),
            "int secret_value = 42424242;\n",
        )
        .unwrap();
        Fixture {
            dir: std::fs::canonicalize(&dir).unwrap(),
        }
    }

    fn path(&self, sub: &str) -> String {
        self.dir.join(sub).to_string_lossy().into_owned()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join("mount").join(name), text).unwrap();
    }

    /// Ask the supervisor to run `cc ARGS` in the guest's `/work`.
    fn delegate(&self, args: &[&str]) -> Run {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let glue = std::fs::canonicalize(repo.join("libc/glue")).unwrap();
        let glue = glue.to_string_lossy();
        let mut config: Vec<(String, String)> = vec![
            ("mount".into(), format!("rw /work {}", self.path("mount"))),
            // The guest's sysroot is its /usr, so the roots are its headers
            // and each library (host/src/owner/sdk-tool-delegation.ts).
            (
                "sdk-root".into(),
                format!("/usr/include {}", self.path("sdk/include")),
            ),
            (
                "sdk-root".into(),
                format!("/usr/lib/libc.a {}", self.path("sdk/lib/libc.a")),
            ),
            (
                "sdk-root".into(),
                format!("/usr/lib/kandelo/wasm32posix/glue {glue}"),
            ),
            ("sdk-sysroot".into(), self.path("sdk")),
            ("sdk-glue".into(), glue.to_string()),
            ("tmpdir".into(), self.path("tmp")),
            ("program".into(), "cc /usr/bin/kandelo-cc".into()),
        ];
        // The operator's environment is the tool's: it finds the toolchain
        // there, as the host's service passes it.
        for (key, value) in std::env::vars() {
            if key != "WASM_POSIX_INVOKED_AS" {
                config.push(("tool-env".into(), format!("{key}={value}")));
            }
        }
        let mut request: Vec<(&str, &str)> = vec![
            ("version", PROTOCOL_VERSION),
            ("name", "cc"),
            ("program", "/usr/bin/kandelo-cc"),
            ("cwd", "/work"),
            ("umask", "18"),
            ("rlimit-cpu", "inf inf"),
            ("rlimit-fsize", "inf inf"),
            ("env", "PATH=/usr/bin:/bin"),
            ("env", "TMPDIR=/tmp"),
        ];
        request.extend(args.iter().map(|arg| ("arg", *arg)));

        let (mut guest, service) = UnixStream::pair().unwrap();
        let (config_read, mut config_write) = std::io::pipe().unwrap();
        let (mut report_read, report_write) = std::io::pipe().unwrap();
        let (config_fd, report_fd) = (config_read.as_raw_fd(), report_write.as_raw_fd());
        let mut command = Command::new(env!("CARGO_BIN_EXE_kandelo-cc"));
        command
            .arg("delegate")
            .env_remove("WASM_POSIX_INVOKED_AS")
            // The compiler plugin's sources and cache: this binary is not in
            // an SDK layout.
            .env("WASM_POSIX_SDK_ROOT", repo.join("sdk"))
            .stdin(Stdio::from(OwnedFd::from(service.try_clone().unwrap())))
            .stdout(Stdio::from(OwnedFd::from(service)));
        // SAFETY: dup2 is async-signal-safe. Through high descriptors first,
        // so neither source is overwritten before it is copied.
        unsafe {
            command.pre_exec(move || {
                if dup2(config_fd, 100) < 0
                    || dup2(report_fd, 101) < 0
                    || dup2(100, 3) < 0
                    || dup2(101, 4) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut supervisor = command.spawn().unwrap();
        drop(command);
        drop(config_read);
        drop(report_write);
        let config = encode_fields(config.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let feeder = std::thread::spawn(move || config_write.write_all(&config));
        guest
            .write_all(&encode_frame(frame::OPEN, &encode_fields(request)))
            .unwrap();

        let mut run = Run::default();
        let mut bytes = Vec::new();
        let _ = guest.read_to_end(&mut bytes);
        let mut rest = &bytes[..];
        while rest.len() >= 5 {
            let length = u32::from_le_bytes(rest[1..5].try_into().unwrap()) as usize;
            let (kind, payload) = (rest[0], &rest[5..5 + length]);
            match kind {
                frame::STDOUT => run.stdout.extend_from_slice(payload),
                frame::STDERR => run.stderr.extend_from_slice(payload),
                frame::REFUSE => run.refused = Some(String::from_utf8_lossy(payload).into_owned()),
                frame::EXIT => {
                    assert_eq!(payload[0], 0, "the tool died of a signal");
                    run.status = Some(u32::from_le_bytes(payload[1..5].try_into().unwrap()));
                }
                _ => {}
            }
            rest = &rest[5 + length..];
        }
        supervisor.wait().unwrap();
        feeder.join().unwrap().unwrap();
        report_read.read_to_string(&mut run.report).unwrap();
        run
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Default, Debug)]
struct Run {
    status: Option<u32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    refused: Option<String>,
    report: String,
}

impl Run {
    fn output(&self) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
    }
}

/// Run the toolchain's clang without the sandbox, from the guest directory.
fn unconfined_clang(fixture: &Fixture, args: &[&str]) -> String {
    let llvm = kandelo_cc::toolchain::find_llvm_dir().expect("the toolchain for the SDK driver");
    let output = Command::new(Path::new(&llvm).join("clang"))
        .arg("--target=wasm32-unknown-unknown")
        .args(args)
        .current_dir(fixture.dir.join("mount"))
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_delegated_compile_runs_under_the_sandbox() {
    let fixture = Fixture::new("sandboxed-compile");
    fixture.write(
        "ok.c",
        "#include <kandelo-test.h>\nint f(int x) { return x + sdk_value(); }\n",
    );
    let run = fixture.delegate(&["-c", "ok.c", "-o", "ok.o"]);
    assert_eq!(run.refused, None, "{run:?}");
    assert_eq!(run.status, Some(0), "{}\n{}", run.output(), run.report);
    let object = std::fs::read(fixture.dir.join("mount/ok.o")).unwrap();
    assert_eq!(&object[..4], b"\0asm");
}

#[test]
fn a_delegated_compile_cannot_read_host_files_outside_the_mounts() {
    let fixture = Fixture::new("sandboxed-escapes");
    let secret = fixture.path("outside/secret.h");
    std::os::unix::fs::symlink(&secret, fixture.dir.join("mount/escape.h")).unwrap();
    fixture.write("through-link.c", "#include \"escape.h\"\n");
    fixture.write("absolute.c", &format!("#include \"{secret}\"\n"));
    fixture.write(
        "embedded.c",
        &format!("const char s[] = {{\n#embed \"{secret}\"\n}};\n"),
    );
    // `#embed` writes the bytes as numbers: "int" is 105, 110, 116.
    for (args, marker) in [
        (&["-E", "through-link.c"][..], "42424242"),
        (&["-E", "absolute.c"][..], "42424242"),
        (&["-std=c23", "-E", "embedded.c"][..], "105, 110, 116"),
    ] {
        assert!(
            unconfined_clang(&fixture, args).contains(marker),
            "{args:?} reads the file without the sandbox"
        );
        let run = fixture.delegate(args);
        assert_eq!(run.refused, None, "{args:?} was delegated: {run:?}");
        assert_ne!(run.status, Some(0), "{args:?}: {}", run.output());
        assert!(
            !run.output().contains(marker),
            "{args:?} read the host file: {}",
            run.output()
        );
    }
}
