//! Generate and validate the continuation of every (activation, call) pair
//! in an on-demand program, one module per pair, and report failures and
//! timings. Usage: `generate-all <program.wasm>`.
use std::time::Instant;

use anyhow::{Context, Result};
use fork_resume::{Program, Site};

fn main() -> Result<()> {
    let path = std::env::args()
        .nth(1)
        .context("usage: generate-all <program.wasm>")?;
    let bytes = std::fs::read(&path)?;
    let start = Instant::now();
    let program = Program::parse(&bytes, 1 << 20)?;
    let parse = start.elapsed();
    let mut sites = 0usize;
    let mut failures: std::collections::BTreeMap<String, (usize, Site)> = Default::default();
    let mut worst = (std::time::Duration::ZERO, None, 0usize);
    let mut total = std::time::Duration::ZERO;
    let mut bytes_out = 0usize;
    for site in program.sites() {
        sites += 1;
        let begin = Instant::now();
        let result = fork_resume::generate(&[(&program, &bytes[..])], &[site]).and_then(|generated| {
            wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
                .validate_all(&generated.bytes)
                .context("generated module does not validate")?;
            Ok(generated.bytes.len())
        });
        let elapsed = begin.elapsed();
        total += elapsed;
        match result {
            Ok(size) => {
                bytes_out += size;
                if elapsed > worst.0 {
                    worst = (elapsed, Some(site), size);
                }
            }
            Err(error) => {
                // Group by cause, without the per-site context.
                let message = format!("{error:#}");
                let cause = message
                    .split_once(": ")
                    .map_or(message.as_str(), |(_, rest)| rest);
                let entry = failures.entry(cause.to_string()).or_insert((0, site));
                entry.0 += 1;
            }
        }
    }
    println!(
        "{path}: {} activations, {sites} sites; parse {:.1} ms; generate+validate {:.1} ms total, \
         {:.3} ms mean; {bytes_out} bytes",
        program.activation_count(),
        parse.as_secs_f64() * 1e3,
        total.as_secs_f64() * 1e3,
        total.as_secs_f64() * 1e3 / sites.max(1) as f64,
    );
    if let (elapsed, Some(site), size) = worst {
        println!(
            "slowest: {site:?} {:.2} ms, {size} bytes",
            elapsed.as_secs_f64() * 1e3
        );
    }
    for (error, (count, site)) in &failures {
        println!("FAILED {count}x (first {site:?}): {error}");
    }
    Ok(())
}
