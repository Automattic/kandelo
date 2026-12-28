//! The CLI's wasm-opt pass after replay instrumentation (requires Binaryen's
//! `wasm-opt` on PATH, as in scripts/dev-shell.sh), and what the output of
//! either resume mode leaves out.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FORK_WAT: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory 1)
  (global $g (mut i32) (i32.const 0))
  (func $helper (param i32) (result i32)
    (global.set $g (local.get 0))
    (call $fork))
  (func (export "_start")
    (drop (call $helper (i32.const 7)))))
"#;

/// What every resume mode's output must hold to.
const RESUME_MODES: [&[&str]; 2] = [&[], &["--resume", "replay"]];

const PLAIN_WAT: &str = r#"
(module
  (memory 1)
  (func $unused (result i32) (i32.const 1))
  (func (export "_start")))
"#;

/// `$fork_child` forks with vfork's flag, which makes its caller `$launch` a
/// sink: the callers of `$launch` stay uninstrumented. Both are called twice
/// and do enough that `-Oz` does not inline them.
const VFORK_WAT: &str = r#"
(module (@custom "kandelo.calltypes" "stale")
  (import "kernel" "kernel_fork" (func $fork (param i32) (result i32)))
  (memory (export "memory") 1)
  (func $fork_child (param i32) (result i32)
    (i32.store (i32.const 64) (i32.add (i32.load (i32.const 64)) (local.get 0)))
    (i32.store (i32.const 68) (i32.mul (i32.load (i32.const 72)) (local.get 0)))
    (i32.store (i32.const 76) (i32.xor (i32.load (i32.const 80)) (local.get 0)))
    (call $fork (i32.const 1)))
  (func $launch (param i32)
    (i32.store (i32.const 84) (call $fork_child (i32.load (i32.const 88))))
    (i32.store (i32.const 92) (call $fork_child (local.get 0))))
  (func $first (export "first") (call $launch (i32.const 7)))
  (func $second (export "second") (call $launch (i32.const 9))))
"#;

const CHECKPOINT_WAT: &str = r#"
(module
  (import "kandelo.checkpoint.v1" "__kandelo_checkpoint_unwind_v1" (func $unwind))
  (import "kandelo.checkpoint.v1" "__kandelo_checkpoint_covered_v1" (func $covered (result i32)))
  (memory 1)
  (func $syscall (if (call $covered) (then (call $unwind))))
  (func (export "_start") (call $syscall)))
"#;

#[test]
fn pre_optimization_strips_facts_and_keeps_the_sink_analysis() {
    let dir = TempDir::new("pre-optimized");
    let input = dir.join("input.wasm");
    fs::write(&input, wat::parse_str(VFORK_WAT).unwrap()).unwrap();
    let report = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
        .arg(&input)
        .args(["--pre-optimize", "Oz", "--sink-report"])
        .output()
        .unwrap();
    assert!(report.status.success(), "{:?}", report);
    let report = String::from_utf8(report.stdout).unwrap();
    assert!(report.starts_with("source\tbuiltin\n"), "{report}");
    let instrumented: Vec<_> = report
        .lines()
        .filter_map(|line| line.strip_prefix("A\t"))
        .collect();
    assert_eq!(instrumented, ["fork_child", "launch"], "{report}");
    assert!(!report.contains("facts-error"), "{report}");
    let output = dir.join("output.wasm");
    let result = instrument(&input, &output, &["--pre-optimize", "Oz"], None);
    assert!(result.status.success(), "{:?}", result);
    let output = fs::read(output).unwrap();
    assert!(has_custom_section(&output, "kandelo.wpk_fork.capabilities"));
    assert!(!has_custom_section(&output, "kandelo.calltypes"));
}

/// wasm-opt would inline the provider's placeholders, which only trap until
/// instrumentation gives them their code.
#[test]
fn pre_optimization_refuses_a_program_that_links_the_continuation_provider() {
    let dir = TempDir::new("pre-optimized-continuations");
    let input = dir.join("input.wasm");
    let output = dir.join("output.wasm");
    let program = VFORK_WAT.replace(
        "(func $first ",
        "(func (export \"__kandelo_local_continuation_enter\") (unreachable)) (func $first ",
    );
    fs::write(&input, wat::parse_str(program).unwrap()).unwrap();
    let result = instrument(&input, &output, &["--pre-optimize", "Oz"], None);
    assert!(!result.status.success(), "{:?}", result);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("continuation provider's placeholders"), "{stderr}");
    assert!(!output.exists());
}

