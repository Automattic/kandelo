//! Running the compiler and its tools.

use std::path::Path;
use std::process::{Command, Stdio};

pub struct RunResult {
    pub stdout: String,
    pub stderr: String,
    /// 0 on success; nonzero when the program failed, could not start, or
    /// was killed by a signal.
    pub exit_code: i32,
}

/// Run `cmd`, capturing its output.
pub fn run(cmd: &str, args: &[String], cwd: Option<&Path>) -> RunResult {
    run_without_env(cmd, args, cwd, &[])
}

/// `run`, with the named variables removed from the program's environment.
pub fn run_without_env(
    cmd: &str,
    args: &[String],
    cwd: Option<&Path>,
    removed: &[&str],
) -> RunResult {
    let mut command = Command::new(cmd);
    command.args(args).stdin(Stdio::null());
    for name in removed {
        command.env_remove(name);
    }
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    match command.output() {
        Ok(output) => RunResult {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            exit_code: output.status.code().unwrap_or(1),
        },
        Err(_) => RunResult {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 1,
        },
    }
}

/// A program started by `start`, running while the caller does other work.
/// Dropping it unfinished stops the program: its output is no longer wanted.
pub struct Started(Option<std::process::Child>);

/// Start `cmd` with its output captured, like `run`, without waiting for it.
///
/// Programs started together run concurrently. Finish them in any order:
/// one that fills its output pipe waits until it is finished, so a large
/// output costs time, not correctness.
pub fn start(cmd: &str, args: &[String]) -> Started {
    Started(
        Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok(),
    )
}

impl Started {
    /// Wait for the program; what `run` would have returned.
    pub fn finish(mut self) -> RunResult {
        match self.0.take().map(std::process::Child::wait_with_output) {
            Some(Ok(output)) => RunResult {
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                exit_code: output.status.code().unwrap_or(1),
            },
            _ => RunResult {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 1,
            },
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Run `cmd` with this process's stdin and stdout, copying its standard
/// error through to ours as it arrives and also returning it, so a caller can
/// add guidance after a failure without delaying or hiding the program's own
/// diagnostics. The exit status is 127 when it could not start.
pub fn run_passthrough_capturing_stderr(cmd: &str, args: &[String]) -> (i32, String) {
    use std::io::{Read, Write};
    let mut child = match Command::new(cmd).args(args).stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(_) => return (127, String::new()),
    };
    let mut captured = Vec::new();
    if let Some(mut stderr) = child.stderr.take() {
        let mut buffer = [0u8; 8192];
        let mut ours = std::io::stderr();
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = ours.write_all(&buffer[..n]);
                    captured.extend_from_slice(&buffer[..n]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    let code = match child.wait() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    };
    (code, String::from_utf8_lossy(&captured).into_owned())
}

/// Run `cmd` with this process's standard streams; its exit status, or 127
/// when it could not start.
pub fn run_passthrough(cmd: &str, args: &[String]) -> i32 {
    match Command::new(cmd).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 127,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sh(script: &str) -> Started {
        start("/bin/sh", &["-c".to_string(), script.to_string()])
    }

    #[test]
    fn started_programs_run_together_and_finish_in_any_order() {
        let began = Instant::now();
        let first = sh("sleep 0.3; echo first; echo oops >&2; exit 3");
        let second = sh("sleep 0.3; echo second");
        let second = second.finish();
        let first = first.finish();
        assert!(began.elapsed() < Duration::from_millis(550));
        assert_eq!((second.stdout.as_str(), second.exit_code), ("second\n", 0));
        assert_eq!(
            (
                first.stdout.as_str(),
                first.stderr.as_str(),
                first.exit_code
            ),
            ("first\n", "oops\n", 3)
        );
    }

    #[test]
    fn a_program_whose_output_fills_its_pipe_finishes_after_another() {
        let large = sh("head -c 1000000 /dev/zero");
        let small = sh("echo small").finish();
        assert_eq!(small.stdout, "small\n");
        assert_eq!(large.finish().stdout.len(), 1_000_000);
    }

    #[test]
    fn a_program_that_cannot_start_finishes_as_a_failure() {
        let result = start("/nonexistent/program", &[]).finish();
        assert_eq!((result.stdout.as_str(), result.exit_code), ("", 1));
    }

    #[test]
    fn dropping_an_unfinished_program_stops_it() {
        let began = Instant::now();
        drop(sh("sleep 10"));
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
