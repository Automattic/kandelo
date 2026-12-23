//! Guest-local continuations on the SDK provider's link protocol
//! (`fixtures/sdk_continuation.wat`). One transform instruments a program for
//! fork and continuations. A program that cannot fork gets the continuations
//! alone, and they must behave the same. A fork-capable program's child must
//! be able to resume a continuation its parent suspended.
fn fixture(fork: bool) -> String {
    let source = include_str!("fixtures/sdk_continuation.wat");
    if fork {
        source.replacen(
            "(module\n",
            "(module\n  (import \"kernel\" \"kernel_fork\" (func (param i32) (result i32)))\n",
            1,
        )
    } else {
        source.to_owned()
    }
}

fn instrument(source: &str) -> anyhow::Result<Vec<u8>> {
    fork_instrument::instrument(&wat::parse_str(source).unwrap(), &fork_instrument::Options::replay())
}

/// Runs `fixtures/sdk_continuation.mjs`; see it for the scenario.
fn run(bytes: &[u8], scenario: &str) {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("program.wasm"), bytes).unwrap();
    std::fs::write(
        directory.path().join("transit.wasm"),
        wat::parse_str("(module (table (export \"transit\") 128 anyref))").unwrap(),
    )
    .unwrap();
    for (name, contents) in [
        ("test.mjs", include_str!("fixtures/sdk_continuation.mjs")),
        (
            "table_record_host.cjs",
            include_str!("fixtures/table_record_host.cjs"),
        ),
        (
            "gc_recipe_host.mjs",
            include_str!("fixtures/gc_recipe_host.mjs"),
        ),
        (
            "exception_recipe_host.cjs",
            include_str!("fixtures/exception_recipe_host.cjs"),
        ),
    ] {
        std::fs::write(directory.path().join(name), contents).unwrap();
    }
    let result = std::process::Command::new("node")
        .arg(directory.path().join("test.mjs"))
        .arg(scenario)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{scenario}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn forked_child_resumes_a_continuation_suspended_holding_references() {
    run(&instrument(&fixture(true)).unwrap(), "fork");
}

#[test]
fn local_capture_keeps_its_compiler_stack_reserved_during_frame_transport() {
    check_capture_stack_reservation(true);
}

#[test]
fn capture_without_fork_keeps_its_compiler_stack_reserved_during_frame_transport() {
    check_capture_stack_reservation(false);
}

fn check_capture_stack_reservation(fork: bool) {
    let params = " i64".repeat(34);
    let operands = "i32.const 0 i64.load ".repeat(34);
    let source = fixture(fork)
        .replace("(i32.const 1) func $body", "(i32.const 1) func $entry_body")
        .replace(
            "  (func $body (type $entry)",
            &format!(
                "  (func $entry_body (type $entry) local.get 0 call $body)\n  \
                 (func $suspend_with_args (param{params}) call $suspend)\n  \
                 (func $body (type $entry)"
            ),
        )
        .replace(
            "    call $suspend\n    local.get $object call $same",
            &format!(
                "    global.get $__stack_pointer i32.const 64 i32.sub global.set $__stack_pointer\n    \
                 {operands} call $suspend_with_args\n    local.get $object call $same"
            ),
        )
        .replace(
            "    local.get $size i32.const 24 i32.add call $allocate local.tee $node",
            "    global.get $__stack_pointer i32.const 0x40008 i32.load i32.eq call $require\n    \
             local.get $size i32.const 24 i32.add call $allocate local.tee $node",
        );
    run(&instrument(&source).unwrap(), if fork { "fork" } else { "local" });
}

#[test]
fn program_without_fork_keeps_references_and_exceptions_across_suspends() {
    run(&instrument(&fixture(false)).unwrap(), "local");
}

/// Each continuation keeps its own frames and stack while they share the
/// module's globals.
#[test]
fn two_suspended_continuations_resume_in_turn() {
    for fork in [true, false] {
        run(&instrument(&fixture(fork)).unwrap(), "interleaved");
    }
}

/// A suspend in a tail call leaves the caller no frame to save.
///
/// This replays only a program without fork. With fork, replay calls such a
/// caller again from its start (docs/fork-instrumentation.md). `host/test/local-continuation.test.ts` covers both on demand.
#[test]
fn continuation_suspends_in_a_tail_call() {
    run(&instrument(&fixture(false)).unwrap(), "tail");
}

/// What instrumentation adds to `source`: import and export names, then
/// custom sections. LLVM's `target_features` lists what the output uses.
fn added(source: &[u8], options: &fork_instrument::Options) -> [Vec<String>; 3] {
    let surface = |bytes: &[u8]| {
        let mut names = [Vec::new(), Vec::new(), Vec::new()];
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            match payload.unwrap() {
                wasmparser::Payload::ImportSection(section) => names[0].extend(
                    section.into_imports().map(|import| import.unwrap().name.to_owned()),
                ),
                wasmparser::Payload::ExportSection(section) => names[1].extend(
                    section.into_iter().map(|export| export.unwrap().name.to_owned()),
                ),
                wasmparser::Payload::CustomSection(section) => {
                    names[2].push(section.name().to_owned());
                }
                _ => {}
            }
        }
        names
    };
    let before = surface(source);
    let mut after = surface(&fork_instrument::instrument(source, options).unwrap());
    for (after, before) in after.iter_mut().zip(&before) {
        after.retain(|name| !before.contains(name) && name != "target_features");
    }
    after
}

