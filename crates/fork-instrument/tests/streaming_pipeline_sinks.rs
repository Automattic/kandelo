use fork_instrument::streaming::*;

#[test]
fn sinks_end_the_capture_in_place() {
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
                if section.name() == abi::KANDELO_FORK_BOUNDARIES_SECTION =>
            {
                boundaries.push(section.data().to_vec());
            }
            _ => {}
        }
    }
    assert!(imports.contains(&format!("{}.{}", v1::MODULE, v1::RESUME_IN_PLACE)));
    assert!(exports.iter().any(|name| name == v1::IN_PLACE_TABLE));
    // The section names both sinks by the ordinal of their activation.
    let [data] = boundaries.as_slice() else {
        panic!("expected one boundaries section, found {}", boundaries.len());
    };
    assert_eq!(data, b"KFSB\x02\0\0\0\x02\0\0\0\0\0\0\0\x01\0\0\0");
}
