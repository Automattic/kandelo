use wasm_artifact::launch_facts::{LaunchFacts, read_launch_facts};

fn read(source: &str) -> LaunchFacts {
    read_launch_facts(&wat::parse_str(source).unwrap()).unwrap()
}

const NOTHING: LaunchFacts = LaunchFacts {
    pointer_width: 4,
    minimum_pages: 0,
    maximum_pages: None,
    heap_base: None,
    thread_slots: None,
    tls: None,
};

#[test]
fn reads_everything_a_program_says() {
    let facts = read(
        r#"(module
            (import "env" "other" (global i32))
            (import "env" "memory" (memory 146 16384 shared))
            (import "kernel" "f" (func))
            (global i32 (i32.const 7))
            (global $heap i32 (i32.const 9437184))
            (global $size i32 (i32.const 12))
            (global $align i32 (i32.const 4))
            (func) (func)
            (func $slots (result i32) (i32.const 2))
            (func)
            (export "__heap_base" (global $heap))
            (export "__tls_size" (global $size))
            (export "__tls_align" (global $align))
            (export "__wasm_posix_thread_slots" (func $slots)))"#,
    );
    assert_eq!(facts, LaunchFacts {
        pointer_width: 4,
        minimum_pages: 146,
        maximum_pages: Some(16384),
        heap_base: Some(9437184),
        thread_slots: Some(2),
        tls: Some((12, 4)),
    });
}

#[test]
fn follows_the_wrapper_that_the_instrumenter_puts_around_a_declaration() {
    let facts = read(
        r#"(module
            (func $slots (result i32) (i32.const -1))
            (func $wrapper (result i32) (call $slots))
            (export "__wasm_posix_thread_slots" (func $wrapper)))"#,
    );
    assert_eq!(facts.thread_slots, Some(-1));
}

#[test]
fn reads_a_wide_program_and_one_with_its_own_memory() {
    let wide = read(
        r#"(module
            (import "env" "memory" (memory i64 1 2))
            (global $heap i64 (i64.const 65536))
            (export "__heap_base" (global $heap)))"#,
    );
    assert_eq!(wide, LaunchFacts {
        pointer_width: 8, minimum_pages: 1, maximum_pages: Some(2), heap_base: Some(65536), ..NOTHING
    });
    assert_eq!(read(r#"(module (memory (export "memory") 40))"#), NOTHING);
    assert_eq!(read("(module)"), NOTHING);
}

#[test]
fn an_export_of_another_kind_or_an_imported_one_says_nothing() {
    let facts = read(
        r#"(module
            (import "env" "size" (global $size i32))
            (func $heap)
            (global $align i32 (i32.add (i32.const 1) (i32.const 1)))
            (export "__heap_base" (func $heap))
            (export "__tls_size" (global $size))
            (export "__tls_align" (global $align)))"#,
    );
    assert_eq!(facts, NOTHING);
    assert_eq!(read_launch_facts(b"#!/bin/sh"), None);
}
