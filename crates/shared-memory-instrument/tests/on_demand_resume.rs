//! An on-demand fork program keeps resuming after shared-memory translation:
//! the resume map follows the rewritten code, the functions table holds the
//! functions translation adds, and generated code reaches the program's
//! memory only through the program's accessors, which translation rewrites.
//! It addresses the group's memory directly for one thing: a copied loop
//! still polls the replica's idle word. The same holds for an on-demand side
//! module, which a grouped process translates when it loads the library.
use fork_instrument::{Options, ResumeMode, pipeline};
use shared_memory_instrument::{translate, translate_side_module};
use std::{borrow::Cow, ffi::OsStr, fs, path::Path, process::Command};
use wasm_encoder::{CustomSection, Encode};
use wasm_posix_program_abi::abi;
use wasm_posix_program_abi::program_extensions::memory_group_v3::REPLICA_CHECKPOINT_IDLE;
use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};

const DIGEST: [u8; 32] = [0x42; 32];

/// A fork site inside a loop, a frame with stack-pointer scratch, loads and
/// stores in the frames that resume, and operands kept across a call and an
/// `if` that forks: from memory, and with a second fork in the `if`.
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
  (func $carries (param $x i32) (result i32)
    (i32.load (i32.add (local.get $x) (i32.const 64)))
    (i64.load (i32.const 72))
    (i32.load16_u (local.get $x))
    (if (param i32) (result i32) (i32.load (i32.const 80))
      (then (call $inner (i32.load (i32.const 84))) i32.add)
      (else (call $fork) i32.add (call $fork) i32.add))
    i64.extend_i32_u
    i64.add
    i32.wrap_i64
    i32.add)
  (func (export "run") (result i32) (local $i i32) (local $acc i32)
    (local.set $acc (call $carries (i32.const 16)))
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

/// A side module that forks itself (complete boundary coverage, `env.fork`)
/// and calls back into the program, with loads and stores in its frames.
fn side_source() -> Vec<u8> {
    let module = wat::parse_str(format!(
        r#"(module
  (import "env" "memory" (memory 2 32 shared))
  (import "env" "__stack_pointer" (global $sp (mut i32)))
  (import "env" "fork" (func $fork (result i32)))
  (import "env" "callback" (func $callback (param i32) (result i32)))
  (func (export "__abi_version") (result i32) i32.const {})
  (func $inner (export "side_fork") (param $x i32) (result i32) (local $fp i32)
    (global.set $sp (local.tee $fp (i32.sub (global.get $sp) (i32.const 16))))
    (i32.store (local.get $fp) (i32.add (local.get $x) (i32.const 5)))
    call $fork
    (i32.load (local.get $fp))
    i32.add
    (call $callback (local.get $x))
    i32.add
    (global.set $sp (i32.add (local.get $fp) (i32.const 16)))))"#,
        wasm_posix_program_abi::ABI_VERSION
    ))
    .unwrap();
    // `dylink.0` must be the first section.
    let dylink: &[u8] = &[
        0x00, 0x0f, 0x08, b'd', b'y', b'l', b'i', b'n', b'k', b'.', b'0', 0x01, 0x04, 0x00, 0x00,
        0x00, 0x00,
    ];
    [&module[..8], dylink, &module[8..]].concat()
}

fn instrument(input: &[u8]) -> Vec<u8> {
    instrument_with(input, Options {
        resume: ResumeMode::OnDemand,
        ..Default::default()
    })
}

fn instrument_with(input: &[u8], options: Options) -> Vec<u8> {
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
    still_resumes(&output);
}

/// The output declares a map of the newest version only if the source does.
#[test]
fn an_older_resume_map_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let mut source = stamp(instrument(&wat::parse_str(source()).unwrap()));
    let magic = abi::WPK_FORK_RESUME_MAP_MAGIC;
    let map = source.windows(4).position(|bytes| *bytes == magic).unwrap();
    source[map + 4..map + 6].copy_from_slice(&abi::WPK_FORK_RESUME_MAP_VERSION_6.to_le_bytes());
    let error = translate(&source, &helpers(directory.path()), &"42".repeat(32)).unwrap_err();
    assert!(format!("{error:#}").contains("older resume map"), "{error:#}");
}

