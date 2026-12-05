//! The regression-replay packer (Rust GPU slice 7, ruling J8), run natively
//! by `scripts/record-kgpu-replays.sh`:
//!
//! - `kgpu-replay pack <capture> <program-sha256-hex> <out>` packs a browser
//!   capture into a replay (`kandelo_gpu_executor::replay::pack`) and prints
//!   its header as one JSON line;
//! - `kgpu-replay info <replay>` prints a replay's header the same way.
//!
//! The format and its rules live in the library; this is only the command.

use std::process::ExitCode;

use kandelo_gpu_executor::replay::{ReplayHeader, pack};

fn header_json(h: &ReplayHeader, bytes: usize) -> String {
    let program: String = h.program_sha256.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{{\"stream\":{},\"protocol\":{},\"shellInterface\":{},\"programSha256\":\"{program}\",\"present\":{},\"backing\":{},\"bytes\":{bytes}}}",
        h.stream, h.protocol, h.shell_iface, h.present, h.backing
    )
}

fn hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn run(args: &[String]) -> Result<String, String> {
    match args {
        [cmd, capture, program, out] if cmd == "pack" => {
            let program = hex32(program).ok_or("the program digest must be 64 hex digits")?;
            let bytes = std::fs::read(capture).map_err(|e| format!("read {capture}: {e}"))?;
            let replay = pack(&bytes, program).map_err(|e| format!("{capture}: {e}"))?;
            std::fs::write(out, &replay).map_err(|e| format!("write {out}: {e}"))?;
            let header = ReplayHeader::decode(&replay).map_err(|e| e.to_string())?;
            Ok(header_json(&header, replay.len()))
        }
        [cmd, replay] if cmd == "info" => {
            let bytes = std::fs::read(replay).map_err(|e| format!("read {replay}: {e}"))?;
            let header = ReplayHeader::decode(&bytes).map_err(|e| format!("{replay}: {e}"))?;
            Ok(header_json(&header, bytes.len()))
        }
        _ => Err("usage: kgpu-replay pack <capture> <program-sha256-hex> <out> | info <replay>".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("kgpu-replay: {message}");
            ExitCode::FAILURE
        }
    }
}
