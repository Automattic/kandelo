//! `kandelo-rustc-wrapper RUSTC [ARG]...`: run a compiler, natively if the
//! host offers it. Cargo runs it when `RUSTC_WRAPPER` names it.
//!
//! When the host runs rustc natively, this process stands for it in the
//! guest and runs the two things that must not leave the guest: procedural
//! macros and the linker (`kandelo_cc::delegate::rustc`). Everywhere else,
//! and whenever the host refuses, it becomes the rustc it was given.

use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

#[cfg(target_os = "kandelo")]
mod guest;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some((rustc, rest)) = args.split_first() else {
        eprintln!("usage: kandelo-rustc-wrapper RUSTC [ARG]...");
        return ExitCode::from(2);
    };
    #[cfg(target_os = "kandelo")]
    if let Some(status) = guest::run_natively(rustc, rest) {
        return ExitCode::from(u8::try_from(status).unwrap_or(1));
    }
    let error = Command::new(rustc).args(rest).exec();
    eprintln!("kandelo-rustc-wrapper: {}: {error}", rustc.display());
    ExitCode::from(if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}
