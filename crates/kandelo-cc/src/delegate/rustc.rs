//! Running the Rust compiler natively for a Kandelo guest.
//!
//! Cargo starts a compiler through the program `RUSTC_WRAPPER` names. Inside
//! Kandelo that is `kandelo-rustc-wrapper` (src/bin), which asks the
//! delegation service to run the command with the build machine's own rustc,
//! and runs the guest's rustc when the service refuses.
//!
//! Three things differ from the C tools:
//!
//! - **Paths are never translated.** rustc puts the paths it reads into what
//!   it writes: crate metadata, panic messages, debug info, and whatever
//!   `env!` and `include!` ask for. So a run is delegated only when every
//!   path names the same file under the same name on both sides, as in the
//!   CI base image, whose container shares its directories at their own
//!   paths.
//! - **The compiler must be the guest's own release**, built from the same
//!   source, and answer as a compiler whose host is Kandelo. The guest's
//!   installation provides the standard library (`--sysroot`), and its
//!   metadata names the release that made it (`check_release`).
//! - **The compiler runs programs of the build**: the procedural macros of a
//!   crate, and the linker. Neither may run outside the guest. The native
//!   rustc sends each as a request over the connection, and the wrapper runs
//!   it in the guest, where the macro library is a Kandelo shared library and
//!   the linker is whatever `cc` is on the guest's `PATH`. That `cc` may be
//!   delegated in turn.
//!
//! ## The compiler's requests
//!
//! The native rustc must be built to send them. The environment variable
//! `KANDELO_RUSTC_GUEST_FD` names a stream it reads and writes. A message is
//! a kind, a little-endian u32 length and that many bytes (`message`).

use super::mapping::{Access, Mapper, Plan, StdoutMode};
#[cfg(not(target_os = "kandelo"))]
use std::io::{Read, Seek, SeekFrom};

/// The guest program, and the name that selects it.
pub const WRAPPER: &str = "kandelo-rustc-wrapper";

/// Names the native rustc's stream to the guest. The supervisor sets it.
pub const GUEST_FD_ENV: &str = "KANDELO_RUSTC_GUEST_FD";

/// The only target whose standard library a guest's rustc brings.
const TARGET: &str = "wasm32-unknown-kandelo";

/// What the native rustc and the guest say to each other.
pub mod message {
    /// To the guest: run a macro. `u32` length and path of its library, `u32`
    /// length and name of the symbol that lists the library's macros, `u32`
    /// index in the list, a byte that is 1 to show panics, and the macro's
    /// input as `proc_macro::bridge` encodes it.
    pub const RUN_MACRO: u8 = 1;
    /// To the guest: the answer to the running macro's call.
    pub const REPLY: u8 = 2;
    /// From the guest: a call of the running macro, as the bridge encodes it.
    /// The compiler may run other macros before it replies.
    pub const CALL: u8 = 3;
    /// From the guest: the macro's result.
    pub const DONE: u8 = 4;
    /// From the guest: why the macro could not run, as text.
    pub const FAILED: u8 = 5;
    /// To the guest: run a program, the linker. Items of a tag byte, a `u32`
    /// length and that many bytes: `p` the program, `a` an argument, `e` an
    /// environment variable to set (`NAME=value`), `r` one to remove.
    pub const RUN_PROGRAM: u8 = 6;
    /// From the guest: how the program ended. A byte (0 exited, 1 killed by a
    /// signal, 2 could not start), a `u32` status, signal or `errno`, the
    /// `u32` length of its standard output, its standard output, and its
    /// standard error.
    pub const ENDED: u8 = 7;
}

/// Encode one message.
pub fn encode_message(kind: u8, body: &[u8]) -> Vec<u8> {
    // The same layout as a frame (mod.rs), which has a size limit that a
    // message does not.
    super::encode_frame(kind, body)
}

/// Collects messages from the pieces of the stream that frames carry.
#[derive(Default)]
pub struct Messages(Vec<u8>);