/// A program that cannot fork carries nothing for fork: no controls, frame
/// imports, module state or reference recipes.
#[test]
fn program_without_fork_has_no_fork_surface() {
    use wasm_posix_program_abi::{abi, program_extensions::continuation_resume_v1 as resume};
    let source = wat::parse_str(fixture(false)).unwrap();
    assert_eq!(
        added(&source, &fork_instrument::Options::replay()),
        [vec![], vec![], Vec::<String>::new()]
    );
    // On demand, the host generates the resume code, so it needs the site
    // import and what generated code reads and calls.
    let [imports, mut exports, mut sections] = added(&source, &Default::default());
    assert_eq!(imports, [resume::SITES]);
    exports.retain(|name| !name.starts_with(abi::WPK_FORK_RESUME_GLOBAL_EXPORT_PREFIX));
    exports.sort();
    assert!(exports.contains(&resume::SITES_TABLE.to_owned()));
    assert!(exports.contains(&abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT.to_owned()));
    assert!(
        exports.iter().all(|name| !name.starts_with("wpk_fork_")
            && !name.starts_with("__wpk_fork_ref")
            && !name.starts_with("__wpk_fork_module")),
        "{exports:?}"
    );
    sections.sort();
    assert_eq!(
        sections,
        [abi::WPK_FORK_RESUME_HEADER_SECTION, abi::WPK_FORK_RESUME_MAP_SECTION]
    );
}

/// Its fork-free output still says that it was instrumented.
#[test]
fn an_instrumented_program_without_fork_is_not_instrumented_again() {
    let options = Default::default();
    let source = wat::parse_str(fixture(false)).unwrap();
    let once = fork_instrument::instrument(&source, &options).unwrap();
    let error = format!("{:#}", fork_instrument::instrument(&once, &options).unwrap_err());
    assert!(error.contains("already contains wasm-fork-instrument metadata"), "{error}");
}

#[test]
fn continuations_in_a_side_module_are_refused() {
    let source = fixture(false).replacen("(module\n", "(module\n  (@custom \"dylink.0\" (before first) \"\")\n", 1);
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("not supported in a side module"), "{error}");
}

/// A dispatcher with another link name belongs to another provider.
#[test]
fn unknown_link_protocol_is_refused() {
    let source = fixture(false).replacen("continuation_dispatch_v2", "continuation_dispatch", 1);
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("dispatch_v2"), "{error}");
}

#[test]
fn reserved_link_symbols_are_refused() {
    let source = fixture(true).replacen(
        "(func $seven (type $seven_type)",
        "(func $seven (export \"__kandelo_local_continuation_enter_v3\") (type $seven_type)",
        1,
    );
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("enter_v3 is reserved"), "{error}");
    let source = fixture(true).replacen(
        "(func $seven (type $seven_type)",
        "(func $seven (export \"__kandelo_local_continuation_decode_funcref\") (type $seven_type)",
        1,
    );
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("decode_funcref is reserved"), "{error}");
}

/// A provider built for another contract fails with the symbol's name.
#[test]
fn provider_signature_mismatch_is_refused() {
    for fork in [true, false] {
        let source = fixture(fork).replacen(
            "(func (export \"__kandelo_local_continuation_resume_peek\") (param i32) (result i32)",
            "(func (export \"__kandelo_local_continuation_resume_peek\") (param i32 i32) (result i32)",
            1,
        );
        let error = format!("{:#}", instrument(&source).unwrap_err());
        assert!(error.contains("resume_peek"), "fork {fork}: {error}");
    }
    // Only generated code calls dispatch_finish, so the module stays valid.
    for fork in [true, false] {
        let source = fixture(fork).replacen(
            "(param $suspended i32)\n",
            "(param $suspended i32) (param i32)\n",
            1,
        );
        let error = format!("{:#}", instrument(&source).unwrap_err());
        assert!(
            error.contains("__kandelo_local_continuation_dispatch_finish has type"),
            "fork {fork}: {error}"
        );
    }
}

/// The report entry points see the program as instrumentation does, and no
/// link symbol reaches the output.
#[test]
fn link_symbols_are_consumed_before_fork_instrumentation() {
    let source = fixture(true)
        .replacen("(import \"kernel\" \"kernel_fork\" (func ", "(import \"kernel\" \"kernel_fork\" (func $process_fork ", 1)
        .replacen("    local.get 0 call $child", "    i32.const 0 call $process_fork drop\n    local.get 0 call $child", 1);
    let raw = wat::parse_str(&source).unwrap();
    let options = Default::default();
    assert!(!fork_instrument::analyze(&raw, &options).unwrap().fork_path.is_empty());
    assert!(!fork_instrument::sink_report(&raw, &options).unwrap().instrumented.is_empty());
    let instrumented = fork_instrument::instrument(&raw, &options).unwrap();
    let scan = fork_instrument::streaming::scan(&instrumented).unwrap();
    assert!(scan.exports.iter().any(|(name, _, _)| name == "wpk_fork_state"));
    assert!(
        scan.exports
            .iter()
            .all(|(name, _, _)| !name.starts_with("__kandelo_local_continuation_"))
    );
}
