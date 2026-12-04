//! Kandelo Rust guest fixture: std::process::Command through posix_spawn.
//!
//! The parent launches itself with piped output, a working directory and
//! a PATH that only the child sees. It checks that missing programs fail
//! with NotFound at spawn time. `pre_exec` needs fork: the ordinary std
//! runs it, and std built with `--cfg kandelo_spawn_only` refuses it with
//! ErrorKind::Unsupported. Run as `kandelo-spawn-demo <fork-fallback|spawn-only>`.
use std::env;
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{exit, Command};

fn main() {
    let args: Vec<String> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--child-echo") => {
            println!("child {}", args[2]);
            exit(7);
        }
        Some("--child-cwd") => {
            println!("{}", env::current_dir().unwrap().display());
            return;
        }
        Some(mode @ ("fork-fallback" | "spawn-only")) => parent(&args[0], mode),
        _ => {
            eprintln!("usage: kandelo-spawn-demo <fork-fallback|spawn-only>");
            exit(2);
        }
    }
}

fn parent(exe: &str, mode: &str) {
    let output = Command::new(exe).args(["--child-echo", "piped"]).output().unwrap();
    check(output.status.code() == Some(7), "piped child exit status");
    check(output.stdout == b"child piped\n", "piped child stdout");

    let output = Command::new(exe).arg("--child-cwd").current_dir("/usr/bin").output().unwrap();
    check(output.stdout == b"/usr/bin\n", "child working directory");

    // The parent's PATH cannot find the program; the child's PATH can.
    let dir = Path::new(exe).parent().unwrap().to_str().unwrap();
    let name = Path::new(exe).file_name().unwrap();
    env::set_var("PATH", "/kandelo-missing");
    let output = Command::new(name)
        .env("PATH", format!("/kandelo-missing:{dir}"))
        .args(["--child-echo", "path"])
        .output()
        .unwrap();
    check(output.stdout == b"child path\n", "program found in the child's PATH");

    let missing = Command::new(name).env("PATH", "/kandelo-missing").status();
    check(missing.map_err(|e| e.kind()) == Err(ErrorKind::NotFound), "missing in child PATH");
    let missing = Command::new("/usr/bin/kandelo-no-such-program").status();
    check(missing.map_err(|e| e.kind()) == Err(ErrorKind::NotFound), "missing absolute path");

    let mut command = Command::new(exe);
    command.args(["--child-echo", "pre-exec"]);
    unsafe { command.pre_exec(|| Ok(())) };
    let result = command.output();
    if mode == "fork-fallback" {
        check(result.unwrap().stdout == b"child pre-exec\n", "pre_exec through fork");
    } else {
        check(result.map_err(|e| e.kind()).err() == Some(ErrorKind::Unsupported), "pre_exec refused");
    }
    println!("SPAWN DEMO OK ({mode})");
}

fn check(ok: bool, what: &str) {
    if !ok {
        println!("FAIL: {what}");
        exit(1);
    }
    println!("ok: {what}");
}