impl Messages {
    pub fn add(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The next complete message, once it has arrived.
    pub fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        let length = u32::from_le_bytes(self.0.get(1..5)?.try_into().unwrap()) as usize;
        let body = self.0.get(5..5 + length)?.to_vec();
        let kind = self.0[0];
        self.0.drain(..5 + length);
        Some((kind, body))
    }
}

/// A program the native rustc wants run.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Program {
    pub program: String,
    pub args: Vec<String>,
    pub set: Vec<(String, String)>,
    pub remove: Vec<String>,
}

pub fn decode_program(mut body: &[u8]) -> Result<Program, String> {
    let mut program = Program::default();
    while !body.is_empty() {
        let malformed = || "a malformed program request".to_string();
        let length =
            u32::from_le_bytes(body.get(1..5).ok_or_else(malformed)?.try_into().unwrap()) as usize;
        let text = body
            .get(5..)
            .and_then(|rest| rest.get(..length))
            .ok_or_else(malformed)?;
        let text = std::str::from_utf8(text)
            .map_err(|_| malformed())?
            .to_string();
        match body[0] {
            b'p' => program.program = text,
            b'a' => program.args.push(text),
            b'e' => {
                let (key, value) = text.split_once('=').ok_or_else(malformed)?;
                program.set.push((key.into(), value.into()));
            }
            b'r' => program.remove.push(text),
            _ => return Err(malformed()),
        }
        body = &body[5 + length..];
    }
    Ok(program)
}

/// A path the native rustc may use, because it names the same file there.
fn same(mapper: &Mapper<'_>, path: &str, access: Access) -> Result<(), String> {
    let native = mapper.path(path, access)?;
    if native != path {
        return Err(format!(
            "{path} is {native} on the build machine, and rustc records the paths it uses"
        ));
    }
    Ok(())
}

/// Options with a value that names no file.
const TEXT_OPTIONS: &[&str] = &[
    "crate-name",
    "crate-type",
    "edition",
    "cfg",
    "check-cfg",
    "error-format",
    "json",
    "color",
    "diagnostic-width",
    "cap-lints",
    "allow",
    "warn",
    "force-warn",
    "deny",
    "forbid",
    "remap-path-prefix",
];

/// Code generation options that name no file the native rustc opens, and
/// that mean the same on every machine. The linker and its arguments are for
/// the guest, where it runs.
const CODEGEN_OPTIONS: &[&str] = &[
    "code-model",
    "codegen-units",
    "debug-assertions",
    "debuginfo",
    "default-linker-libraries",
    "embed-bitcode",
    "extra-filename",
    "force-frame-pointers",
    "force-unwind-tables",
    "instrument-coverage",
    "link-arg",
    "link-args",
    "link-dead-code",
    "link-self-contained",
    "linker",
    "linker-flavor",
    "lto",
    "metadata",
    "opt-level",
    "overflow-checks",
    "panic",
    "prefer-dynamic",
    "relocation-model",
    "rpath",
    "split-debuginfo",
    "strip",
    "symbol-mangling-version",
    "target-feature",
];

fn codegen_option(option: &str) -> Result<(), String> {
    let (name, value) = option.split_once('=').unwrap_or((option, ""));
    // rustc accepts `_` for `-` here.
    let known = match name.replace('_', "-").as_str() {
        // The build machine's processor is not the guest's.
        "target-cpu" => value != "native",
        // Otherwise the path of a plugin to load.
        "linker-plugin-lto" => matches!(
            value,
            "" | "y" | "yes" | "on" | "true" | "n" | "no" | "off" | "false"
        ),
        // Not `incremental`: whether a native and a guest rustc can share
        // that cache has not been shown. Nor `llvm-args`, which can load
        // native code.
        name => CODEGEN_OPTIONS.contains(&name),
    };
    if known {
        Ok(())
    } else {
        Err(format!("-C {option} is not delegated"))
    }
}