#[test]
fn requiring_facts_checks_the_actual_plan_before_publication() {
    use fork_instrument::facts;
    use wasm_encoder::{CustomSection, Encode};

    let dir = TempDir::new("require-facts");
    let input = dir.join("input.wasm");
    let output = dir.join("output.wasm");
    let raw = wat::parse_str(include_str!("fixtures/typed_dispatch.wat")).unwrap();
    let hash = facts::code_sha256(&raw).unwrap();
    let fixtures = [
        (raw.clone(), [0; 32], false),
        (without_names(raw.clone()), hash, false),
        (raw, hash, true),
    ];
    for (mut bytes, hash, accepted) in fixtures {
        for (name, data) in [
            (facts::SECTION, include_bytes!("fixtures/typed_dispatch.calltypes").as_slice()),
            (facts::CODE_HASH_SECTION, &hash),
        ] {
            bytes.push(0);
            CustomSection { name: name.into(), data: data.into() }.encode(&mut bytes);
        }
        fs::write(&input, bytes).unwrap();
        fs::write(&output, b"existing output").unwrap();
        let result = instrument(
            &input,
            &output,
            &["--require-facts", "--post-optimize", "none"],
            None,
        );
        assert_eq!(result.status.success(), accepted, "{:?}", result);
        if !accepted {
            assert!(String::from_utf8_lossy(&result.stderr).contains("requires compiler facts"));
            assert_eq!(fs::read(&output).unwrap(), b"existing output");
        }
    }
}

/// The SDK driver prepares a program that imports a seed, when it links it
/// for a Kandelo guest, with `pipeline::prepare_executable`
/// (crates/kandelo-cc/tests/fork_link.rs). That must be what
/// `wasm-fork-instrument --checkpoint-entry <entry> <in> -o <out>` writes
/// with its other options at their defaults, the command
/// scripts/run-wasm-fork-instrument.sh runs.
#[test]
fn the_library_pipeline_writes_what_the_cli_writes_with_the_checkpoint_seed() {
    use fork_instrument::facts;
    use wasm_encoder::{CustomSection, Encode};

    let dir = TempDir::new("library-pipeline");
    // With compiler facts, as an SDK link leaves them.
    let mut with_facts = wat::parse_str(include_str!("fixtures/typed_dispatch.wat")).unwrap();
    let hash = facts::code_sha256(&with_facts).unwrap();
    for (name, data) in [
        (facts::SECTION, include_bytes!("fixtures/typed_dispatch.calltypes").as_slice()),
        (facts::CODE_HASH_SECTION, &hash),
    ] {
        with_facts.push(0);
        CustomSection { name: name.into(), data: data.into() }.encode(&mut with_facts);
    }
    let inputs = [
        ("fork", wat::parse_str(FORK_WAT).unwrap()),
        ("facts", with_facts),
        ("checkpoint", wat::parse_str(CHECKPOINT_WAT).unwrap()),
        ("plain", wat::parse_str(PLAIN_WAT).unwrap()),
    ];
    for (name, bytes) in inputs {
        let input = dir.join(&format!("{name}.wasm"));
        let output = dir.join(&format!("{name}.out.wasm"));
        fs::write(&input, &bytes).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg("--checkpoint-entry")
            .arg(fork_instrument::pipeline::checkpoint_entry())
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .env_remove("WASM_POSIX_BUILD_ORIGINAL_STORE")
            .output()
            .unwrap();
        assert!(result.status.success(), "{name}: {result:?}");
        let library = fork_instrument::pipeline::prepare_executable(&bytes).unwrap();
        assert_eq!(fs::read(&output).unwrap(), library, "{name}");
        if name == "plain" {
            assert_eq!(library, bytes, "a program that imports no seed is unchanged");
        } else {
            assert!(has_custom_section(&library, "kandelo.wpk_fork.capabilities"), "{name}");
        }
    }
}

