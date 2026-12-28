#![cfg(feature = "grouped-memory")]
//! What a JavaScript host gets of a program.

use serde_json::{Value, json};
use wasm_artifact::host_facts::judge;
use wasm_posix_program_abi::program_extensions::loader_v3 as loader3;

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
        (func (export "__abi_version") (result i32) i32.const 56))"#);
    assert_eq!(facts["ptrWidth"], 8);
    assert_eq!(facts["abi"], 56);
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
    assert_eq!(facts(old)["failures"], json!(["ABI 12, expected 56"]));
    let file = judge(b"#!/bin/sh\n", None);
    let file: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(file["failures"], json!(["not a WebAssembly module"]));
}

#[test]
fn the_contract_is_checked_when_it_is_given() {
    let program = wat::parse_str(r#"(module (func (export "__abi_version") (result i32) i32.const 56))"#).unwrap();
    let judged = |bytes: &[u8]| -> Value {
        serde_json::from_str(&judge(bytes, Some(&[1; 32]))).unwrap()
    };
    assert_eq!((&judged(&program)["contractMissing"], &judged(&program)["failures"]), (&json!(true), &json!([])));
    let right = wasm_artifact::stamp_abi_contract(&program, &"01".repeat(32)).unwrap().unwrap();
    assert_eq!((&judged(&right)["contractMissing"], &judged(&right)["failures"]), (&json!(false), &json!([])));
    let wrong = wasm_artifact::stamp_abi_contract(&program, &"02".repeat(32)).unwrap().unwrap();
    assert!(judged(&wrong)["failures"][0].as_str().unwrap().starts_with("the program was built for another version of Kandelo"));
}

#[test]
fn a_program_may_import_from_env_only_what_a_host_supplies() {
    let failures = |imports: &str| facts(&format!(
        r#"(module {imports} (func (export "__abi_version") (result i32) i32.const 56))"#))["failures"].clone();
    assert_eq!(failures(r#"(import "env" "re_search" (func))"#),
        json!(["the program needs env.re_search, which this version of Kandelo does not provide. Build it again, or install a current copy."]));
    let named = |imports: &str| failures(imports)[0].as_str().unwrap().split(", which").next().unwrap().to_owned();
    assert_eq!(named(r#"(import "env" "__wasm_dlopen_main" (global i32))"#), "the program needs env.__wasm_dlopen_main (a global)");
    let five: String = ["a", "b", "c", "d", "e"].map(|name| format!(r#"(import "env" "{name}" (func))"#)).concat();
    assert_eq!(named(&five), "the program needs env.a, env.b, env.c and 2 more");
    for accepted in [
        r#"(import "env" "memory" (memory 1)) (import "env" "__channel_base" (global (mut i32)))"#,
        r#"(import "env" "__wpk_fork_boundary" (func))"#,
        r#"(import "kernel" "kernel_exit" (func (param i32)))"#,
        r#"(import "wasi_snapshot_preview1" "proc_exit" (func (param i32))) (import "env" "anything" (func))"#,
    ] {
        assert_eq!(failures(accepted), json!([]), "{accepted}");
    }
    let library = r#"(module (@custom "dylink.0" (before first) "") (import "env" "re_search" (func)))"#;
    assert_eq!(facts(library)["failures"], json!([]));
}

#[test]
fn a_host_learns_what_to_prepare() {
    let of = |imports: &str| facts(&format!("(module {imports})"));
    assert_eq!(of("")["loader"], Value::Null);
    let loader = of(&format!(r#"(import "{}" "{}" (func (param i32 i32 i32) (result i32)))"#, loader3::MODULE, loader3::IMPORT));
    assert_eq!((&loader["loader"], &loader["suspendsContinuations"]), (&json!(3), &json!(false)));
    let fibers = r#"(import "kandelo.continuation-resume.v3" "x" (func))"#;
    assert_eq!(of(fibers)["resumesContinuationsAlone"], true);
    assert_eq!(of(fibers)["suspendsContinuations"], true);
    let both = of(&format!(r#"{fibers} (import "kandelo.fork-resume.v1" "y" (func))"#));
    assert_eq!((&both["resumesContinuationsAlone"], &both["suspendsContinuations"]), (&json!(false), &json!(true)));
}

#[test]
fn a_host_learns_what_a_program_was_linked_against() {
    // The header (docs/program-extensions.md), then the text.
    let program = |run_path: u32, names: &str| {
        let words = [u32::from_le_bytes(*b"KDL1"), 40, 1, 0, run_path, 0];
        let segment: String = words.iter().flat_map(|word| word.to_le_bytes()).map(|byte| format!("\\{byte:02x}")).collect();
        let module = wat::parse_str(format!(
            r#"(module (memory 1) (@custom "kandelo.dynlink" "{names}") (data "other")
                (data (i32.const 64) "{segment}$ORIGIN/lib:/opt\00"))"#)).unwrap();
        [module.clone(), wasm_artifact::condense::condense(&module[..]).unwrap()].map(|module| {
            let facts: Value = serde_json::from_str(&judge(&module, None)).unwrap();
            (facts["linked"].clone(), facts["runPath"].clone())
        })
    };
    let expected = (json!(["liba.so", "libb.so"]), json!(["$ORIGIN/lib:/opt"]));
    assert_eq!(program(24, "liba.so\\00libb.so\\00"), [expected.clone(), expected]);
    assert_eq!(program(0, "liba.so\\00")[1], (json!(["liba.so"]), json!([])));
    assert_eq!(program(4000, "liba.so\\00")[1], (json!(["liba.so"]), json!([])));
    assert_eq!(program(24, "")[1], (json!([]), json!([])));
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
