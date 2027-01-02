#![cfg(feature = "grouped-memory")]
//! What a JavaScript host gets of a program.

use serde_json::{Value, json};
use wasm_artifact::host_facts::judge;
use wasm_posix_program_abi::program_extensions::loader_v3 as loader;

fn facts(wat: &str) -> Value {
    serde_json::from_str(&judge(&wat::parse_str(wat).unwrap(), None)).unwrap()
}

#[test]
fn imports_keep_their_order_kinds_and_exact_types() {
    let facts = facts(r#"(module
        (type $s (struct))
        (import "env" "memory" (memory i64 1 2 shared))
        (import "m" "a" (func (param i64 externref (ref $s)) (result i32)))
        (import "m" "g\"\n\\\u{e9}" (global (mut i64)))
        (import "m" "b" (func (param i64 externref (ref $s)) (result i32)))
        (import "m" "t" (tag))
        (func (export "__abi_version") (result i32) i32.const 57))"#);
    assert_eq!(facts["ptrWidth"], 8);
    assert_eq!(facts["abi"], 57);
    assert_eq!(facts["failures"], json!([]));
    assert_eq!(facts["canFork"], false);
    assert_eq!(facts["imports"], json!([
        ["env", "memory", 2], ["m", "a", 0], ["m", "g\"\n\\\u{e9}", 3], ["m", "b", 0], ["m", "t", 4]]));
    assert_eq!(facts["signatures"], json!([[[0x7e, 0x6f, [0x64, 0, false]], [0x7f]]]));
    assert_eq!(facts["functions"], json!([0, 0]));
}

#[test]
fn what_the_kernel_refuses_is_refused_with_the_same_words() {
    let old = r#"(module (func (export "__abi_version") (result i32) i32.const 12))"#;
    assert_eq!(facts(old)["failures"], json!(["ABI 12, expected 57"]));
    let file = judge(b"#!/bin/sh\n", None);
    let file: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(file["failures"], json!(["not a WebAssembly module"]));
}

#[test]
fn the_contract_is_checked_when_it_is_given() {
    let program = wat::parse_str(r#"(module (func (export "__abi_version") (result i32) i32.const 57))"#).unwrap();
    let judged = |bytes: &[u8]| -> Value {
        serde_json::from_str(&judge(bytes, Some(&[1; 32]))).unwrap()
    };
    assert!(judged(&program)["failures"][0].as_str().unwrap().starts_with("the program has no digest of the program ABI"));
    let right = wasm_artifact::stamp_abi_contract(&program, &"01".repeat(32)).unwrap().unwrap();
    assert_eq!(judged(&right)["failures"], json!([]));
    let wrong = wasm_artifact::stamp_abi_contract(&program, &"02".repeat(32)).unwrap().unwrap();
    assert!(judged(&wrong)["failures"][0].as_str().unwrap().starts_with("the program was built for another version of Kandelo"));
    // A program for WASI has neither.
    assert_eq!(judged(&wat::parse_str("(module)").unwrap())["failures"], json!([]));
}

#[test]
fn a_program_may_import_from_env_only_what_a_host_supplies() {
    let failures = |imports: &str| facts(&format!(
        r#"(module {imports} (func (export "__abi_version") (result i32) i32.const 57))"#))["failures"].clone();
    assert_eq!(failures(r#"(import "env" "re_search" (func))"#),
        json!(["the program needs env.re_search, which this version of Kandelo does not provide. Build it again, or install a current copy."]));
    // Programs of ABI 56 and before.
    for retired in ["__kandelo_fork_frame_reserve", "__kandelo_fork_boundary", "__kandelo_fork_resume_peek"] {
        assert_ne!(failures(&format!(r#"(import "env" "{retired}" (func))"#)), json!([]), "{retired}");
    }
    let named = |imports: &str| failures(imports)[0].as_str().unwrap().split(", which").next().unwrap().to_owned();
    assert_eq!(named(r#"(import "env" "__wasm_dlopen_main" (global i32))"#), "the program needs env.__wasm_dlopen_main (a global)");
    let five: String = ["a", "b", "c", "d", "e"].map(|name| format!(r#"(import "env" "{name}" (func))"#)).concat();
    assert_eq!(named(&five), "the program needs env.a, env.b, env.c and 2 more");
    for accepted in [
        r#"(import "env" "memory" (memory 1)) (import "env" "__channel_base" (global (mut i32)))"#,
        r#"(import "kernel" "kernel_exit" (func (param i32)))"#,
        r#"(import "wasi_snapshot_preview1" "proc_exit" (func (param i32))) (import "env" "anything" (func))"#,
    ] {
        assert_eq!(failures(accepted), json!([]), "{accepted}");
    }
    let library = r#"(module (@custom "dylink.0" (before first) "") (import "env" "re_search" (func)))"#;
    assert_eq!(facts(library)["failures"], json!([]));
}

#[test]
fn the_kernel_reaches_the_memory_of_a_wasi_program() {
    let failures = |rest: &str| facts(&format!(
        r#"(module (import "wasi_snapshot_preview1" "proc_exit" (func (param i32))) {rest})"#))["failures"].clone();
    for accepted in ["", r#"(import "env" "memory" (memory 1 2 shared))"#] {
        assert_eq!(failures(accepted), json!([]), "{accepted}");
    }
    let own = ["(memory 1)", "(memory 1 2 shared)", r#"(memory (export "memory") 1)"#];
    for refused in own.into_iter().chain([r#"(import "env" "memory" (memory 1))"#]) {
        assert_eq!(failures(refused), json!(["the program is a WASI program whose memory the kernel cannot reach. \
            Build it again with --import-memory and --shared-memory."]), "{refused}");
    }
}

#[test]
fn a_host_learns_what_to_prepare() {
    let of = |imports: &str| facts(&format!("(module {imports})"));
    assert_eq!(of("")["loadsLibraries"], json!(false));
    let loads = of(&format!(r#"(import "{}" "{}" (func (param i32 i32 i32) (result i32)))"#, loader::MODULE, loader::IMPORT));
    assert_eq!((&loads["loadsLibraries"], &loads["suspendsContinuations"]), (&json!(true), &json!(false)));
    let fibers = r#"(import "kandelo.continuation-resume.v3" "x" (func))"#;
    assert_eq!(of(fibers)["resumesContinuationsAlone"], true);
    assert_eq!(of(fibers)["suspendsContinuations"], true);
    let both = of(&format!(r#"{fibers} (import "kandelo.fork-resume.v1" "y" (func))"#));
    assert_eq!((&both["resumesContinuationsAlone"], &both["suspendsContinuations"]), (&json!(false), &json!(true)));
}

#[test]
fn a_program_for_a_memory_group_is_judged_as_one() {
    let import = r#"(import "kandelo.memory-group.v3" "memory" (memory 1 2 shared))"#;
    let undeclared = facts(&format!("(module {import})"));
    assert_eq!(undeclared["grouped"], false);
    assert!(undeclared["failures"][0].as_str().unwrap().contains("unsupported required program extension"));
    let declared = facts(&format!(
        r#"(module (@custom "{}" "{{}}") {import})"#,
        wasm_posix_program_abi::program_extensions::memory_group_v3::SECTION));
    assert_eq!(declared["grouped"], true);
    assert!(!declared["failures"].to_string().contains("unsupported required program extension"), "{declared}");
}