/// The SDK link finishes a program whose only seed is the checkpoint entry,
/// and build scripts run this tool on every program they link. A finished
/// fork-capable program is still refused.
#[test]
fn a_finished_program_is_unchanged_only_when_the_checkpoint_is_its_one_seed() {
    let dir = TempDir::new("finished");
    for (name, wat, unchanged) in [("checkpoint", CHECKPOINT_WAT, true), ("fork", FORK_WAT, false)] {
        let finished =
            fork_instrument::pipeline::prepare_executable(&wat::parse_str(wat).unwrap()).unwrap();
        let input = dir.join(&format!("{name}.wasm"));
        let output = dir.join(&format!("{name}.out.wasm"));
        fs::write(&input, &finished).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg("--checkpoint-entry")
            .arg(fork_instrument::pipeline::checkpoint_entry())
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .args(["--keep-names", "--debug-map-if-present"])
            .output()
            .unwrap();
        let again = fork_instrument::pipeline::prepare_executable(&finished);
        if unchanged {
            assert!(result.status.success(), "{name}: {result:?}");
            assert_eq!(fs::read(&output).unwrap(), finished, "{name}");
            assert_eq!(again.unwrap(), finished, "{name}");
            continue;
        }
        assert!(!result.status.success(), "{name}: {result:?}");
        assert!(!output.exists(), "{name}");
        assert!(again.is_err(), "{name}");
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kandelo-fork-post-opt-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn instrument(input: &Path, output: &Path, extra: &[&str], wasm_opt: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"));
    command.arg(input).arg("--output").arg(output).args(extra);
    if let Some(wasm_opt) = wasm_opt {
        command.env("WASM_OPT", wasm_opt);
    }
    command.output().expect("run wasm-fork-instrument")
}

fn has_custom_section(bytes: &[u8], name: &str) -> bool {
    wasmparser::Parser::new(0).parse_all(bytes).any(|payload| {
        matches!(payload, Ok(wasmparser::Payload::CustomSection(section)) if section.name() == name)
    })
}

/// WAT text compiles with a name section; drop it to model an optimized,
/// name-free input.
fn without_names(bytes: Vec<u8>) -> Vec<u8> {
    let mut out = bytes[..8].to_vec();
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        let payload = payload.expect("parse");
        if let wasmparser::Payload::CustomSection(section) = &payload {
            if section.name() == "name" {
                continue;
            }
        }
        if let Some((id, range)) = payload.as_section() {
            out.push(id);
            leb128(&mut out, range.len() as u32);
            out.extend_from_slice(&bytes[range]);
        }
    }
    assert!(!has_custom_section(&out, "name"));
    out
}

fn leb128(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

#[test]
fn instrumented_output_is_optimized_and_valid() {
    let dir = TempDir::new("optimized");
    let input = dir.join("input.wasm");
    fs::write(&input, without_names(wat::parse_str(FORK_WAT).unwrap())).unwrap();

    let raw = dir.join("raw.wasm");
    let result = instrument(&input, &raw, &["--resume", "replay", "--post-optimize", "none"], None);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let optimized = dir.join("optimized.wasm");
    let result = instrument(&input, &optimized, &["--resume", "replay"], None);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let raw = fs::read(raw).unwrap();
    let optimized = fs::read(optimized).unwrap();
    wasmparser::Validator::new()
        .validate_all(&optimized)
        .expect("optimized output validates");
    assert!(
        optimized.len() < raw.len(),
        "wasm-opt should shrink the instrumenter's output ({} >= {})",
        optimized.len(),
        raw.len()
    );
    // Fork metadata survives the pass.
    for section in [
        "kandelo.wpk_fork.capabilities",
        "kandelo.wpk_fork.linked_frames",
        "kandelo.wpk_fork.module_state",
    ] {
        assert_eq!(
            has_custom_section(&raw, section),
            has_custom_section(&optimized, section),
            "{section}"
        );
    }
    assert!(!has_custom_section(&optimized, "name"));
}

#[cfg(unix)]
#[test]
fn the_default_level_for_replay_is_os() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("default");
    let input = dir.join("input.wasm");
    fs::write(&input, wat::parse_str(FORK_WAT).unwrap()).unwrap();
    let arguments = dir.join("arguments.txt");
    let wasm_opt = dir.join("wasm-opt");
    fs::write(&wasm_opt, include_str!("fixtures/controlled_optimizer.sh")).unwrap();
    fs::set_permissions(&wasm_opt, fs::Permissions::from_mode(0o755)).unwrap();
    let output = dir.join("output.wasm");
    let result = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
        .arg(&input)
        .arg("--output")
        .arg(&output)
        .args(["--resume", "replay"])
        .env("WASM_OPT", &wasm_opt)
        .env("FAKE_OPT_MODE", "copy")
        .env("FAKE_OPT_ARGS", &arguments)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let arguments = fs::read_to_string(arguments).unwrap();
    assert_eq!(arguments.lines().nth(1), Some("-Os"));
    // [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] -Os schedules
    // Binaryen 133's constraint-analysis pass; the CLI skips it.
    assert_eq!(
        arguments.lines().nth(2),
        Some("--skip-pass=constraint-analysis")
    );
}

#[test]
fn names_and_dwarf_are_dropped() {
    let dir = TempDir::new("names");
    let input = dir.join("input.wasm");
    let wat = FORK_WAT.replacen("(module", "(module (@custom \".debug_str\" \"foo\")", 1);
    let bytes = wat::parse_str(wat).unwrap();
    assert!(has_custom_section(&bytes, "name"));
    assert!(has_custom_section(&bytes, ".debug_str"));
    fs::write(&input, bytes).unwrap();
    let output = dir.join("output.wasm");
    for resume in RESUME_MODES {
        let result = instrument(&input, &output, resume, None);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output = fs::read(&output).unwrap();
        assert!(!has_custom_section(&output, "name"), "{resume:?}");
        assert!(!has_custom_section(&output, ".debug_str"), "{resume:?}");
        wasmparser::Validator::new().validate_all(&output).unwrap();
    }
}

#[test]
fn names_survive_with_keep_names() {
    let dir = TempDir::new("keep-names");
    let input = dir.join("input.wasm");
    fs::write(&input, wat::parse_str(FORK_WAT).unwrap()).unwrap();
    let output = dir.join("output.wasm");
    for resume in RESUME_MODES {
        let result = instrument(&input, &output, &[resume, &["--keep-names"]].concat(), None);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(has_custom_section(&fs::read(&output).unwrap(), "name"), "{resume:?}");
    }
}

#[test]
fn on_demand_output_is_final_as_instrumented() {
    let dir = TempDir::new("on-demand");
    let input = dir.join("input.wasm");
    fs::write(&input, wat::parse_str(FORK_WAT).unwrap()).unwrap();
    let output = dir.join("output.wasm");
    // The default needs no optimizer, and its resume map names exact
    // offsets, so it refuses one.
    let result = instrument(&input, &output, &[], Some("/nonexistent/wasm-opt"));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(has_custom_section(&fs::read(&output).unwrap(), "kandelo.wpk_fork.resume_map"));
    let result = instrument(&input, &output, &["--post-optimize", "Os"], None);
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("needs --resume=replay"), "{stderr}");
}

