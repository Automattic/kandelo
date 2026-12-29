//! What a link does with a program that imports an instrumentation seed,
//! by link target (`kandelo_cc::driver::LinkTarget`). A fake clang "links" a
//! fixed module and schedules the real Binaryen `wasm-opt` (on PATH, as in
//! scripts/dev-shell.sh).
#![cfg(unix)]

use kandelo_cc::driver::{LinkTarget, TempDir, run_compiler_driver};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// A program as wasm-ld writes it for a fork-capable link: it imports the
/// kernel's fork entry.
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

/// A program that never forks, as wasm-ld writes it: libc's syscall glue
/// imports the checkpoint entry.
const CHECKPOINT_WAT: &str = r#"
(module
  (import "kandelo.checkpoint.v1" "__kandelo_checkpoint_unwind_v1" (func $unwind))
  (import "kandelo.checkpoint.v1" "__kandelo_checkpoint_covered_v1" (func $covered (result i32)))
  (memory 1)
  (func $syscall (if (call $covered) (then (call $unwind))))
  (func (export "_start") (call $syscall)))
"#;

const PLAIN_WAT: &str = r#"
(module
  (memory 1)
  (func (export "_start")))
"#;

const ABI_CONTRACT: [u8; 32] = [7; 32];

const GUEST: LinkTarget = LinkTarget::Guest {
    defer_fork_executables: false,
};

const CROSS: LinkTarget = LinkTarget::Cross {
    defer_checkpoint_executables: false,
};

const DEFERRED_CROSS: LinkTarget = LinkTarget::Cross {
    defer_checkpoint_executables: true,
};

fn real_wasm_opt() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("wasm-opt"))
        .find(|path| path.is_file())
        .expect("Binaryen's wasm-opt on PATH (run inside scripts/dev-shell.sh)")
}

fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A directory with a fake clang that "links" `module` and a `wasm-opt`
/// that records each run and then runs the real one. With `optimized`, the
/// trace schedules clang's post-link wasm-opt, as clang does at -O1 and up.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new(module: &str, optimized: bool) -> Fixture {
        let dir = TempDir::new("kandelo-cc-fork-link-").unwrap();
        let bin = dir.path();
        std::fs::write(bin.join("linked.wasm"), wat::parse_str(module).unwrap()).unwrap();
        script(
            bin,
            "clang",
            &format!(
                r#"#!/bin/sh
bin=$(dirname "$0")
out=; prev=; trace=0; held=0
for arg in "$@"; do
  [ "$prev" = -o ] && out=$arg
  [ "$arg" = "-###" ] && trace=1
  [ "$arg" = --no-wasm-opt ] && held=1
  prev=$arg
done
if [ "$trace" = 1 ]; then
  printf ' "%s/wasm-ld" "main.o" "-o" "%s"\n' "$bin" "$out" >&2
  [ {optimized} = 1 ] && [ "$held" = 0 ] && printf ' "%s/wasm-opt" "-O2" "%s" "-o" "%s"\n' "$bin" "$out" "$out" >&2
  exit 0
fi
cp "$bin/linked.wasm" "$out"
"#,
                optimized = u8::from(optimized)
            ),
        );
        script(
            bin,
            "wasm-opt",
            &format!(
                "#!/bin/sh\necho run >> \"$(dirname \"$0\")/wasm-opt.runs\"\nexec '{}' \"$@\"\n",
                real_wasm_opt().display()
            ),
        );
        Fixture { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Link `out.wasm` for `target` and return it.
    fn link(&self, target: LinkTarget) -> Vec<u8> {
        let output = self.path("out.wasm");
        let status = run_compiler_driver(
            self.path("clang").to_str().unwrap(),
            &["main.o".to_string(), "-o".into(), output.to_str().unwrap().into()],
            true,
            Some(&ABI_CONTRACT),
            target,
        )
        .unwrap();
        assert_eq!(status, 0);
        std::fs::read(output).unwrap()
    }

    fn wasm_opt_runs(&self) -> usize {
        std::fs::read_to_string(self.path("wasm-opt.runs"))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }
}

