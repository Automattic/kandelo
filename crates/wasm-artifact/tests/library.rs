#![cfg(feature = "grouped-memory")]
//! What the dynamic linker gets of a shared library.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use serde_json::{Value, json};
use wasm_artifact::loading::refusals;
use wasm_artifact::library::{Refusal, read};

fn library(dylink: &[u8], rest: &str) -> Vec<u8> {
    let escaped: String = dylink.iter().map(|byte| format!("\\{byte:02x}")).collect();
    wat::parse_str(format!(r#"(module (@custom "dylink.0" (before first) "{escaped}") {rest})"#)).unwrap()
}

const INDEX: &str = r#"(@custom "kandelo.dynsym.v1" "KDS1index")"#;

fn name(text: &str) -> Vec<u8> {
    let mut out = vec![text.len() as u8];
    out.extend(text.as_bytes());
    out
}

fn dylink() -> Vec<u8> {
    let mut out = vec![1, 5, 0x90, 0x01, 4, 2, 1];
    let needed = [vec![2], name("liba.so"), name("libb.so")].concat();
    out.extend([2, needed.len() as u8]);
    out.extend(needed);
    let run_path = [vec![1], name("$ORIGIN:/opt")].concat();
    out.extend([5, run_path.len() as u8]);
    out.extend(run_path);
    // One thread-local export (flag 0x100) and one that is only weak.
    let exports = [vec![2], name("tls"), vec![0x80, 2], name("f"), vec![1]].concat();
    out.extend([3, exports.len() as u8]);
    out.extend(exports);
    // Weak is a number of the binding, of which 2 is local.
    let imports = [vec![2], name("env"), name("maybe"), vec![1], name("env"), name("local"), vec![3]].concat();
    out.extend([4, imports.len() as u8]);
    out.extend(imports);
    out
}

fn facts(module: &[u8]) -> Value {
    serde_json::from_str(&read(module, None).unwrap().facts).unwrap()
}

#[test]
fn a_library_says_where_it_goes_and_what_it_needs() {
    let module = library(&dylink(), &format!(r#"
        (import "env" "memory" (memory 1))
        (import "env" "maybe" (func $maybe (param i32)))
        (import "GOT.mem" "value" (global (mut i32)))
        (import "napi" "napi_x" (func))
        (import "env" "__memory_base" (global i32))
        {INDEX}
        (func (export "f")) (export "again" (func $maybe)) (global (export "tls") i32 i32.const 0)"#));
    let facts = facts(&module);
    assert_eq!((&facts["memorySize"], &facts["memoryAlign"]), (&json!(144), &json!(4)));
    assert_eq!((&facts["tableSize"], &facts["tableAlign"]), (&json!(2), &json!(1)));
    assert_eq!(facts["needed"], json!(["liba.so", "libb.so"]));
    assert_eq!(facts["tlsExports"], json!(["tls"]));
    assert_eq!(facts["weakImports"], json!(["maybe"]));
    // By import: a direct weak one, data, and a provided module's.
    assert_eq!(facts["bindings"], json!([[1, 1 | 0x80], [2, 3], [3, 1]]));
    assert_eq!(facts["exports"], json!([["f", 0, 1], ["again", 0, 0], ["tls", 3, 0]]));
    assert_eq!((&facts["activeSegment"], &facts["start"]), (&Value::Null, &Value::Null));
    assert_eq!((&facts["program"]["ptrWidth"], &facts["program"]["canFork"]), (&json!(4), &json!(false)));
}

#[test]
fn constructors_that_libc_cannot_find_are_refused() {
    let refusals = |rest: &str| facts(&library(&dylink(), rest))["refusals"].clone();
    let constructors = r#"(func (export "__wasm_call_ctors"))"#;
    assert_eq!(refusals(&format!("{INDEX} {constructors}"))[0].as_str().map(|text| text.contains("rebuild it")), Some(true));
    let named = r#"(@custom "kandelo.dynsym.v1" "KDS1\00__wasm_call_ctors\00")"#;
    assert_eq!(refusals(&format!("{named} {constructors}")), refusals(INDEX));
    assert_eq!(refusals(INDEX)[0], Value::Null);
}

#[test]
fn libc_gets_a_record_with_a_row_for_each_import() {
    let module = library(&[2, 9, 1, 7, b'l', b'i', b'b', b'a', b'.', b's', b'o'], &format!(
        r#"(import "napi" "x" (func)) (import "env" "y" (func)) {INDEX}"#));
    let word = |value: u32| value.to_le_bytes().to_vec();
    let text = |text: &str| [word(text.len() as u32 + 1), text.as_bytes().to_vec(), vec![0]].concat();
    let record = [
        word(2), word(9), word(1), text("liba.so"),
        word(1), text("napi"), text("x"), word(1), text("env"), text("y"), b"KDS1index".to_vec(),
    ].concat();
    assert_eq!(read(&module[..], None).unwrap().record, Ok(record));
}

#[test]
fn a_file_that_no_loader_can_map_is_refused() {
    assert_eq!(read(&library(&[], "")[..], None).unwrap().record, Err(Refusal::NotExecutable));
    assert_eq!(read(&library(&[], &format!("{INDEX}{INDEX}"))[..], None).unwrap().record, Err(Refusal::Invalid));
    let program = wat::parse_str("(module)").unwrap();
    assert_eq!(read(&program[..], None).unwrap_err().0, "not a shared library (no dylink.0 section)");
    assert!(read(&b"\x7fELF"[..], None).is_err());
}

/// Apply the edits as the host does.
fn edited(module: &[u8], start: &Value) -> Vec<u8> {
    let (mut out, mut at) = (Vec::new(), 0);
    for edit in start["edits"].as_array().unwrap() {
        let place = |index: usize| edit[index].as_u64().unwrap() as usize;
        out.extend(&module[at..place(0)]);
        out.extend(edit[2].as_array().unwrap().iter().map(|byte| byte.as_u64().unwrap() as u8));
        at = place(1);
    }
    out.extend(&module[at..]);
    out
}

#[test]
fn a_start_function_becomes_an_export() {
    let body = r#"(memory 1) (func $init) (func $other) (start $init) (data "ab")"#;
    for (exports, export, initializes, deferred) in [
        (r#"(export "first" (func $init)) (export "__wasm_init_memory" (func $init))"#, json!("first"), true, "first"),
        (r#"(export "x" (func $other)) (export "__kandelo_deferred_start" (func $other))"#, Value::Null, false,
            "__kandelo_deferred_start_"),
        ("", Value::Null, false, "__kandelo_deferred_start"),
    ] {
        let module = library(&[], &format!("{body} {exports}"));
        let start = &facts(&module)["start"];
        assert_eq!((&start["export"], &start["initializesMemory"]), (&export, &json!(initializes)));
        assert_eq!((&start["function"], &start["deferred"]), (&json!(0), &json!(deferred)));
        let without = edited(&module, start);
        let mut names = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(&without) {
            match payload.unwrap() {
                wasmparser::Payload::StartSection { .. } => panic!("a start section is left"),
                wasmparser::Payload::ExportSection(section) => names.extend(
                    section.into_iter().map(|export| export.unwrap()).filter(|export| export.index == 0)
                        .map(|export| export.name.to_owned())),
                _ => {}
            }
        }
        assert!(names.contains(&deferred.to_owned()), "{names:?}");
    }
}

#[test]
fn active_data_and_wrong_extensions_are_told() {
    let module = library(&[], r#"(import "env" "memory" (memory 1)) (data "p") (data (i32.const 0) "a")
        (import "kandelo.unknown.v9" "x" (func))"#);
    let facts = facts(&module);
    assert_eq!(facts["activeSegment"], 1);
    assert!(facts["extensionFailures"][0].as_str().unwrap().contains("kandelo.unknown.v9.x"));
}

/// Every built library gives the facts that the whole module gives: a library's
/// copy holds only the exports of the toolchain.
#[test]
fn built_libraries_answer_the_same() {
    let mut found = Vec::new();
    libraries(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples"), &mut found);
    for directory in std::env::var("KANDELO_ARTIFACT_POLICY_CORPUS").unwrap_or_default().split(':') {
        libraries(Path::new(directory), &mut found);
    }
    for path in found {
        let bytes = std::fs::read(&path).unwrap();
        let Ok(library) = read(&bytes[..], None) else { continue };
        let name = path.display();
        let library: Value = serde_json::from_str(&library.facts).unwrap();
        let whole = wasm_artifact::read_artifact_facts(&bytes).unwrap();
        assert_eq!(library["refusals"], json!(refusals(&whole, wasm_artifact::read_abi_version(&bytes))), "{name}");
        let program: Value = serde_json::from_str(&wasm_artifact::host_facts::judge(&bytes, None)).unwrap();
        for key in ["ptrWidth", "abi", "grouped", "canFork", "loadsLibraries", "suspendsContinuations",
            "imports", "signatures", "functions"] {
            assert_eq!(library["program"][key], program[key], "{name}: {key}");
        }
        assert_eq!(library["exports"].as_array().unwrap().len(), whole.export_descriptors.len(), "{name}");
    }
}

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        PEAK.fetch_max(NOW.fetch_add(layout.size(), Relaxed) + layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
}
#[global_allocator]
static COUNTING: Counting = Counting;

fn libraries(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            libraries(&path, found);
        } else if path.to_string_lossy().contains(".so") {
            found.push(path);
        }
    }
}

/// `KANDELO_ARTIFACT_POLICY_CORPUS=<directories> cargo test ... -- --ignored
/// --nocapture --test-threads 1` prints what reading each library takes.
#[test]
#[ignore = "a measurement"]
fn memory_to_read_built_libraries() {
    let mut found = Vec::new();
    for directory in std::env::var("KANDELO_ARTIFACT_POLICY_CORPUS").unwrap_or_default().split(':') {
        libraries(Path::new(directory), &mut found);
    }
    for path in found {
        let bytes = std::fs::read(&path).unwrap();
        let before = NOW.load(Relaxed);
        PEAK.store(before, Relaxed);
        let start = std::time::Instant::now();
        if let Ok(library) = read(&bytes[..], None) {
            println!("{:>10} bytes: facts {:>8}, record {:>8}, peak {:>9}, {:?} {}", bytes.len(), library.facts.len(),
                library.record.map_or(0, |record| record.len()), PEAK.load(Relaxed) - before, start.elapsed(),
                path.file_name().unwrap().to_string_lossy());
        }
    }
}

#[test]
fn the_start_of_a_library_says_what_it_needs() {
    let module = library(&dylink(), INDEX);
    let needs = wasm_artifact::library::needs(&module[..]).unwrap();
    assert_eq!(needs.libraries, [&b"liba.so"[..], b"libb.so"]);
    assert_eq!(needs.run_paths, [b"$ORIGIN:/opt"]);
    // The rest of the file is not read, and may be cut off here.
    let section = library(&dylink(), "").len();
    assert_eq!(wasm_artifact::library::needs(&module[..section]).unwrap(), needs);
    for no_library in [&b"#!/bin/sh"[..], &wat::parse_str("(module (memory 1))").unwrap(), &module[..section - 1]] {
        assert!(wasm_artifact::library::needs(no_library).is_err());
    }
}

#[test]
fn a_program_says_what_it_was_linked_against() {
    // The header (docs/program-extensions.md), then the text.
    let program = |run_path: u32, names: &str| {
        let words = [u32::from_le_bytes(*b"KDL1"), 40, 1, 0, run_path, 0];
        let segment: String = words.iter().flat_map(|word| word.to_le_bytes()).map(|byte| format!("\\{byte:02x}")).collect();
        wat::parse_str(format!(
            r#"(module (memory 1) (@custom "kandelo.dynlink" "{names}") (data "other")
                (data (i32.const 64) "{segment}$ORIGIN/lib:/opt\00"))"#)).unwrap()
    };
    let linked = |run_path, names| {
        let module = program(run_path, names);
        let linked = wasm_artifact::library::linked(&module);
        let text = |bytes: &[u8]| String::from_utf8(bytes.into()).unwrap();
        (linked.libraries.iter().map(|name| text(name)).collect::<Vec<_>>().join(" "), text(linked.run_path))
    };
    let expected = |libraries: &str, run_path: &str| (libraries.to_string(), run_path.to_string());
    assert_eq!(linked(24, "liba.so\\00libb.so\\00"), expected("liba.so libb.so", "$ORIGIN/lib:/opt"));
    assert_eq!(linked(0, "liba.so\\00"), expected("liba.so", ""));
    assert_eq!(linked(4000, "liba.so\\00"), expected("liba.so", ""));
    assert_eq!(linked(24, ""), expected("", ""));
}

#[test]
fn a_library_of_another_version_or_of_none_is_refused_for_every_program() {
    let refusals = |module: &[u8]| -> Value {
        serde_json::from_str::<Value>(&read(module, Some(&[1; 32])).unwrap().facts).unwrap()["refusals"].clone()
    };
    let every = |module: &[u8], beginning: &str| {
        for refusal in refusals(module).as_array().unwrap() {
            assert!(refusal.as_str().unwrap().starts_with(beginning), "{refusal}");
        }
    };
    let plain = library(&[], INDEX);
    every(&plain, "the library has no digest of the program ABI");
    let stamp = |contract: &str| wasm_artifact::stamp_abi_contract(&plain, &contract.repeat(32)).unwrap().unwrap();
    every(&stamp("02"), "the library was built for another version of Kandelo (its program ABI has the same number");
    // With the right one, it is judged as without a contract.
    assert_eq!(refusals(&stamp("01")), facts(&plain)["refusals"]);
    // The number comes first: it says what to do.
    let old = library(&[], &format!("{INDEX}(func (export \"__abi_version\") (result i32) i32.const 56)"));
    every(&old, "the library was built for another version of Kandelo (program ABI 56, this one has 57)");
}
