//! Guest-local continuations on the SDK provider's link protocol
//! (`fixtures/sdk_continuation.wat`). A fork-capable program is instrumented
//! once for fork and continuations; a program that cannot fork keeps the
//! local-only lowering. Both must behave the same, and a fork-capable
//! program's child must be able to resume a continuation its parent
//! suspended.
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
fn run(bytes: &[u8], fork: bool) {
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
        .arg(if fork { "1" } else { "0" })
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "fork {fork}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn forked_child_resumes_a_continuation_suspended_holding_references() {
    run(&instrument(&fixture(true)).unwrap(), true);
}

#[test]
fn local_capture_keeps_its_compiler_stack_reserved_during_frame_transport() {
    check_capture_stack_reservation(true);
}

#[test]
fn local_only_capture_keeps_its_compiler_stack_reserved_during_frame_transport() {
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
    run(&instrument(&source).unwrap(), fork);
}

#[test]
fn program_without_fork_keeps_references_and_exceptions_across_suspends() {
    run(&instrument(&fixture(false)).unwrap(), false);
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
