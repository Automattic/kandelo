//! Rewrite one module natively, for measurements and inspection:
//! `cargo run -p retirement-checks --example rewrite -- in.wasm out.wasm`.
use retirement_checks::{Base, Plan};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = arguments.as_slice() else {
        anyhow::bail!("usage: rewrite <in.wasm> <out.wasm>");
    };
    let bytes = std::fs::read(input)?;
    let start = Instant::now();
    match Plan::new(bytes.as_slice(), &Base::ChannelGlobal)? {
        Err(why) => println!("{input}: unchanged ({why:?})"),
        Ok(plan) => {
            let planned = start.elapsed();
            let mut out = Vec::with_capacity(plan.output_length());
            plan.write(bytes.as_slice(), &mut out)?;
            anyhow::ensure!(
                out.len() == plan.output_length(),
                "the plan's length is wrong"
            );
            println!(
                "{input}: {} -> {} bytes, {} checks, {} functions skipped, plan {planned:?}, total {:?}",
                bytes.len(),
                out.len(),
                plan.checks(),
                plan.skipped(),
                start.elapsed()
            );
            wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
                .validate_all(&out)?;
            std::fs::write(output, out)?;
        }
    }
    Ok(())
}
