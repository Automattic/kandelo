use fork_instrument::streaming::*;

#[test]
fn sink_selectors_preserve_result_shapes_guest_traps_and_unexpected_returns() {
    let input = wat::parse_str(
        r#"(module
        (import "h" "fork" (func $fork))
        (memory 2)
        (func (result i32) call $fork i32.const 1)
        (func (result i64 i32) call $fork i64.const 2 i32.const 3)
        (func (result exnref) call $fork ref.null exn)
        (func (result i32) call $fork i32.const 4))"#,
    )
    .unwrap();
    let scan = scan(&input).unwrap();
    let reaching = scan.reaching_from_seeds([0], false).unwrap();
    let mut pipeline = NativePipeline::plan(
        scan,
        reaching,
        PipelineOptions {
            boundaries: [1, 2, 3, 4].into_iter().collect(),
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    let mut output = Vec::new();
    pipeline.emit(&mut output).unwrap();
    wasmparser::Validator::new_with_features(features())
        .validate_all(&output)
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("provider.wasm"), output).unwrap();
    for (name, source) in [
        (
            "transit.wasm",
            "(module (table (export \"transit\") 128 anyref))",
        ),
        (
            "thunks.wasm",
            r#"(module
            (func (export "scalar") (result i32) i32.const 17)
            (func (export "tuple") (result i64 i32) i64.const 8 i32.const 9)
            (func (export "reference") (result exnref) ref.null exn)
            (func (export "trap") (result i32) unreachable))"#,
        ),
    ] {
        std::fs::write(directory.path().join(name), wat::parse_str(source).unwrap()).unwrap();
    }
    for (name, source) in [
        (
            "test.mjs",
            include_str!("fixtures/streaming_sink_entry.mjs"),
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
        std::fs::write(directory.path().join(name), source).unwrap();
    }
    let result = std::process::Command::new("node")
        .arg(directory.path().join("test.mjs"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn on_demand_sinks_end_the_capture_in_place_without_a_sink_entry() {
    use wasm_posix_program_abi::{abi, program_extensions::fork_resume_v1 as v1};
    let input = wat::parse_str(
        r#"(module
        (import "h" "fork" (func $fork))
        (memory 2)
        (func (result i32) call $fork i32.const 1)
        (func (result i64 i32) call $fork i64.const 2 i32.const 3))"#,
    )
    .unwrap();
    let scan = scan(&input).unwrap();
    let reaching = scan.reaching_from_seeds([0], false).unwrap();
    let mut pipeline = NativePipeline::plan(
        scan,
        reaching,
        PipelineOptions {
            boundaries: [1, 2].into_iter().collect(),
            on_demand: true,
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    let mut output = Vec::new();
    pipeline.emit(&mut output).unwrap();
    wasmparser::Validator::new_with_features(features())
        .validate_all(&output)
        .unwrap();
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let mut boundaries = Vec::new();
    let mut sections = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&output) {
        match payload.unwrap() {
            wasmparser::Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    let import = import.unwrap();
                    imports.push(format!("{}.{}", import.module, import.name));
                }
            }
            wasmparser::Payload::ExportSection(reader) => {
                for export in reader {
                    exports.push(export.unwrap().name.to_owned());
                }
            }
            wasmparser::Payload::CustomSection(section)
                if section.name() == abi::WPK_FORK_BOUNDARIES_SECTION =>
            {
                boundaries.push(section.data().to_vec());
            }
            wasmparser::Payload::CustomSection(section) => {
                sections.push(section.name().to_owned());
            }
            _ => {}
        }
    }
    // The sinks call the extension's in-place import, not replay's boundary,
    // and the child starts at generated code, not at a sink entry.
    assert!(imports.contains(&format!("{}.{}", v1::MODULE, v1::RESUME_IN_PLACE)));
    assert!(!imports.iter().any(|name| name.ends_with(abi::WPK_FORK_BOUNDARY_IMPORT)));
    assert!(!exports.iter().any(|name| name == abi::WPK_FORK_RESUME_SINK_EXPORT));
    assert!(exports.iter().any(|name| name == v1::IN_PLACE_TABLE));
    // Generated code resumes the frames, so there are no replay resume
    // thunks to catalog.
    assert!(
        !exports
            .iter()
            .any(|name| name == fork_instrument::instrument::RESUME_CATALOG_EXPORT)
    );
    assert!(
        !sections
            .iter()
            .any(|name| name == fork_instrument::instrument::RESUME_CATALOG_SECTION)
    );
    // The section still names both boundaries, with no sink entry case.
    let [data] = boundaries.as_slice() else {
        panic!("expected one boundaries section, found {}", boundaries.len());
    };
    assert_eq!(&data[..8], b"KFSB\x01\0\0\0");
    assert_eq!(u32::from_le_bytes(data[8..12].try_into().unwrap()), 2);
    for record in data[12..].chunks_exact(8) {
        assert_eq!(u32::from_le_bytes(record[4..8].try_into().unwrap()), u32::MAX);
    }
}
