//! Saved frames that hold references, exceptions and guarded tables, resumed
//! in Node by generated code. `crates/fork-resume/tests` does the same under
//! Wasmtime for frames of numbers and function references.
#[path = "support/resume.rs"]
mod resume;

/// Runs `fixtures/resume_scenarios.mjs`; see it for `scenario`.
fn scenarios(source: &str, wide: bool, depth: usize, scenario: &str) {
    let source = source
        .replace("@MEMORY_TYPE@", if wide { "i64" } else { "" })
        .replace("@POINTER@", if wide { "i64" } else { "i32" });
    resume::run(
        &wat::parse_str(source).unwrap(),
        depth,
        include_str!("fixtures/resume_scenarios.mjs"),
        &[if wide { "1" } else { "0" }, scenario],
    );
}

/// Exceptions, GC objects, a tail call through a guarded table, function and
/// host references, and enough operands for scratch storage, in two frames.
#[test]
fn references_of_every_kind_survive_in_two_frames() {
    let fixture = include_str!("fixtures/streaming_provider_activation.wat");
    for wide in [false, true] {
        for scratch in [false, true] {
            let count = if scratch { 40 } else { 0 };
            let source = fixture
                .replace("@WIDTH@", "@MEMORY_TYPE@")
                .replace("@WIDE_PARAMETERS@", &" i64".repeat(count))
                .replace("@WIDE_ARGUMENTS@", &" global.get $operand".repeat(count));
            scenarios(
                &source,
                wide,
                2,
                r#"{"prepare": "prepare", "verify": "verify_roots", "runs": [["token"]]}"#,
            );
        }
    }
}

