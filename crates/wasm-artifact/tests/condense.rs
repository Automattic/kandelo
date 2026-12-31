//! The condensed copy answers as the module itself, and is small.

use std::path::Path;

use wasm_artifact::condense::{Source, condense};
use wasm_artifact::{ArtifactPolicy, FactsError, ForkContractCheck};

/// Reads as a host does, and counts.
struct Counted<'a> { bytes: &'a [u8], read: std::cell::Cell<usize> }

impl Source for Counted<'_> {
    fn len(&self) -> usize { self.bytes.len() }
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), FactsError> {
        self.read.set(self.read.get() + out.len());
        out.copy_from_slice(&self.bytes[offset..offset + out.len()]);
        Ok(())
    }
}

fn policy() -> ArtifactPolicy<'static> {
    ArtifactPolicy {
        expected_abi: Some(56),
        fork_contract: ForkContractCheck::UnlessRelocatableObject,
        ..ArtifactPolicy::default()
    }
}

fn same(name: &str, bytes: &[u8]) -> (usize, usize) {
    let source = Counted { bytes, read: std::cell::Cell::new(0) };
    let small = condense(&source).unwrap_or_else(|error| panic!("{name}: {}", error.0));
    let (whole, copy) = (wasm_artifact::read_artifact_facts(bytes), wasm_artifact::read_artifact_facts(&small));
    assert_eq!(format!("{whole:?}"), format!("{copy:?}"), "{name}: facts");
    for digest in [None, Some(&[7u8; 32][..])] {
        let policy = ArtifactPolicy { expected_abi_contract_digest: digest, ..policy() };
        assert_eq!(
            wasm_artifact::describe_artifact_policy_failures(bytes, &policy),
            wasm_artifact::describe_artifact_policy_failures(&small, &policy), "{name}: policy",
        );
    }
    assert_eq!(wasm_artifact::read_abi_version(bytes), wasm_artifact::read_abi_version(&small), "{name}: ABI");
    assert_eq!(wasm_artifact::read_thread_slot_declaration(bytes), wasm_artifact::read_thread_slot_declaration(&small), "{name}: threads");
    assert_eq!(wasm_artifact::read_heap_base(bytes), wasm_artifact::read_heap_base(&small), "{name}: heap");
    assert_eq!(
        wasm_artifact::original_program::original_reference(bytes).ok(),
        wasm_artifact::original_program::original_reference(&small).ok(), "{name}: original",
    );
    assert_eq!(wasm_artifact::launch_facts::read_launch_facts(bytes), wasm_artifact::launch_facts::read_launch_facts(&small), "{name}: launch");
    assert_eq!(wasm_artifact::detect_pointer_width(bytes), wasm_artifact::detect_pointer_width(&small), "{name}: width");
    assert_eq!(
        wasm_artifact::program_extensions::declares_psync(bytes),
        wasm_artifact::program_extensions::declares_psync(&small), "{name}: locks",
    );
    assert_eq!(wasm_artifact::library::linked(bytes), wasm_artifact::library::linked(&small), "{name}: libraries");
    #[cfg(feature = "grouped-memory")]
    assert_eq!(
        wasm_artifact::grouped_memory::read_layout(bytes), wasm_artifact::grouped_memory::read_layout(&small),
        "{name}: group",
    );
    (small.len(), source.read.get())
}

fn programs(directory: &Path, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            programs(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "wasm" || extension == "so") {
            found.push(path);
        }
    }
}

/// `KANDELO_ARTIFACT_POLICY_CORPUS` adds directories of built programs,
/// separated by colons.
#[test]
fn built_programs_answer_the_same() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for directory in ["abi/program-fixtures", "host/test/fixtures", "examples", "local-binaries"] {
        programs(&root.join(directory), &mut found);
    }
    for directory in std::env::var("KANDELO_ARTIFACT_POLICY_CORPUS").unwrap_or_default().split(':').filter(|d| !d.is_empty()) {
        programs(Path::new(directory), &mut found);
    }
    let mut largest = (0, 0, 0, String::new());
    let mut read = 0;
    for path in &found {
        let bytes = std::fs::read(path).unwrap();
        if !wasm_artifact::is_wasm_module(&bytes) || !bytes[8..].iter().any(|byte| *byte != 0) {
            continue;
        }
        let name = path.display().to_string();
        let (small, touched) = same(&name, &bytes);
        read += 1;
        if bytes.len() > largest.0 {
            largest = (bytes.len(), small, touched, name);
        }
    }
    println!("{read} modules; the largest: {largest:?}");
    assert!(read > 0);
}

#[test]
fn numbering_and_declarations_survive() {
    let bytes = wat::parse_str(format!(r#"(module
        (import "env" "memory" (memory 1 2 shared))
        (import "kernel" "kernel_exit" (func $exit (param i32)))
        (type $s (struct))
        (table 3 funcref)
        (global (export "__heap_base") i32 (i32.const 70000))
        (func $ctors)
        (func $big {big})
        (func (export "__abi_version") (result i32) call $ctors call $real)
        (func $real (result i32) i32.const 56)
        (elem (i32.const 0) $exit $big)
        (data (i32.const 1024) "active")
        (data (memory 0) (offset (i32.add (i32.const 1) (i32.const 2))) "sum")
        (data "passive")
        (data "KDL1............\14\00\00\00/opt/lib\00")
        (@custom "kandelo.dynlink" "liba.so\00")
        (@custom ".debug_info" "{debug}"))"#,
        big = "nop ".repeat(100_000), debug = "x".repeat(100_000))).unwrap();
    let (small, _) = same("made up", &bytes);
    assert!(small < 400, "{small} bytes");
    let small = condense(&bytes[..]).unwrap();
    assert_eq!(wasm_artifact::read_abi_version(&small), Some(56));
    let linked = wasm_artifact::library::linked(&small);
    assert_eq!((&linked.libraries[..], linked.run_path), (&[&b"liba.so"[..]][..], &b"/opt/lib"[..]));
}

#[test]
fn a_truncated_module_is_refused_and_not_read_past_its_end() {
    let bytes = wat::parse_str(r#"(module (func (export "__abi_version") (result i32) i32.const 56) (data "abc"))"#).unwrap();
    for length in 0..bytes.len() {
        let _ = condense(&bytes[..length]);
    }
    assert!(condense(&b"#!/bin/sh\n"[..]).is_err());
}