fn has_custom_section(bytes: &[u8], name: &str) -> bool {
    wasmparser::Parser::new(0).parse_all(bytes).any(|payload| {
        matches!(payload, Ok(wasmparser::Payload::CustomSection(section)) if section.name() == name)
    })
}

const CAPABILITIES: &str = "kandelo.wpk_fork.capabilities";

/// What a guest link writes is what scripts/run-wasm-fork-instrument.sh
/// makes of what the deferring cross link writes (the library pipeline the
/// CLI runs; crates/fork-instrument/tests/cli_post_optimize.rs checks the
/// CLI writes the same bytes as it).
fn assert_guest_link_is_the_instrumented_cross_link(module: &str, optimized: bool) {
    let fixture = Fixture::new(module, optimized);
    let cross = fixture.link(DEFERRED_CROSS);
    assert!(!has_custom_section(&cross, CAPABILITIES));
    assert_eq!(fixture.wasm_opt_runs(), 0, "a cross link leaves the program unoptimized");
    let guest = fixture.link(GUEST);
    // The instrumenter's output is final: its resume map names offsets in it.
    assert_eq!(fixture.wasm_opt_runs(), 0);
    assert!(has_custom_section(&guest, CAPABILITIES), "the guest link is instrumented");
    assert!(has_custom_section(&guest, "kandelo.abi.contract"));
    let expected = fork_instrument::pipeline::prepare_executable(&cross).unwrap();
    assert_eq!(guest, expected);
}

#[test]
fn a_guest_link_instruments_an_optimized_fork_capable_program() {
    assert_guest_link_is_the_instrumented_cross_link(FORK_WAT, true);
}

#[test]
fn a_guest_link_instruments_an_unoptimized_fork_capable_program() {
    assert_guest_link_is_the_instrumented_cross_link(FORK_WAT, false);
}

#[test]
fn a_guest_link_instruments_a_program_that_imports_only_the_checkpoint_entry() {
    assert_guest_link_is_the_instrumented_cross_link(CHECKPOINT_WAT, true);
}

#[test]
fn a_cross_link_instruments_a_program_that_imports_only_the_checkpoint_entry() {
    for optimized in [false, true] {
        let fixture = Fixture::new(CHECKPOINT_WAT, optimized);
        let cross = fixture.link(CROSS);
        assert!(has_custom_section(&cross, CAPABILITIES), "optimized: {optimized}");
        assert_eq!(fixture.wasm_opt_runs(), 0, "optimized: {optimized}");
        assert_eq!(fixture.link(GUEST), cross, "optimized: {optimized}");
    }
}

/// The provider's link symbols trap until the instrumenter replaces them, so
/// a program that uses it must be instrumented even though it cannot fork.
/// This one has only the first symbol: the instrumenter's refusal shows that
/// the link handed it over.
#[test]
fn a_guest_link_instruments_a_program_with_continuations_that_cannot_fork() {
    let module = r#"(module
      (memory 1)
      (func (export "__kandelo_local_continuation_dispatch_v2")
        (param i32 i32 i32 i32 i32 i32) (result i32) unreachable)
      (func (export "_start")))"#;
    let fixture = Fixture::new(module, true);
    fixture.link(DEFERRED_CROSS);
    assert_eq!(fixture.wasm_opt_runs(), 0, "the placeholders stay out of Binaryen's reach");
    let output = fixture.path("out.wasm");
    let error = run_compiler_driver(
        fixture.path("clang").to_str().unwrap(),
        &["main.o".to_string(), "-o".into(), output.to_str().unwrap().into()],
        true,
        Some(&ABI_CONTRACT),
        GUEST,
    )
    .unwrap_err();
    assert!(error.contains("missing local continuation link symbol"), "{error}");
    assert!(!output.exists(), "a program that would trap is not left behind");
}

