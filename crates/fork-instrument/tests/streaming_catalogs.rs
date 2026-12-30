use fork_instrument::streaming;

#[path = "support/resume.rs"]
mod resume;

fn run(input: &[u8], wide: bool, script: &str) {
    let scan = streaming::scan(input).unwrap();
    let exports = scan
        .exports
        .iter()
        .filter(|(_, kind, _)| *kind == wasmparser::ExternalKind::Func)
        .map(|(name, _, index)| format!("{index}\t{name}\n"))
        .collect::<String>();
    let width = if wide { "1" } else { "0" };
    resume::run(input, 1, script, &[width, &scan.functions.len().to_string(), &exports]);
}

#[test]
fn original_functions_keep_their_identity_across_a_fork() {
    for wide in [false, true] {
        let input = wat::parse_str(
            include_str!("fixtures/streaming_catalogs.wat")
                .replace("@WIDTH@", if wide { "i64" } else { "" })
                .replace("@POINTER@", if wide { "i64" } else { "i32" }),
        )
        .unwrap();
        run(&input, wide, include_str!("fixtures/streaming_catalogs.mjs"));
    }
}
