//! The last step of every link: no start section, and exports in its place.
//! WHY here: only this crate's tests have the validator of `wasmparser`.
use wasm_artifact::with_explicit_start;

/// The module without its name section, as `-s` leaves it.
fn without_names(module: &[u8]) -> Vec<u8> {
    let mut out = module[..8].to_vec();
    for payload in wasmparser::Parser::new(0).parse_all(module) {
        let payload = payload.unwrap();
        let Some((id, range)) = payload.as_section() else { continue };
        if id != 0 {
            out.push(id);
            let mut length = range.len();
            while length >= 0x80 {
                out.push(length as u8 | 0x80);
                length >>= 7;
            }
            out.push(length as u8);
            out.extend(&module[range]);
        }
    }
    out
}

/// The function exports of a module without a start section.
fn functions_without_start(bytes: &[u8]) -> Vec<(String, u32)> {
    wasmparser::Validator::new().validate_all(bytes).unwrap();
    let mut found = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        match payload.unwrap() {
            wasmparser::Payload::StartSection { .. } => panic!("a start section is left"),
            wasmparser::Payload::ExportSection(reader) => found.extend(reader.into_iter()
                .map(|export| export.unwrap())
                .filter(|export| export.kind == wasmparser::ExternalKind::Func)
                .map(|export| (export.name.to_string(), export.index))),
            _ => {}
        }
    }
    found
}

#[test]
fn a_start_section_becomes_exports_for_memory_and_addresses() {
    // As wasm-ld writes them, and `-s` leaves them: without names.
    let linked = |exports: &str, start: &str| {
        let bytes = wat::parse_str(format!(
            r#"(module
              (import "env" "f" (func $f))
              (import "env" "memory" (memory 1 1 shared))
              (import "env" "__memory_base" (global $base i32))
              (global $address (mut i32) (i32.const 0))
              (func $other)
              (func $memory (i32.const 0) (i32.atomic.store (i32.const 1)) (data.drop $data))
              (func $addresses (global.set $address (i32.add (global.get $base) (i32.const 200))))
              (func $both (call $addresses) (call $memory))
              (func $unknown (call $other) (call $memory))
              {exports}
              (start {start})
              (data $data "ab"))"#
        )).unwrap();
        without_names(&bytes)
    };
    let (memory, addresses) = (("__wasm_init_memory".to_string(), 2), ("__wasm_init_addresses".to_string(), 3));
    let other = ("g".to_string(), 1);
    for (start, expected) in [
        ("$memory", vec![memory.clone()]),
        ("$addresses", vec![addresses.clone()]),
        ("$both", vec![addresses.clone(), memory.clone()]),
    ] {
        let explicit = with_explicit_start(&linked("", start)).unwrap().expect("had a start section");
        assert_eq!(functions_without_start(&explicit), expected);
        // Nothing is left to do.
        assert!(with_explicit_start(&explicit).unwrap().is_none());
        let explicit = with_explicit_start(&linked(r#"(export "g" (func $other))"#, start)).unwrap().unwrap();
        assert_eq!(functions_without_start(&explicit), [vec![other.clone()], expected].concat());
    }
    // An export that wasm-ld wrote already is not written again.
    let explicit = with_explicit_start(&linked(r#"(export "__wasm_init_memory" (func $memory))"#, "$memory")).unwrap().unwrap();
    assert_eq!(functions_without_start(&explicit), [memory]);
    assert!(with_explicit_start(&linked("", "$unknown")).unwrap_err().0.contains("does not know"));
    assert!(with_explicit_start(&linked("", "$f")).is_err());
}