/// Check rustc's arguments. Returns how many inputs they name.
fn check_arguments(
    mapper: &Mapper<'_>,
    args: &[String],
    in_file: bool,
) -> Result<Vec<String>, String> {
    let mut inputs = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if let Some(path) = arg.strip_prefix('@') {
            // One argument a line, and no file inside another, as rustc has it.
            if in_file {
                return Err(format!("the argument file {path} is named in another"));
            }
            same(mapper, path, Access::Read)?;
            let native = if path.starts_with('/') {
                path.into()
            } else {
                format!("{}/{path}", mapper.host_cwd())
            };
            let text =
                std::fs::read_to_string(native).map_err(|error| format!("{path}: {error}"))?;
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            inputs.extend(check_arguments(mapper, &lines, true)?);
            continue;
        }
        if !arg.starts_with('-') || arg == "-" {
            if arg != "-" {
                same(mapper, arg, Access::Read)?;
            }
            inputs.push(arg.clone());
            continue;
        }
        if matches!(arg.as_str(), "--test" | "-O" | "-g") {
            continue;
        }
        // `--name value`, `--name=value`, `-X value` or `-Xvalue`.
        let (name, joined) = match arg.strip_prefix("--") {
            Some(long) => match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            },
            None => {
                let end = arg.char_indices().nth(2).map_or(arg.len(), |(at, _)| at);
                (
                    &arg[1..end],
                    Some(&arg[end..]).filter(|value| !value.is_empty()),
                )
            }
        };
        let known = TEXT_OPTIONS.contains(&name)
            || matches!(
                name,
                "C" | "codegen" | "L" | "l" | "o" | "A" | "W" | "D" | "F" | "Z"
            )
            || matches!(name, "out-dir" | "emit" | "extern" | "target");
        if !known {
            return Err(format!("{arg} is not delegated"));
        }
        let value = match joined {
            Some(value) => value,
            None => rest.next().ok_or_else(|| format!("{arg} has no value"))?,
        };
        match name {
            "C" | "codegen" => codegen_option(value)?,
            // `name`, or `options:name=path`.
            "extern" => {
                if let Some((_, path)) = value.split_once('=') {
                    same(mapper, path, Access::Read)?;
                }
            }
            "L" => {
                let path = match value.split_once('=') {
                    Some(("dependency" | "crate" | "native" | "framework" | "all", path)) => path,
                    _ => value,
                };
                same(mapper, path, Access::Read)?;
            }
            "emit" => {
                for path in value
                    .split(',')
                    .filter_map(|kind| Some(kind.split_once('=')?.1))
                {
                    same(mapper, path, Access::Write)?;
                }
            }
            "o" | "out-dir" => same(mapper, value, Access::Write)?,
            "target" if value != TARGET => {
                return Err(format!("the target {value} is not delegated"));
            }
            // Unstable options can name files and load native code.
            "Z" if value != "unstable-options" && !value.starts_with("allow-features=") => {
                return Err(format!("-Z {value} is not delegated"));
            }
            _ => {}
        }
    }
    Ok(inputs)
}

/// The guest installation a rustc belongs to, `bin/rustc`'s prefix.
pub fn sysroot(rustc: &str) -> Result<&str, String> {
    rustc
        .strip_suffix("/bin/rustc")
        .filter(|prefix| prefix.starts_with('/'))
        .ok_or_else(|| format!("{rustc} is not an installed rustc"))
}

/// Check a guest's rustc command, or say why it must run in the guest.
/// `args` are the ones after the name of the guest's rustc.
pub fn plan(
    mapper: &Mapper<'_>,
    rustc: &str,
    args: &[String],
    guest_cwd: &str,
    tmpdir: &str,
) -> Result<Plan, String> {
    if mapper.host_cwd() != guest_cwd {
        return Err(format!(
            "the working directory {guest_cwd} is {} on the build machine, and rustc records the paths it uses",
            mapper.host_cwd()
        ));
    }
    let sysroot = sysroot(rustc)?;
    same(mapper, sysroot, Access::Read)?;
    // rustc makes files for the linker there.
    same(mapper, tmpdir, Access::Write)?;
    let inputs = check_arguments(mapper, args, false)?;
    let [input] = inputs.as_slice() else {
        // `-vV`, `--print` and the like describe the guest's own compiler.
        return Err(format!("the command compiles {} files", inputs.len()));
    };
    let mut native = args.to_vec();
    // The guest's rustc finds this from its own program.
    native.extend(["--sysroot".into(), sysroot.into()]);
    Ok(Plan {
        args: native,
        host_cwd: guest_cwd.into(),
        reads_stdin: input == "-",
        stdout: StdoutMode::Raw,
        rewrite_dependencies: Vec::new(),
        rewrite_line_markers: Vec::new(),
        local_dirs: Vec::new(),
        library_path: None,
    })
}