/// A library a forking program loads keeps its state across fork even when it
/// never reaches fork itself, so it is instrumented with no activations. The
/// host still reads the resume header of every on-demand module it loads.
#[test]
fn a_library_that_never_reaches_fork_carries_an_empty_resume_map() {
    let dir = TempDir::new("inert-library");
    let input = dir.join("input.wasm");
    let mut module = wasm_encoder::Module::new();
    module.section(&wasm_encoder::CustomSection {
        name: "dylink.0".into(),
        data: vec![1, 4, 0, 0, 0, 0].into(),
    });
    let mut bytes = module.finish();
    let body = wat::parse_str(
        r#"(module
            (import "env" "memory" (memory 1 100 shared))
            (func (export "value") (result i32) i32.const 7))"#,
    )
    .unwrap();
    bytes.extend_from_slice(&body[8..]);
    fs::write(&input, bytes).unwrap();
    let output = dir.join("output.wasm");
    let result = instrument(&input, &output, &[], None);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = fs::read(&output).unwrap();
    for section in ["kandelo.wpk_fork.resume_header", "kandelo.wpk_fork.resume_map"] {
        assert!(has_custom_section(&output, section), "{section}");
    }
}

#[test]
fn modules_outside_fork_are_written_back_unchanged() {
    let dir = TempDir::new("plain");
    let input = dir.join("input.wasm");
    let bytes = wat::parse_str(PLAIN_WAT).unwrap();
    fs::write(&input, &bytes).unwrap();
    let output = dir.join("output.wasm");
    // A wasm-opt that cannot run proves the pass was not attempted.
    let result = instrument(&input, &output, &[], Some("/nonexistent/wasm-opt"));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(output).unwrap(), bytes);
}

#[test]
fn missing_wasm_opt_fails_loudly() {
    let dir = TempDir::new("missing");
    let input = dir.join("input.wasm");
    fs::write(&input, wat::parse_str(FORK_WAT).unwrap()).unwrap();
    let output = dir.join("output.wasm");
    let result = instrument(&input, &output, &["--resume", "replay"], Some("/nonexistent/wasm-opt"));
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("Binaryen is required"), "{stderr}");
}
