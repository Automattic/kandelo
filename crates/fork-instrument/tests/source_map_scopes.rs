//! Binaryen keeps the inlined call stacks Kandelo writes into a source map.
//!
//! The fixtures are Binaryen 134 output: a two-function module inlined once
//! (`wasm-opt --inlining`) and a three-level chain, each with the map
//! Binaryen wrote. Kandelo re-encodes each map, and Binaryen must read the
//! same stacks from that as from its own. Requires the dev shell's wasm-opt
//! (Binaryen 134 or later).
use fork_instrument::debug_info::{Limits, Rewrite as _, SourceMap};
use std::process::Command;

type Stack = Vec<(Option<String>, String)>;

/// The frames at `offset`: `(function, file:line:column)`, outermost first.
fn stack_at(map: &SourceMap, offset: u64) -> Stack {
    let Some(location) = map.lookup(offset) else {
        return Vec::new();
    };
    map.inlining
        .frames(location)
        .into_iter()
        .map(|frame| {
            (
                frame.name.map(|name| map.inlining.names[name as usize].clone()),
                format!(
                    "{}:{}:{}",
                    map.files[frame.location.file as usize],
                    frame.location.line + 1,
                    frame.location.column + 1
                ),
            )
        })
        .collect()
}

/// Each distinct inlined call stack, in code order.
fn stacks(map: &SourceMap, length: u64) -> Vec<Stack> {
    let mut result: Vec<Stack> = Vec::new();
    for offset in 0..length {
        let frames = stack_at(map, offset);
        if frames.len() > 1 && result.last() != Some(&frames) {
            result.push(frames);
        }
    }
    result
}

/// Rewrite `wasm` with `map` through wasm-opt (no passes) and read the map
/// it writes.
fn through_binaryen(directory: &std::path::Path, wasm: &[u8], map: &[u8]) -> (SourceMap, u64) {
    let input = directory.join("input.wasm");
    let input_map = directory.join("input.map");
    let output = directory.join("output.wasm");
    let output_map = directory.join("output.map");
    std::fs::write(&input, wasm).unwrap();
    std::fs::write(&input_map, map).unwrap();
    let status = Command::new(std::env::var_os("WASM_OPT").unwrap_or_else(|| "wasm-opt".into()))
        .arg(&input)
        .arg("--input-source-map")
        .arg(&input_map)
        .arg("-o")
        .arg(&output)
        .arg("--output-source-map")
        .arg(&output_map)
        .arg("--quiet")
        .status()
        .expect("run wasm-opt from scripts/dev-shell.sh");
    assert!(status.success());
    let rewritten = SourceMap::read(&std::fs::read(&output_map).unwrap(), Limits::default()).unwrap();
    (rewritten, std::fs::metadata(&output).unwrap().len())
}

#[test]
fn binaryen_keeps_the_call_stacks_kandelo_writes() {
    let directory = tempfile::tempdir().unwrap();
    for (wasm, map) in [
        (
            &include_bytes!("fixtures/source-maps/binaryen-134-inlined.wasm")[..],
            include_str!("fixtures/source-maps/binaryen-134-inlined.map"),
        ),
        (
            &include_bytes!("fixtures/source-maps/binaryen-134-three-levels.wasm")[..],
            include_str!("fixtures/source-maps/binaryen-134-three-levels.map"),
        ),
    ] {
        let parsed = SourceMap::read(map.as_bytes(), Limits::default()).unwrap();
        assert!(!parsed.inlining.is_empty(), "the fixture has inlined code");
        // Binaryen reading Kandelo's encoding must see exactly what it sees
        // in its own map. (A rewrite drops the location of some inlined
        // setup code either way, so the original map is the reference.)
        let ours = parsed.encode(1 << 20).unwrap();
        let (from_ours, length) = through_binaryen(directory.path(), wasm, ours.bytes());
        let (from_binaryen, _) = through_binaryen(directory.path(), wasm, map.as_bytes());
        let expected = stacks(&from_binaryen, length);
        assert!(!expected.is_empty());
        assert_eq!(stacks(&from_ours, length), expected);
        for offset in 0..length {
            assert_eq!(stack_at(&from_ours, offset), stack_at(&from_binaryen, offset), "at {offset}");
        }
    }
}

/// The frozen fixtures are what this Binaryen writes from their sources
/// (see fixtures/source-maps/README.md). A failure means Binaryen's output
/// changed: review it before regenerating them.
#[test]
fn frozen_fixtures_match_their_sources() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source-maps");
    let directory = tempfile::tempdir().unwrap();
    let out = |name: &str| directory.path().join(name);
    let wasm_opt = || Command::new(std::env::var_os("WASM_OPT").unwrap_or_else(|| "wasm-opt".into()));
    let run = |command: &mut Command| {
        let result = command.arg("--quiet").output().expect("run wasm-opt from scripts/dev-shell.sh");
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    };
    // Two-step fixtures: a flat map first, then inlining.
    for (source, stem, keeps_wasm) in [
        ("inlined.wast", "binaryen-134-inlined", true),
        ("inlined-unnamed.wast", "binaryen-134-inlined-unnamed", false),
    ] {
        run(wasm_opt().arg(fixtures.join(source)).arg("-o").arg(out("in.wasm")).arg("-osm").arg(out("in.map")));
        run(wasm_opt()
            .arg(out("in.wasm"))
            .args(["-ism"])
            .arg(out("in.map"))
            .arg("--inlining")
            .arg("-o")
            .arg(out(&format!("{stem}.wasm")))
            .arg("-osm")
            .arg(out(&format!("{stem}.map"))));
        compare(&fixtures, directory.path(), stem, keeps_wasm);
    }
    run(wasm_opt()
        .arg(fixtures.join("three-levels.wast"))
        .arg("--inlining")
        .arg("-o")
        .arg(out("binaryen-134-three-levels.wasm"))
        .arg("-osm")
        .arg(out("binaryen-134-three-levels.map")));
    compare(&fixtures, directory.path(), "binaryen-134-three-levels", true);
}

/// The map without its `file` member (a temporary path), and the module.
fn compare(fixtures: &std::path::Path, built: &std::path::Path, stem: &str, wasm: bool) {
    let map = |path: std::path::PathBuf| {
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        json.as_object_mut().unwrap().remove("file");
        json
    };
    assert_eq!(map(built.join(format!("{stem}.map"))), map(fixtures.join(format!("{stem}.map"))), "{stem}.map");
    if wasm {
        assert!(
            std::fs::read(built.join(format!("{stem}.wasm"))).unwrap()
                == std::fs::read(fixtures.join(format!("{stem}.wasm"))).unwrap(),
            "{stem}.wasm"
        );
    }
}