/// The guest's environment as the native rustc has it: whole, since `env!`
/// can name any variable, but for what acts on a native program itself or
/// names descriptors of the guest process.
pub fn environment(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(key, _)| {
            !["LD_", "DYLD_", "GLIBC_", "MALLOC_"].iter().any(|prefix| key.starts_with(prefix))
                // Cargo's job tokens, which only its own children can take.
                && !matches!(key.as_str(), "MAKEFLAGS" | "MFLAGS" | "CARGO_MAKEFLAGS" | GUEST_FD_ENV)
        })
        .cloned()
        .collect()
}

/// Whether the standard library at `sysroot` was made by the compiler
/// `release`, the line `rustc --version` prints. rustc writes that line at the
/// start of a crate's metadata and refuses a crate with another.
#[cfg(not(target_os = "kandelo"))]
pub fn check_release(sysroot: &str, release: &str) -> Result<(), String> {
    let libraries = format!("{sysroot}/lib/rustlib/{TARGET}/lib");
    let failed = |error: std::io::Error| format!("{libraries}: {error}");
    let core = std::fs::read_dir(&libraries)
        .map_err(failed)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("libcore-") && name.ends_with(".rlib"))
        })
        .ok_or_else(|| format!("{libraries} has no core library"))?;
    let mut archive = std::fs::File::open(core).map_err(failed)?;
    // An archive: 8 bytes, then members of a 60 byte header and their bytes.
    let mut at = 8;
    loop {
        let mut header = [0; 60];
        archive
            .seek(SeekFrom::Start(at))
            .and_then(|_| archive.read_exact(&mut header))
            .map_err(failed)?;
        let size: u64 = std::str::from_utf8(&header[48..58])
            .ok()
            .and_then(|size| size.trim().parse().ok())
            .ok_or_else(|| format!("{libraries}: a malformed core library"))?;
        if header.starts_with(b"lib.rmeta/") {
            let mut start = Vec::new();
            (&mut archive)
                .take(size.min(4096))
                .read_to_end(&mut start)
                .map_err(failed)?;
            if start
                .windows(release.len())
                .any(|window| window == release.as_bytes())
            {
                return Ok(());
            }
            return Err(format!(
                "the guest's rustc is not the build machine's {release}"
            ));
        }
        at += 60 + size + (size & 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delegate::mapping::{PathMap, Root};

    /// Directories shared at their own paths: a project and an installed Rust.
    struct Shared(std::path::PathBuf);

    impl Shared {
        fn new(name: &str) -> Shared {
            let dir = std::env::temp_dir()
                .join(format!("kandelo-cc-rustc-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["work/src", "work/target", "work/tmp", "rust/bin", "other"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            let dir = std::fs::canonicalize(dir).unwrap();
            std::fs::write(dir.join("work/src/lib.rs"), "").unwrap();
            std::fs::write(dir.join("rust/bin/rustc"), "").unwrap();
            Shared(dir)
        }

        fn path(&self, sub: &str) -> String {
            self.0.join(sub).to_string_lossy().into_owned()
        }

        fn map(&self) -> PathMap {
            let root = |guest: String, host: String, writable| Root {
                guest,
                host,
                writable,
            };
            PathMap::new(vec![
                root(self.path("work"), self.path("work"), true),
                root(self.path("rust"), self.path("rust"), false),
                root("/moved".into(), self.path("other"), true),
            ])
            .unwrap()
        }

        fn plan(&self, args: &[&str]) -> Result<Plan, String> {
            let (map, cwd) = (self.map(), self.path("work"));
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            plan(
                &Mapper::new(&map, &cwd)?,
                &self.path("rust/bin/rustc"),
                &args,
                &cwd,
                &self.path("work/tmp"),
            )
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cargos_command_keeps_its_arguments_and_gains_the_guests_sysroot() {
        let shared = Shared::new("cargo");
        let (out, dependency) = (
            shared.path("work/target"),
            format!("dependency={}", shared.path("work/target")),
        );
        let external = format!("memchr={}", shared.path("work/target/libmemchr.rmeta"));
        let args = [
            "--crate-name",
            "a",
            "--edition=2024",
            "src/lib.rs",
            "--error-format=json",
            "--json=artifacts",
            "--crate-type",
            "lib",
            "--emit=dep-info,metadata,link",
            "-C",
            "opt-level=3",
            "-Cstrip=symbols",
            "--check-cfg",
            "cfg(docsrs,test)",
            "--out-dir",
            &out,
            "-C",
            "linker=clang",
            "--target",
            TARGET,
            "-L",
            &dependency,
            "--extern",
            &external,
            "-l",
            "static=z",
            "--cap-lints",
            "allow",
            "-Wunused",
        ];
        let plan = shared.plan(&args).unwrap();
        let (sysroot, kept) = plan.args.split_last().unwrap();
        assert_eq!(kept[..kept.len() - 1], args);
        assert_eq!(
            (kept.last().unwrap().as_str(), sysroot),
            ("--sysroot", &shared.path("rust"))
        );
        assert!(!plan.reads_stdin);
        // A build script's question, whether the compiler can build this.
        assert!(
            shared
                .plan(&["-", "--emit=metadata", "--out-dir", &out])
                .unwrap()
                .reads_stdin
        );
    }

    #[test]
    fn a_path_the_build_machine_names_otherwise_stays_in_the_guest() {
        let shared = Shared::new("paths");
        for args in [
            ["src/lib.rs", "--out-dir", "/moved/out"],
            ["src/lib.rs", "--extern", "a=/moved/liba.rlib"],
            ["src/lib.rs", "-L", "native=/moved"],
            ["/moved/lib.rs", "--crate-type", "lib"],
        ] {
            assert!(
                shared
                    .plan(&args)
                    .unwrap_err()
                    .contains("records the paths it uses"),
                "{args:?}"
            );
        }
        assert!(
            shared
                .plan(&["src/lib.rs", "-L/opt/lib"])
                .unwrap_err()
                .contains("not on a host-backed mount")
        );
        // A directory the guest may only read.
        assert!(
            shared
                .plan(&["src/lib.rs", "--out-dir", &shared.path("rust")])
                .unwrap_err()
                .contains("read-only")
        );
    }

    #[test]
    fn commands_that_ask_about_the_compiler_or_load_native_code_stay_in_the_guest() {
        let shared = Shared::new("refused");
        for args in [
            &["-vV"][..],
            &["--print", "cfg"],
            &["--crate-name", "___", "--print=file-names"],
            &["src/lib.rs", "--sysroot", "/"],
            &["src/lib.rs", "-C", "llvm-args=-load=x.so"],
            &["src/lib.rs", "-Cincremental=target"],
            &["src/lib.rs", "-C", "linker-plugin-lto=/x.so"],
            &["src/lib.rs", "-Ctarget-cpu=native"],
            &["src/lib.rs", "-Zcodegen-backend=/x.so"],
            &["src/lib.rs", "--target", "x86_64-unknown-linux-gnu"],
            &["src/lib.rs", "--unheard-of"],
            &["src/lib.rs", "--emit"],
            &["--crate-type", "lib"],
        ] {
            assert!(shared.plan(args).is_err(), "{args:?}");
        }
        for args in [
            ["src/lib.rs", "-Zunstable-options"],
            ["src/lib.rs", "-Clinker-plugin-lto"],
        ] {
            shared.plan(&args).unwrap();
        }
    }

    #[test]
    fn an_argument_file_is_checked_like_the_command() {
        let shared = Shared::new("argument-file");
        std::fs::write(shared.path("work/args"), "--crate-name\na b\nsrc/lib.rs\n").unwrap();
        std::fs::write(shared.path("work/bad"), "src/lib.rs\n-Zllvm-plugins=x\n").unwrap();
        std::fs::write(shared.path("work/nested"), "@args\n").unwrap();
        assert_eq!(shared.plan(&["@args"]).unwrap().args[0], "@args");
        assert!(shared.plan(&["@bad"]).is_err());
        assert!(shared.plan(&["@nested"]).is_err());
    }

    #[test]
    fn the_native_compiler_has_the_guests_environment_but_not_its_loader_settings() {
        let env = |names: &[&str]| {
            names
                .iter()
                .map(|name| (name.to_string(), "1".to_string()))
                .collect::<Vec<_>>()
        };
        let kept = ["CARGO_PKG_NAME", "PATH", "RUSTC_BOOTSTRAP", "TMPDIR"];
        let dropped = [
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "GLIBC_TUNABLES",
            "CARGO_MAKEFLAGS",
            GUEST_FD_ENV,
        ];
        assert_eq!(
            environment(&env(&[&kept[..], &dropped[..]].concat())),
            env(&kept)
        );
    }

    #[test]
    fn the_standard_library_names_the_release_that_made_it() {
        let shared = Shared::new("release");
        let libraries = shared.path("rust/lib/rustlib/wasm32-unknown-kandelo/lib");
        std::fs::create_dir_all(&libraries).unwrap();
        let member = |name: &str, body: &[u8]| {
            let mut out = format!("{name:<16}{:<32}{:<10}`\n", "0", body.len()).into_bytes();
            out.extend(body);
            out.resize(out.len().next_multiple_of(2), b'\n');
            out
        };
        let archive = [
            b"!<arch>\n".to_vec(),
            member("core.o/", b"odd"),
            member(
                "lib.rmeta/",
                b"rust\0\0\0\x0a........\x1drustc 1.100.1 (Homebrew)...",
            ),
        ];
        std::fs::write(format!("{libraries}/libcore-0a.rlib"), archive.concat()).unwrap();
        let sysroot = shared.path("rust");
        check_release(&sysroot, "rustc 1.100.1 (Homebrew)").unwrap();
        assert!(
            check_release(&sysroot, "rustc 1.101.0 (Homebrew)")
                .unwrap_err()
                .contains("1.101.0")
        );
        assert!(check_release(&shared.path("work"), "rustc").is_err());
    }

    #[test]
    fn messages_arrive_in_pieces_and_programs_decode() {
        let mut body = Vec::new();
        for (tag, text) in [
            (b'p', "cc"),
            (b'a', "-o"),
            (b'a', ""),
            (b'e', "PATH=/a=b"),
            (b'r', "X"),
        ] {
            body.extend(encode_message(tag, text.as_bytes()));
        }
        let wire = [
            encode_message(message::RUN_PROGRAM, &body),
            encode_message(message::REPLY, b""),
        ]
        .concat();
        let mut messages = Messages::default();
        let mut seen = Vec::new();
        for byte in wire {
            messages.add(&[byte]);
            seen.extend(std::iter::from_fn(|| messages.next()));
        }
        assert_eq!(
            seen,
            [
                (message::RUN_PROGRAM, body.clone()),
                (message::REPLY, Vec::new())
            ]
        );
        let program = decode_program(&body).unwrap();
        assert_eq!(
            (program.program.as_str(), program.args),
            ("cc", vec!["-o".to_string(), String::new()])
        );
        assert_eq!(
            (program.set, program.remove),
            (vec![("PATH".into(), "/a=b".into())], vec!["X".into()])
        );
        assert!(decode_program(&body[..body.len() - 1]).is_err());
    }
}