#[test]
fn translated_on_demand_side_modules_still_resume() {
    let directory = tempfile::tempdir().unwrap();
    let options = Options {
        entry_import: "env.fork".into(),
        resume: ResumeMode::OnDemand,
        ..Default::default()
    };
    let source = stamp(instrument_with(&side_source(), options));
    let (output, _) =
        translate_side_module(&source, &helpers(directory.path()), &"42".repeat(32)).unwrap();
    still_resumes(&output);
}

/// `output`'s accessors are translated and every site generates code that
/// reaches memory only through the program.
fn still_resumes(output: &[u8]) {
    // The accessors are translated: they call the access wrappers rather
    // than addressing the group's physical memory directly.
    let named = fork_resume::map::decode_each(
        custom(output, abi::WPK_FORK_RESUME_MAP_SECTION),
        |_, _, _| Ok(()),
    )
    .unwrap();
    // The functions table holds exactly what the map lists as callable,
    // which includes the translator's access wrappers the accessors call.
    assert_eq!(functions_table_length(output), named.callable.len() as u64);
    let (imported, code) = bodies(output);
    for accessor in named.accessors {
        let body = &code[(accessor - imported) as usize];
        assert!(
            !body.iter().any(is_memory_access),
            "accessor {accessor} addresses memory directly: {body:?}"
        );
        assert!(body.iter().any(|op| matches!(op, Operator::Call { .. })));
    }

    // Every site still generates, against the translated program, a module
    // that validates and whose only direct memory traffic is the idle poll
    // of a loop it copied. A module without such a loop imports no memory.
    let program = fork_resume::Program::parse(output, 1 << 16).unwrap();
    let sites: Vec<_> = program.sites().collect();
    assert!(!sites.is_empty());
    for site in sites {
        let generated = fork_resume::generate(&[(&program, output)], &[site]).unwrap();
        Validator::new_with_features(WasmFeatures::all())
            .validate_all(&generated.bytes)
            .unwrap();
        let (_, code) = bodies(&generated.bytes);
        let mut polls = 0;
        for body in &code {
            for (at, op) in body.iter().enumerate() {
                if !addresses_memory(op) {
                    continue;
                }
                let polls_idle = matches!(op, Operator::I32AtomicLoad { memarg }
                        if memarg.offset == u64::from(REPLICA_CHECKPOINT_IDLE))
                    && matches!(body[at - 1], Operator::GlobalGet { .. });
                assert!(polls_idle, "site {site:?} addresses memory with {op:?}");
                polls += 1;
            }
        }
        let imports_memory = Parser::new(0).parse_all(&generated.bytes).any(|payload| {
            let Payload::ImportSection(imports) = payload.unwrap() else {
                return false;
            };
            imports
                .into_imports()
                .any(|import| matches!(import.unwrap().ty, wasmparser::TypeRef::Memory(_)))
        });
        assert_eq!(imports_memory, polls > 0, "site {site:?}");
    }
}

/// Whether `op` reads, writes, waits on or resizes a memory.
fn addresses_memory(op: &Operator<'_>) -> bool {
    let op = format!("{op:?}");
    op.contains("memarg") || op.starts_with("Memory")
}

/// The length of the exported `__wpk_fork_resume_functions` table.
fn functions_table_length(module: &[u8]) -> u64 {
    let mut tables = Vec::new();
    let mut table = None;
    for payload in Parser::new(0).parse_all(module) {
        match payload.unwrap() {
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    if let wasmparser::TypeRef::Table(ty) = import.unwrap().ty {
                        tables.push(ty);
                    }
                }
            }
            Payload::TableSection(reader) => {
                tables.extend(reader.into_iter().map(|table| table.unwrap().ty));
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.unwrap();
                    if export.name == abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT {
                        table = Some(export.index);
                    }
                }
            }
            _ => {}
        }
    }
    tables[table.unwrap() as usize].initial
}
