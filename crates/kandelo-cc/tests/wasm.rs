//! The post-link module edits, checked against the fork instrumenter that
//! reads them.

use kandelo_cc::driver::{has_local_continuations, imports_instrumentation_seed};
use kandelo_cc::wasm::{
    CALLTYPES_CODE_HASH_SECTION, CALLTYPES_SECTION, is_relocatable, with_abi_contract_section,
    with_code_hash_section, with_memory_init_export, without_custom_section,
};

fn module(wat: &str) -> Vec<u8> {
    wat::parse_str(wat).unwrap()
}

/// `bytes` with a custom section appended.
fn with_custom(mut bytes: Vec<u8>, name: &str, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![name.len() as u8];
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(payload);
    bytes.push(0);
    bytes.push(body.len() as u8);
    bytes.extend(body);
    bytes
}

/// The custom sections of `bytes`, read independently of the crate under test.
fn custom_sections(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut offset = 8;
    while offset < bytes.len() {
        let id = bytes[offset];
        let (size, body) = leb(bytes, offset + 1);
        if id == 0 {
            let (name_len, name_start) = leb(bytes, body);
            let name =
                String::from_utf8(bytes[name_start..name_start + name_len].to_vec()).unwrap();
            out.push((name, bytes[name_start + name_len..body + size].to_vec()));
        }
        offset = body + size;
    }
    out
}

fn leb(bytes: &[u8], mut offset: usize) -> (usize, usize) {
    let (mut value, mut shift) = (0usize, 0);
    loop {
        let byte = bytes[offset];
        offset += 1;
        value |= ((byte & 0x7f) as usize) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            return (value, offset);
        }
    }
}

const FORK_MODULE: &str = r#"(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory 1)
  (func (export "_start") (drop (call $fork))))"#;

#[test]
fn the_code_hash_is_the_one_the_instrumenter_checks() {
    let linked = with_custom(module(FORK_MODULE), CALLTYPES_SECTION, b"facts");
    let hashed = with_code_hash_section(&linked)
        .unwrap()
        .expect("module has code");
    let sections = custom_sections(&hashed);
    let (_, recorded) = sections
        .iter()
        .find(|(name, _)| name == CALLTYPES_CODE_HASH_SECTION)
        .unwrap();
    assert_eq!(
        recorded.as_slice(),
        fork_instrument::facts::code_sha256(&hashed)
            .unwrap()
            .as_slice()
    );
    assert_eq!(
        CALLTYPES_CODE_HASH_SECTION,
        fork_instrument::facts::CODE_HASH_SECTION
    );
    assert_eq!(CALLTYPES_SECTION, fork_instrument::facts::SECTION);
    // The facts themselves stay for the instrumenter.
    assert!(
        sections
            .iter()
            .any(|(name, payload)| name == CALLTYPES_SECTION && payload == b"facts")
    );
}

/// A library with a start function of this body, after an imported function.
fn library_with_start(exports: &str, start: &str) -> Vec<u8> {
    module(&format!(
        r#"(module
          (import "env" "f" (func $f))
          (import "env" "memory" (memory 1 1 shared))
          (func $other)
          (func $start {start})
          {exports}
          (start $start))"#
    ))
}

#[test]
fn a_librarys_memory_init_function_is_exported_without_its_name() {
    let init = "i32.const 0 i32.const 1 i32.atomic.store";
    for exports in ["", r#"(export "g" (func $other))"#] {
        // As `-s` leaves it: no name section to tell the function by.
        let linked = without_custom_section(&library_with_start(exports, init), "name")
            .unwrap()
            .unwrap();
        let exported = with_memory_init_export(&linked).unwrap().expect("exports it");
        let found: Vec<_> = wasmparser::Parser::new(0)
            .parse_all(&exported)
            .filter_map(|payload| match payload.unwrap() {
                wasmparser::Payload::ExportSection(reader) => Some(reader),
                _ => None,
            })
            .flatten()
            .map(|export| export.unwrap())
            .filter(|export| export.name == "__wasm_init_memory")
            .map(|export| (export.kind, export.index))
            .collect();
        assert_eq!(found, [(wasmparser::ExternalKind::Func, 2)]);
        wasmparser::Validator::new().validate_all(&exported).unwrap();
        // It is exported once.
        assert!(with_memory_init_export(&exported).unwrap().is_none());
    }
    // `__wasm_start` computes addresses too, so a child must not skip it.
    assert!(with_memory_init_export(&library_with_start("", "call $other call $f")).unwrap().is_none());
    assert!(with_memory_init_export(&module("(module (func))")).unwrap().is_none());
}

