//! `xtask debug-lines PROGRAM FILE:LINE`: what a program's debug map says, for
//! the Rust debugger (`scripts/lib/rust-debug-session.ts`).
//!
//! The first line of output is the breakpoints for that source line, as a JSON
//! array of `{pc, file, line, column}`. Then each line of input is an offset in
//! the program, and each line of output what is there: `{name, location,
//! frames}` with the logical frames innermost first, or `null` for no code.

use std::io::{BufRead, Write};

use serde_json::{Value, json};
use wasm_debug_info::{DebugInfo, Found, Limits, SourceLocation};

const USAGE: &str = "usage: xtask debug-lines PROGRAM FILE:LINE";
const MAX_PROGRAM_BYTES: u64 = 256 << 20;

pub fn run(args: Vec<String>) -> Result<(), String> {
    let [program, breakpoint] = &args[..] else { return Err(USAGE.into()) };
    let size = std::fs::metadata(program).map_err(|error| format!("{program}: {error}"))?.len();
    if size > MAX_PROGRAM_BYTES {
        return Err("debug module exceeds 256 MiB".into());
    }
    let bytes = std::fs::read(program).map_err(|error| format!("{program}: {error}"))?;
    let info = DebugInfo::read(&bytes[..], Limits::default()).map_err(|error| format!("{program}: {error:#}"))?;
    drop(bytes);
    answer(&info, breakpoint, std::io::stdin().lock(), std::io::stdout().lock())
}

fn answer(info: &DebugInfo, breakpoint: &str, input: impl BufRead, mut output: impl Write) -> Result<(), String> {
    let (file, line) = breakpoint.rsplit_once(':')
        .and_then(|(file, line)| Some((file, line.parse::<u32>().ok().filter(|line| *line > 0)?)))
        .ok_or("breakpoint must be FILE:LINE (one-based)")?;
    let breakpoints = info.breakpoints(file, line, None).map_err(|error| error.to_string())?;
    if breakpoints.is_empty() {
        return Err(format!("no mapped executable instruction for {breakpoint:?}; build with debug=2"));
    }
    let breakpoints: Vec<Value> = breakpoints.iter().map(|breakpoint| {
        let mut value = location(&breakpoint.location);
        value["pc"] = breakpoint.pc.into();
        value
    }).collect();
    let mut say = |value: Value| {
        writeln!(output, "{value}").and_then(|()| output.flush()).map_err(|error| error.to_string())
    };
    say(breakpoints.into())?;
    for line in input.lines() {
        let line = line.map_err(|error| error.to_string())?;
        let pc = line.parse().map_err(|_| format!("{line:?} is no offset"))?;
        say(info.resolve_pc(pc).map_or(Value::Null, |found| place(&found)))?;
    }
    Ok(())
}

fn location(location: &SourceLocation) -> Value {
    json!({ "file": location.file, "line": location.line, "column": location.column })
}

fn place(found: &Found) -> Value {
    json!({
        "name": found.name,
        "location": found.location.as_ref().map(location),
        "frames": found.frames.iter().map(|frame| json!({
            "name": frame.name, "location": location(&frame.location), "inlined": frame.inlined,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_without_code_and_a_malformed_breakpoint_are_errors() {
        let info = DebugInfo::read(&wat::parse_str("(module (func nop))").unwrap()[..], Limits::default()).unwrap();
        let ask = |breakpoint| answer(&info, breakpoint, &b""[..], Vec::new()).unwrap_err();
        for breakpoint in ["main.rs", "main.rs:", "main.rs:0", "main.rs:-1", "main.rs:x"] {
            assert!(ask(breakpoint).starts_with("breakpoint must be"), "{breakpoint}");
        }
        assert!(ask("main.rs:4").contains("no mapped executable instruction"));
    }
}
