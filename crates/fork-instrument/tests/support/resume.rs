//! Runs a Node fixture over a prepared program and the code that resumes its
//! saved stacks, which `fork_resume` generates as the hosts have it do.
use fork_instrument::{Options, instrument};
use fork_resume::{Program, Site};

/// Instrument `input`, whose fork is `h.fork`.
pub fn prepare(input: &[u8]) -> Vec<u8> {
    let options = Options {
        entry_import: "h.fork".into(),
        ..Default::default()
    };
    let output = instrument(input, &options).unwrap();
    wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
        .validate_all(&output)
        .unwrap();
    output
}

/// Run `script` beside `original.wasm`, `program.wasm` and one
/// `resume-<sites>.wasm` for every stack of up to `depth` frames, where
/// `<sites>` lists `<activation>.<call>`, outermost first.
pub fn run(input: &[u8], depth: usize, script: &str, arguments: &[&str]) {
    let directory = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(directory.path().join(name), bytes).unwrap();
    };
    let output = prepare(input);
    write("original.wasm", input);
    write("program.wasm", &output);
    let program = Program::parse(&output, 1 << 16).unwrap();
    let sites: Vec<Site> = program.sites().collect();
    let mut stacks: Vec<Vec<Site>> = vec![Vec::new()];
    for _ in 0..depth {
        stacks = stacks
            .iter()
            .flat_map(|stack| sites.iter().map(|&site| [&stack[..], &[site]].concat()))
            .collect();
        for stack in &stacks {
            // The generator refuses a stack whose functions do not call each
            // other. A script that needs one fails to find its file.
            let Ok(code) = fork_resume::generate(&[(&program, &output[..])], stack) else {
                continue;
            };
            let name: Vec<_> =
                stack.iter().map(|site| format!("{}.{}", site.ordinal, site.call)).collect();
            write(&format!("resume-{}.wasm", name.join("-")), &code.bytes);
        }
    }
    for (name, source) in [
        ("test.mjs", script),
        ("fork_host.mjs", include_str!("../fixtures/fork_host.mjs")),
        ("reference_host.mjs", include_str!("../fixtures/reference_host.mjs")),
        ("exception_recipe_host.cjs", include_str!("../fixtures/exception_recipe_host.cjs")),
        ("table_record_host.cjs", include_str!("../fixtures/table_record_host.cjs")),
    ] {
        write(name, source.as_bytes());
    }
    let result = std::process::Command::new("node")
        .arg("--experimental-wasm-exnref")
        .arg(directory.path().join("test.mjs"))
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