/// A fork inside a `try_table` and one after its handler, for each arm.
#[test]
fn scalar_catches_keep_their_arm_and_payload() {
    let fork = "i32.const 3 call $fork local.set $fork_result";
    for wide in [false, true] {
        for catch_ref in [false, true] {
            for typed in [false, true] {
                for inside in [false, true] {
                    for nested in [false, true] {
                        let source = include_str!("fixtures/streaming_catches.wat")
                            .replace("@CATCH@", if catch_ref { "catch_ref" } else { "catch" })
                            .replace(
                                "@EXCEPTION_RESULT@",
                                if catch_ref { "(ref exn)" } else { "" },
                            )
                            .replace("@DROP_EXCEPTION@", if catch_ref { "drop" } else { "" })
                            .replace(
                                "@TRY_ARGUMENTS@",
                                if typed { "i64.const 77 local.get $mode" } else { "" },
                            )
                            .replace(
                                "@TRY_PARAMETERS@",
                                if typed { "(param i64 i32)" } else { "" },
                            )
                            .replace("@DROP_TRY_PARAMETERS@", if typed { "drop drop" } else { "" })
                            .replace("@INSIDE_FORK@", if inside { fork } else { "" })
                            .replace("@AFTER_FORK@", if inside { "" } else { fork })
                            .replace(
                                "@NESTED_TRY@",
                                if nested {
                                    "block $nested_handler try_table (catch $nested $nested_handler) nop end end"
                                } else {
                                    ""
                                },
                            );
                        scenarios(&source, wide, 1, r#"{"runs": [[0], [1], [2]]}"#);
                    }
                }
            }
        }
    }
}

/// Entering a `try_table` again forgets what it caught in an earlier
/// iteration, so the frame of a later fork does not save it.
#[test]
fn reentering_a_try_retires_the_previous_iterations_catch() {
    for wide in [false, true] {
        for (kind, result, handle) in [
            ("catch $jump $handler", "(result i32)", ""),
            ("catch_ref $jump $handler", "(result i32 (ref exn))", "drop"),
            ("catch_all $handler", "", "i32.const 99"),
            ("catch_all_ref $handler", "(result (ref exn))", "drop i32.const 99"),
        ] {
            let source = include_str!("fixtures/streaming_catch_loop.wat")
                .replace("@CATCH_CLAUSE@", kind)
                .replace("@HANDLER_RESULT@", result)
                .replace("@HANDLE_EXCEPTION@", handle);
            scenarios(&source, wide, 1, r#"{"runs": [[0]]}"#);
        }
    }
}

/// Two caught exceptions, each held twice, across three forks in nested loops.
/// Both aliases of each must stay one exception.
#[test]
fn nested_reentry_preserves_live_exception_aliases() {
    for wide in [false, true] {
        for (outer_tagged, inner_tagged) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let mut source =
                include_str!("fixtures/streaming_catch_reentry_aliases.wat").to_owned();
            for (region, tagged) in [("OUTER", outer_tagged), ("INNER", inner_tagged)] {
                source = source
                    .replace(
                        &format!("@{region}_RESULTS@"),
                        if tagged {
                            "(result v128 externref (ref exn))"
                        } else {
                            "(result (ref exn))"
                        },
                    )
                    .replace(
                        &format!("@{region}_CLAUSE@"),
                        &if tagged {
                            format!("catch_ref ${}", region.to_lowercase())
                        } else {
                            "catch_all_ref".into()
                        },
                    )
                    .replace(
                        &format!("@{region}_DROP_PAYLOAD@"),
                        if tagged { "drop drop" } else { "" },
                    );
            }
            scenarios(&source, wide, 1, r#"{"runs": [[0]]}"#);
        }
    }
}

/// Every catch clause over a payload that needs an exception recipe, and one
/// that catches the host's own exception, with and without scratch storage.
#[test]
fn complete_exception_recipes_survive_a_fork() {
    let read = r#"
      local.get $mode i32.const 3 i32.eq
      if local.get $exception ref.as_non_null throw_ref end
      block $unpack (result v128 externref)
        try_table (catch $payload $unpack)
          local.get $exception ref.as_non_null throw_ref
        end
        unreachable
      end
      local.set $object local.set $vector
      local.get $vector i32x4.extract_lane 0
      local.get $object call $check i32.add"#;
    let clauses = [
        (
            "catch $payload",
            "(result v128 externref)",
            "local.set $object local.set $vector",
            "local.get $vector i32x4.extract_lane 0 local.get $object call $check i32.add",
        ),
        (
            "catch_ref $payload",
            "(result v128 externref (ref exn))",
            "local.set $exception drop drop",
            read,
        ),
        ("catch_all", "", "", "i32.const 42"),
        ("catch_all_ref", "(result (ref exn))", "local.set $exception", read),
    ];
    for wide in [false, true] {
        for (clause, results, capture, read) in clauses {
            for scratch in [false, true] {
                let prefix: String = (1..=40).map(|value| format!("i64.const {value}\n")).collect();
                let suffix = format!(
                    "local.set $result {} i32.wrap_i64 local.get $result i32.add",
                    "i64.add ".repeat(39)
                );
                let source = include_str!("fixtures/streaming_exception_catches.wat")
                    .replace("@CLAUSE@", clause)
                    .replace("@HANDLER_RESULTS@", results)
                    .replace("@CAPTURE_PAYLOAD@", capture)
                    .replace("@READ_PAYLOAD@", read)
                    .replace("@CARRY_PREFIX@", if scratch { &prefix } else { "" })
                    .replace("@CARRY_SUFFIX@", if scratch { &suffix } else { "" });
                let runs = if clause.starts_with("catch_all") {
                    r#"{"runs": [[0], [1], [2], [3]]}"#
                } else {
                    r#"{"runs": [[0], [1], [2]]}"#
                };
                scenarios(&source, wide, 1, runs);
            }
        }
    }
}

/// The recipe of a reference parameter, of two locals that hold the same
/// object, of a local known to be null, and of a typed function reference.
#[test]
fn reference_locals_keep_their_aliases_nulls_and_types() {
    let source = r#"(module
      (type $f (func (param i32) (result i32)))
      (import "h" "fork" (func $fork (type $f)))
      (import "h" "same" (func $same (param externref externref) (result i32)))
      (import "env" "memory" (memory @MEMORY_TYPE@ 4))
      (global $__stack_pointer (export "sp") (mut @POINTER@) (@POINTER@.const 65536))
      (func (export "root") (param externref) (result i32)
        local.get 0 ref.func $callee call $body)
      (func $body (param externref (ref $f)) (result i32) (local externref externref)
        local.get 0 local.set 2 ref.null extern local.set 3
        i32.const 1 call $fork drop
        local.get 2 local.get 0 call $same
        i32.const 5 local.get 1 call_ref $f i32.const 12 i32.eq i32.and
        local.get 3 ref.is_null i32.and
        ref.null extern local.set 2
        i32.const 2 call $fork drop
        local.get 2 ref.is_null i32.and)
      (elem declare func $callee)
      (func $callee (export "callee") (type $f) local.get 0 i32.const 7 i32.add))"#;
    for wide in [false, true] {
        scenarios(source, wide, 2, r#"{"runs": [["token"]]}"#);
    }
}