#[test]
fn a_cross_link_leaves_a_fork_capable_program_for_the_package_installer() {
    let fixture = Fixture::new(FORK_WAT, true);
    let cross = fixture.link(CROSS);
    let linked = std::fs::read(fixture.path("linked.wasm")).unwrap();
    let hashed = kandelo_cc::wasm::with_code_hash_section(&linked).unwrap().unwrap();
    let stamped = kandelo_cc::wasm::with_abi_contract_section(&hashed, &ABI_CONTRACT)
        .unwrap()
        .unwrap();
    assert_eq!(cross, stamped, "as wasm-ld wrote it, with its code hash and ABI contract");
}

#[test]
fn deferring_leaves_a_guest_link_as_the_cross_link_leaves_it() {
    for module in [FORK_WAT, CHECKPOINT_WAT] {
        let fixture = Fixture::new(module, true);
        let cross = fixture.link(DEFERRED_CROSS);
        let deferred = fixture.link(LinkTarget::Guest {
            defer_fork_executables: true,
        });
        assert_eq!(deferred, cross);
        assert_eq!(fixture.wasm_opt_runs(), 0);
    }
}

/// A program that loads plugins is instrumented for them in a guest link even
/// if it cannot fork. That records code offsets, so optimizing comes first.
#[test]
fn a_guest_link_optimizes_a_plugin_host_that_cannot_fork_before_preparing_it() {
    let host = |imports: &str| {
        format!(
            r#"(module
              (import "kandelo.loader.v3" "__kandelo_map_module_v3"
                (func $map (param i32 i32 i32) (result i32)))
              {imports}
              (import "env" "memory" (memory 1 2 shared))
              (@custom "target_features" "\01+\07atomics")
              (func $unused (param i32) (result i32) (local.get 0))
              (func (export "_start")
                (drop (call $map (i32.load (i32.const 0)) (i32.const 0) (i32.const 0)))))"#
        )
    };
    let plain = host("");
    for (optimized, runs) in [(true, 1), (false, 0)] {
        let fixture = Fixture::new(&plain, optimized);
        let guest = fixture.link(GUEST);
        assert_eq!(fixture.wasm_opt_runs(), runs, "optimized: {optimized}");
        assert!(has_custom_section(&guest, "kandelo.wpk_fork.resume_map"));
        assert!(has_custom_section(&guest, "kandelo.abi.contract"));
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(&guest)
            .unwrap();
    }
    let forking = host(r#"(import "kernel" "kernel_fork" (func $fork (result i32)))"#);
    let fixture = Fixture::new(&forking, true);
    fixture.link(GUEST);
    assert_eq!(fixture.wasm_opt_runs(), 0, "a host that can fork keeps its code as linked");
}

#[test]
fn a_guest_link_of_a_program_that_cannot_fork_is_the_cross_link() {
    for optimized in [false, true] {
        let fixture = Fixture::new(PLAIN_WAT, optimized);
        let cross = fixture.link(CROSS);
        let runs = fixture.wasm_opt_runs();
        let guest = fixture.link(GUEST);
        assert_eq!(guest, cross, "optimized: {optimized}");
        assert!(!has_custom_section(&guest, CAPABILITIES));
        // Only clang's own post-link job, once per link.
        assert_eq!(fixture.wasm_opt_runs(), 2 * runs, "optimized: {optimized}");
    }
}

#[test]
fn the_defer_setting_is_1_or_unset() {
    use kandelo_cc::driver::defers_instrumentation;
    assert!(!defers_instrumentation(None).unwrap());
    assert!(!defers_instrumentation(Some("")).unwrap());
    assert!(defers_instrumentation(Some("1")).unwrap());
    for value in ["0", "yes", "true"] {
        let error = defers_instrumentation(Some(value)).unwrap_err();
        assert!(error.contains("KANDELO_CC_DEFER_FORK_INSTRUMENTATION"), "{error}");
    }
}
