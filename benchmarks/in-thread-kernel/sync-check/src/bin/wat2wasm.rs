//! Assemble the in-thread kernel benchmark modules
//! (benchmarks/in-thread-kernel/wat/*.wat) without a host tool:
//! `cargo run --manifest-path benchmarks/in-thread-kernel/sync-check/Cargo.toml --bin wat2wasm --target <host> -- in.wat out.wasm`.
fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output)) = (args.next(), args.next()) else {
        eprintln!("usage: wat2wasm <in.wat> <out.wasm>");
        std::process::exit(2);
    };
    let bytes = wat::parse_file(&input).unwrap_or_else(|e| panic!("{input}: {e}"));
    std::fs::write(&output, bytes).unwrap_or_else(|e| panic!("{output}: {e}"));
}
