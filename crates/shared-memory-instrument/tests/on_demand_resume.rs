//! An on-demand fork program keeps resuming after shared-memory translation:
//! the resume map follows the rewritten code, the functions table holds the
//! functions translation adds, and generated code reaches memory only
//! through the program's accessors, which translation rewrites.
use fork_instrument::{Options, ResumeMode, pipeline};
use shared_memory_instrument::translate;
use std::{borrow::Cow, ffi::OsStr, fs, path::Path, process::Command};
use wasm_encoder::{CustomSection, Encode};
use wasm_posix_program_abi::abi;
use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};

const DIGEST: [u8; 32] = [0x42; 32];

/// A fork site inside a loop, a frame with stack-pointer scratch, and loads
/// and stores in the frames that resume.
fn source() -> String {
    format!(
        r#"(module
  (import "env" "memory" (memory 2 32 shared))
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (func (export "__abi_version") (result i32) i32.const {})
  (func $inner (param $x i32) (result i32) (local $fp i32)
    (global.set $sp (local.tee $fp (i32.sub (global.get $sp) (i32.const 32))))
    (i32.store (local.get $fp) (i32.add (local.get $x) (i32.const 5)))
    (i64.store offset=8 (local.get $fp) (i64.extend_i32_u (local.get $x)))
    local.get $x
    i32.const 100
    i32.mul
    call $fork
    i32.add
    (i32.load (local.get $fp))
    i32.add
    (i32.wrap_i64 (i64.load offset=8 (local.get $fp)))
    i32.add
    (global.set $sp (i32.add (local.get $fp) (i32.const 32))))
  (func (export "run") (result i32) (local $i i32) (local $acc i32)
    (block $done
      (loop $again
        (local.set $acc
          (i32.add (local.get $acc) (call $inner (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $again (i32.lt_u (local.get $i) (i32.const 4)))))
    (i32.store (i32.const 512) (local.get $acc))
    (local.get $acc)))"#,
        wasm_posix_program_abi::ABI_VERSION
    )
}

fn instrument(input: &[u8]) -> Vec<u8> {
    let options = Options {
        resume: ResumeMode::OnDemand,
        ..Default::default()
    };
    let artifact = pipeline::run(
        input,
        &options,
        pipeline::Settings {
            optimize: "none",
            wasm_opt: OsStr::new("wasm-opt"),
            keep_names: false,
            debug_map: false,
            debug_map_if_present: false,
            output_bytes: 1 << 30,
            original: None,
            require_facts: false,
        },
    )
    .unwrap();
    artifact.bytes().to_vec()
}

fn stamp(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes.push(0); // a custom section's id
    CustomSection {
        name: Cow::Borrowed("kandelo.abi.contract"),
        data: Cow::Borrowed(&DIGEST),
    }
    .encode(&mut bytes);
    bytes
}

fn helpers(directory: &Path) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new("bash")
        .arg(root.join("scripts/build-shared-memory-helpers.sh"))
        .arg(directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read(directory.join("helpers.wasm")).unwrap()
}

fn custom<'a>(bytes: &'a [u8], name: &str) -> &'a [u8] {
    Parser::new(0)
        .parse_all(bytes)
        .find_map(|payload| match payload.unwrap() {
            Payload::CustomSection(section) if section.name() == name => Some(section.data()),
            _ => None,
        })
        .unwrap()
}

/// Every defined function's operators, by function index.
fn bodies(bytes: &[u8]) -> (u32, Vec<Vec<Operator<'_>>>) {
    let mut imported = 0;
    let mut bodies = Vec::new();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.unwrap() {
            Payload::ImportSection(imports) => {
                for import in imports.into_imports() {
                    if matches!(import.unwrap().ty, wasmparser::TypeRef::Func(_)) {
                        imported += 1;
                    }
                }
            }
            Payload::CodeSectionEntry(body) => bodies.push(
                body.get_operators_reader()
                    .unwrap()
                    .into_iter()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap(),
            ),
            _ => {}
        }
    }
    (imported, bodies)
}

fn is_memory_access(op: &Operator<'_>) -> bool {
    matches!(
        op,
        Operator::I32Load { .. }
            | Operator::I64Load { .. }
            | Operator::I32Store { .. }
            | Operator::I64Store { .. }
            | Operator::MemoryCopy { .. }
    )
}

#[test]
fn translated_on_demand_programs_still_resume() {
    let directory = tempfile::tempdir().unwrap();
    let source = stamp(instrument(&wat::parse_str(source()).unwrap()));
    let (output, _) = translate(&source, &helpers(directory.path()), &"42".repeat(32)).unwrap();

    // The accessors are translated: they call the access wrappers rather
    // than addressing the group's physical memory directly.
    let mut accessors = Vec::new();
    fork_resume::map::decode_each(custom(&output, abi::WPK_FORK_RESUME_MAP_SECTION), |_, _, _| {
        Ok(())
    })
    .map(|found| accessors.extend(found))
    .unwrap();
    let (imported, code) = bodies(&output);
    for accessor in accessors {
        let body = &code[(accessor - imported) as usize];
        assert!(
            !body.iter().any(is_memory_access),
            "accessor {accessor} addresses memory directly: {body:?}"
        );
        assert!(body.iter().any(|op| matches!(op, Operator::Call { .. })));
    }

    // Every site still generates, against the translated program, a module
    // that validates and that imports no memory: all of its memory traffic
    // goes through the program.
    let program = fork_resume::Program::parse(&output, 1 << 16).unwrap();
    let sites: Vec<_> = program.sites().collect();
    assert!(!sites.is_empty());
    for site in sites {
        let generated = fork_resume::generate(&program, &output[..], &[site]).unwrap();
        Validator::new_with_features(WasmFeatures::all())
            .validate_all(&generated.bytes)
            .unwrap();
        for payload in Parser::new(0).parse_all(&generated.bytes) {
            if let Payload::ImportSection(imports) = payload.unwrap() {
                for import in imports.into_imports() {
                    let import = import.unwrap();
                    assert!(
                        !matches!(import.ty, wasmparser::TypeRef::Memory(_)),
                        "site {site:?} imports memory {}",
                        import.name
                    );
                }
            }
        }
    }
}
