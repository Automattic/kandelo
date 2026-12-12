use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use wasmparser::Validator;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "fork-instrument-determinism-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create determinism test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_output_is_byte_reproducible_across_processes() {
    let dir = TestDir::new();
    let input_path = dir.path().join("input.wasm");
    let input = wat::parse_str(include_str!(
        "fixtures/determinism/multiple_nested_regions.wat"
    ))
    .expect("compile determinism fixture");
    fs::write(&input_path, &input).expect("write determinism fixture");

    let mut expected: Option<Vec<u8>> = None;
    for run in 0..12 {
        // Each CLI invocation is a fresh process with a fresh randomized
        // HashMap state. In-process repetition cannot exercise that boundary.
        let output_path = dir.path().join(format!("output-{run}.wasm"));
        let output = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg(&input_path)
            .arg("--output")
            .arg(&output_path)
            // This test pins the instrumenter's own determinism; the
            // wasm-opt post-pass is covered in cli_post_optimize.rs.
            .arg("--post-optimize")
            .arg("none")
            .output()
            .expect("run wasm-fork-instrument");
        assert!(
            output.status.success(),
            "instrumentation run {run} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let bytes = fs::read(&output_path).expect("read instrumented output");
        if let Some(expected) = &expected {
            if bytes != *expected {
                let first_difference = bytes
                    .iter()
                    .zip(expected)
                    .position(|(actual, wanted)| actual != wanted)
                    .unwrap_or(bytes.len().min(expected.len()));
                panic!(
                    "instrumentation run {run} differed at byte {first_difference} \
                     (baseline {} bytes, actual {} bytes)",
                    expected.len(),
                    bytes.len()
                );
            }
        } else {
            assert_ne!(
                bytes, input,
                "instrumentation unexpectedly changed no bytes"
            );
            Validator::new()
                .validate_all(&bytes)
                .expect("instrumented baseline validates");
            expected = Some(bytes);
        }
    }
}

#[test]
fn mutable_table_baseline_ignores_discarded_debug_metadata() {
    use fork_instrument::{Options, instrument};
    use wasm_encoder::{CustomSection, Module};

    let wasm = wat::parse_str(
        r#"(module
          (import "kernel" "kernel_fork" (func $fork (result i32)))
          (memory 1)
          (table $table 4 funcref)
          (func (export "_start") (result i32)
            i32.const 0
            ref.null func
            i32.const 4
            table.fill $table
            call $fork))"#,
    )
    .expect("compile a mutable fork table");

    let instrument_with_debug = |debug: &[u8]| {
        let mut debug_module = Module::new();
        debug_module.section(&CustomSection {
            name: ".debug_str".into(),
            data: debug.into(),
        });
        let mut input = wasm.clone();
        input.extend_from_slice(&debug_module.finish()[8..]);
        instrument(&input, &Options::default()).expect("instrument mutable table fixture")
    };

    let first = instrument_with_debug(b"/worktree-a/fixture.c\0");
    let second = instrument_with_debug(b"/different-worktree/fixture.c\0");
    assert_eq!(
        Sha256::digest(&first),
        Sha256::digest(&second),
        "discarded debug paths must not affect the fork table baseline"
    );
    Validator::new()
        .validate_all(&first)
        .expect("validate mutable table fixture");
}