#[test]
fn rewriting_the_code_hash_replaces_the_old_one() {
    let linked = with_custom(module(FORK_MODULE), CALLTYPES_CODE_HASH_SECTION, &[0; 32]);
    let hashed = with_code_hash_section(&linked).unwrap().unwrap();
    let hashes: Vec<_> = custom_sections(&hashed)
        .into_iter()
        .filter(|(name, _)| name == CALLTYPES_CODE_HASH_SECTION)
        .collect();
    assert_eq!(hashes.len(), 1);
    assert_ne!(hashes[0].1, vec![0; 32]);
}

#[test]
fn a_module_without_code_is_left_alone() {
    assert_eq!(
        with_code_hash_section(&module("(module (memory 1))")).unwrap(),
        None
    );
}

#[test]
fn stripping_the_facts_keeps_every_other_byte() {
    let plain = module(FORK_MODULE);
    let linked = with_custom(
        with_custom(plain.clone(), CALLTYPES_SECTION, b"a"),
        CALLTYPES_SECTION,
        b"b",
    );
    assert_eq!(
        without_custom_section(&linked, CALLTYPES_SECTION).unwrap(),
        Some(plain.clone())
    );
    assert_eq!(
        without_custom_section(&plain, CALLTYPES_SECTION).unwrap(),
        None
    );
}

#[test]
fn an_instrumentation_seed_is_the_fork_or_the_checkpoint_entry_import() {
    assert!(imports_instrumentation_seed(&module(FORK_MODULE)).unwrap());
    let checkpoint = r#"(module
      (import "kandelo.checkpoint.v1" "__kandelo_checkpoint_unwind_v1" (func))
      (func (export "_start")))"#;
    assert!(imports_instrumentation_seed(&module(checkpoint)).unwrap());
    let other = r#"(module
      (import "kernel" "kernel_forks" (func (result i32)))
      (import "env" "kernel_fork" (func (result i32)))
      (import "env" "__kandelo_checkpoint_unwind_v1" (func))
      (import "kandelo.checkpoint.v1" "__kandelo_checkpoint_covered_v1" (func (result i32)))
      (import "env" "memory" (memory 1 1 shared))
      (import "env" "g" (global i32))
      (func (export "_start")))"#;
    assert!(!imports_instrumentation_seed(&module(other)).unwrap());
    assert!(!imports_instrumentation_seed(&module("(module (func (export \"_start\")))")).unwrap());
}

const CONTRACT: [u8; 32] = [0x5a; 32];

#[test]
fn the_abi_contract_is_appended_once_and_read_back_by_the_hosts_reader() {
    let linked = with_custom(module(FORK_MODULE), CALLTYPES_SECTION, b"facts");
    let stamped = with_abi_contract_section(&linked, &CONTRACT)
        .unwrap()
        .expect("an unstamped module is stamped");
    assert!(stamped.starts_with(&linked), "every earlier byte is kept");
    assert_eq!(
        wasm_artifact::read_custom_section(&stamped, wasm_artifact::ABI_CONTRACT_SECTION),
        Some(&CONTRACT[..])
    );
    // Stamping again with the same digest changes nothing.
    assert_eq!(
        with_abi_contract_section(&stamped, &CONTRACT).unwrap(),
        None
    );
}

#[test]
fn another_or_a_duplicated_abi_contract_is_refused() {
    let foreign = with_custom(
        module(FORK_MODULE),
        wasm_artifact::ABI_CONTRACT_SECTION,
        &[0x11; 32],
    );
    let error = with_abi_contract_section(&foreign, &CONTRACT).unwrap_err();
    assert!(
        error.contains("another kandelo.abi.contract digest"),
        "{error}"
    );
    let twice = with_custom(
        with_custom(
            module(FORK_MODULE),
            wasm_artifact::ABI_CONTRACT_SECTION,
            &CONTRACT,
        ),
        wasm_artifact::ABI_CONTRACT_SECTION,
        &CONTRACT,
    );
    let error = with_abi_contract_section(&twice, &CONTRACT).unwrap_err();
    assert!(error.contains("more than one"), "{error}");
}

#[test]
fn relocatable_objects_are_told_apart_from_programs() {
    assert!(!is_relocatable(&module(FORK_MODULE)).unwrap());
    assert!(is_relocatable(&with_custom(module(FORK_MODULE), "linking", &[2])).unwrap());
    assert!(is_relocatable(&with_custom(module(FORK_MODULE), "reloc.CODE", &[0])).unwrap());
}

#[test]
fn local_continuations_are_the_provider_link_exports() {
    let provider = r#"(module
      (func (export "__kandelo_local_continuation_dispatch_v2"))
      (func (export "_start")))"#;
    assert!(has_local_continuations(&module(provider)).unwrap());
    let other = r#"(module
      (global (export "__kandelo_local_continuation_flag") i32 (i32.const 0))
      (func (export "__kandelo_local_continuations"))
      (func (export "_start")))"#;
    assert!(!has_local_continuations(&module(other)).unwrap());
    assert!(!has_local_continuations(&module(FORK_MODULE)).unwrap());
}
