//! Runtime injection.
//!
//! After instrumentation, every module must expose the five control
//! exports with the documented ABI. We verify this by:
//!
//! - Re-parsing the instrumented module with walrus.
//! - Checking the named exports are present, point to functions with
//!   the expected signatures.
//! - Checking the two globals are present and mutable with the
//!   correct types.
//! - Independently validating via wasmparser that the emitted module
//!   is well-formed.

use fork_instrument::linked_frames::{
    FrameFormatDescriptor, LINKED_FRAME_FORMAT_SECTION, PointerWidth,
};
use fork_instrument::runtime::names;
use fork_instrument::{Options, UNWIND_TRANSPORT_SECTION, UNWIND_TRANSPORT_VERSION, instrument};
use walrus::{ExportItem, ImportKind, Module, ValType};
use wasm_posix_program_abi::abi::{
    KANDELO_FORK_CAP_ACTIVATION_STATE_SAFE, KANDELO_FORK_CAP_DYLINK_MAIN, KANDELO_FORK_CAP_ON_DEMAND_RESUME,
    KANDELO_FORK_CAP_SIDE_ENTRY, KANDELO_FORK_CAPABILITIES_SECTION, KANDELO_FORK_CAPABILITIES_VERSION,
    KANDELO_FORK_REFERENCE_CODEC_IMPORT_MODULE, KANDELO_FORK_IMPORTED_GLOBALS_SECTION,
    KANDELO_FORK_MODULE_STATE_FORMAT_SECTION,
};
use wasm_posix_program_abi::program_extensions::{continuation_library_v1, fork_resume_v1};
use wasmparser::{Parser, Payload};

const CONTROLS: [&str; 5] = [
    names::EXPORT_UNWIND_BEGIN,
    names::EXPORT_UNWIND_END,
    names::EXPORT_REWIND_BEGIN,
    names::EXPORT_REWIND_END,
    names::EXPORT_STATE,
];

fn instrument_wat(wat_src: &str) -> Vec<u8> {
    let bytes = wat::parse_str(wat_src).expect("wat parse");
    instrument(&bytes, &Options::default()).expect("instrument")
}

fn validate(bytes: &[u8]) {
    let mut validator =
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::default());
    validator.validate_all(bytes).expect("valid wasm");
}

fn fork_capabilities(bytes: &[u8]) -> Vec<Vec<u8>> {
    Parser::new(0)
        .parse_all(bytes)
        .filter_map(|payload| match payload.expect("parse payload") {
            Payload::CustomSection(section) if section.name() == KANDELO_FORK_CAPABILITIES_SECTION => {
                Some(section.data().to_vec())
            }
            _ => None,
        })
        .collect()
}

fn export_function_id(module: &Module, name: &str) -> walrus::FunctionId {
    let export = module
        .exports
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("export `{name}` not found"));
    match export.item {
        ExportItem::Function(id) => id,
        _ => panic!("export `{name}` is not a function"),
    }
}

// Private global names may differ across emitters. Resolve their owners through
// the public controls: state reads its global, unwind_begin writes state and buf.
fn runtime_globals(module: &Module) -> (&walrus::Global, &walrus::Global) {
    let control = |name| {
        let id = export_function_id(module, name);
        let walrus::FunctionKind::Local(local) = &module.funcs.get(id).kind else {
            panic!("runtime control must be defined")
        };
        &local.block(local.entry_block()).instrs
    };
    let state = control(names::EXPORT_STATE)
        .iter()
        .find_map(|(instr, _)| {
            if let walrus::ir::Instr::GlobalGet(get) = instr {
                Some(get.global)
            } else {
                None
            }
        })
        .expect("state accessor reads its global");
    let buf = control(names::EXPORT_UNWIND_BEGIN)
        .iter()
        .find_map(|(instr, _)| {
            if let walrus::ir::Instr::GlobalSet(set) = instr {
                (set.global != state).then_some(set.global)
            } else {
                None
            }
        })
        .expect("unwind begin stores its buffer pointer");
    (module.globals.get(state), module.globals.get(buf))
}

fn func_signature(module: &Module, id: walrus::FunctionId) -> (Vec<ValType>, Vec<ValType>) {
    let ty_id = module.funcs.get(id).ty();
    let ty = module.types.get(ty_id);
    (ty.params().to_vec(), ty.results().to_vec())
}

const EMPTY_MODULE_WITH_FORK: &str = r#"
    (module
      (import "kernel" "kernel_fork" (func $fork (result i32)))
      (memory 1))
"#;

#[test]
fn instrumented_module_validates() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    validate(&bytes);
}

#[test]
fn preinstrumented_artifact_cannot_be_restamped_as_activation_safe() {
    let once = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let error = instrument(&once, &Options::default())
        .expect_err("an existing fork transform must not be restamped");
    let message = error.to_string();
    assert!(
        message.contains("input already contains wasm-fork-instrument"),
        "{message}"
    );
    assert!(message.contains("raw linker output"), "{message}");
}

#[test]
fn source_module_cannot_spoof_private_global_catalog_exports() {
    let bytes = wat::parse_str(
        r#"
        (module
          (global $value (mut i32) (i32.const 0))
          (export "__kandelo_fork_global_1" (global $value))
          (memory 1))
        "#,
    )
    .expect("wat parse");
    let error = instrument(&bytes, &Options::default())
        .expect_err("a source export must not collide with the private global catalog");
    let message = error.to_string();
    assert!(
        message.contains("input already contains wasm-fork-instrument"),
        "{message}"
    );
    assert!(message.contains("raw linker output"), "{message}");
}

#[test]
fn source_module_cannot_spoof_private_table_catalog_exports() {
    let bytes = wat::parse_str(
        r#"
        (module
          (table $value 1 funcref)
          (export "__kandelo_fork_table_1" (table $value))
          (memory 1))
        "#,
    )
    .expect("wat parse");
    let error = instrument(&bytes, &Options::default())
        .expect_err("a source export must not collide with the private table catalog");
    assert!(
        error
            .to_string()
            .contains("input already contains wasm-fork-instrument")
    );
}

#[test]
fn linked_runtime_imports_transaction_hooks_and_emits_exact_prefix_metadata() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    for (name, _, _) in fork_resume_v1::FUNCTIONS {
        assert!(
            module
                .imports
                .iter()
                .any(|import| import.module == fork_resume_v1::MODULE && import.name == *name),
            "missing linked continuation import {name}",
        );
    }

    let descriptors: Vec<_> = Parser::new(0)
        .parse_all(&bytes)
        .filter_map(|payload| match payload.expect("parse payload") {
            Payload::CustomSection(section) if section.name() == LINKED_FRAME_FORMAT_SECTION => {
                Some(FrameFormatDescriptor::decode(section.data()).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        descriptors,
        vec![FrameFormatDescriptor::current(PointerWidth::Wasm32, 24)],
    );
}

#[test]
fn linked_runtime_imports_exact_private_unwind_tag_and_metadata() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    let imports: Vec<_> = module
        .imports
        .iter()
        .filter(|import| {
            import.module == names::IMPORT_UNWIND_TAG_MODULE
                && import.name == names::IMPORT_UNWIND_TAG
        })
        .collect();
    assert_eq!(imports.len(), 1, "private transport must have one owner");
    let tag = match imports[0].kind {
        ImportKind::Tag(tag) => tag,
        ref other => panic!("private unwind transport must be a tag, got {other:?}"),
    };
    let tag_ty = module.types.get(module.tags.get(tag).ty());
    assert!(
        tag_ty.params().is_empty(),
        "unwind tag payload must be empty"
    );
    assert!(tag_ty.results().is_empty(), "tag type cannot return values");

    let metadata: Vec<_> = Parser::new(0)
        .parse_all(&bytes)
        .filter_map(|payload| match payload.expect("parse payload") {
            Payload::CustomSection(section) if section.name() == UNWIND_TRANSPORT_SECTION => {
                Some(section.data().to_vec())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        metadata,
        vec![vec![UNWIND_TRANSPORT_VERSION, 0]],
        "host must be able to reject a lookalike tag with a different contract",
    );
}

#[test]
fn state_only_side_activation_carries_exact_private_unwind_metadata() {
    let bytes = instrument_wat(
        r#"(module
          (@custom "dylink.0" (before first) "state-only")
          (memory 1))"#,
    );
    let metadata: Vec<_> = Parser::new(0)
        .parse_all(&bytes)
        .filter_map(|payload| match payload.expect("parse payload") {
            Payload::CustomSection(section) if section.name() == UNWIND_TRANSPORT_SECTION => {
                Some(section.data().to_vec())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        metadata,
        vec![vec![UNWIND_TRANSPORT_VERSION, 0]],
        "uniform ABI 43 state helpers require the same exact-tag descriptor",
    );
}

#[test]
fn raw_module_cannot_preclaim_reserved_unwind_transport() {
    let bytes = wat::parse_str(
        r#"
        (module
          (import "kernel" "kernel_fork" (func $fork (result i32)))
          (import "env" "__kandelo_fork_unwind" (tag $unwind))
          (memory 1)
          (func (export "run") (result i32)
            call $fork))
        "#,
    )
    .expect("wat parse");
    let message = instrument(&bytes, &Options::default())
        .expect_err("reserved private tag collision must fail before rewrite")
        .to_string();
    assert!(
        message.contains("reserved private fork runtime hook"),
        "{message}"
    );
    assert!(message.contains("env"), "{message}");
}

#[test]
fn plain_catches_do_not_expand_fixed_prefix_metadata() {
    let bytes = instrument_wat(
        r#"
        (module
          (import "kernel" "kernel_fork" (func $fork (result i32)))
          (tag $payload (param i32))
          (memory 1)
          (func (export "run") (param $value i32) (result i32)
            (block $handler (result i32)
              (try_table (catch $payload $handler)
                local.get $value
                throw $payload
                unreachable)
              unreachable)
            drop
            call $fork))
        "#,
    );
    let descriptors: Vec<_> = Parser::new(0)
        .parse_all(&bytes)
        .filter_map(|payload| match payload.expect("parse payload") {
            Payload::CustomSection(section) if section.name() == LINKED_FRAME_FORMAT_SECTION => {
                Some(FrameFormatDescriptor::decode(section.data()).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        descriptors,
        vec![FrameFormatDescriptor::current(PointerWidth::Wasm32, 24)],
        "plain-catch activation state belongs in function frames, not the module prefix",
    );
}

#[test]
fn memory64_plain_catches_do_not_expand_fixed_prefix_metadata() {
    let bytes = instrument_wat(
        r#"
        (module
          (import "kernel" "kernel_fork" (func $fork (result i32)))
          (tag $payload (param i32))
          (memory i64 1)
          (func (export "run") (param $value i32) (result i32)
            (block $handler (result i32)
              (try_table (catch $payload $handler)
                local.get $value
                throw $payload
                unreachable)
              unreachable)
            drop
            call $fork))
        "#,
    );
    let descriptors: Vec<_> = Parser::new(0)
        .parse_all(&bytes)
        .filter_map(|payload| match payload.expect("parse payload") {
            Payload::CustomSection(section) if section.name() == LINKED_FRAME_FORMAT_SECTION => {
                Some(FrameFormatDescriptor::decode(section.data()).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        descriptors,
        vec![FrameFormatDescriptor::current(PointerWidth::Wasm64, 32)],
        "memory64 plain-catch state belongs in function frames",
    );
}

#[test]
fn dylink_module_without_local_fork_seed_has_the_uniform_fork_contract() {
    let bytes = instrument_wat(
        r#"(module
          (@custom "dylink.0" (before first) "side")
          (memory 1)
          (func (export "run")))"#,
    );
    let module = Module::from_buffer(&bytes).unwrap();
    let functions = |module: &str, names: &[&'static str]| -> Vec<(String, &'static str)> {
        names.iter().map(|&name| (module.to_owned(), name)).collect()
    };
    let vectors = [
        names::IMPORT_REFERENCE_VECTOR_BEGIN,
        names::IMPORT_REFERENCE_VECTOR_APPEND,
        names::IMPORT_REFERENCE_VECTOR_FINISH,
        names::IMPORT_REFERENCE_VECTOR_GET,
    ];
    let storage: Vec<_> = fork_resume_v1::FUNCTIONS.iter().map(|&(name, _, _)| name).collect();
    for (owner, name) in [
        functions(KANDELO_FORK_REFERENCE_CODEC_IMPORT_MODULE, &vectors),
        functions(fork_resume_v1::MODULE, &storage),
    ]
    .concat()
    {
        assert!(
            module.imports.iter().any(|import| {
                import.module == owner
                    && import.name == name
                    && matches!(import.kind, ImportKind::Function(_))
            }),
            "state-only side module is missing linked function import {owner}.{name}",
        );
    }
    // An imported table moves the tables a module defines from their indices.
    let tables: Vec<_> = module
        .imports
        .iter()
        .filter(|import| matches!(import.kind, ImportKind::Table(_)))
        .map(|import| import.name.as_str())
        .collect();
    assert_eq!(tables, [continuation_library_v1::SITES_TABLE]);
    assert!(
        module.exports.iter().any(|export| export.name == fork_resume_v1::IN_PLACE_TABLE
            && matches!(export.item, ExportItem::Table(_))),
        "state-only side module does not export its in-place table",
    );
    for name in CONTROLS {
        assert!(
            module.exports.iter().any(|export| export.name == name),
            "state-only side module is missing linked export {name}",
        );
    }
    for section_name in [
        KANDELO_FORK_CAPABILITIES_SECTION,
        LINKED_FRAME_FORMAT_SECTION,
        KANDELO_FORK_MODULE_STATE_FORMAT_SECTION,
        KANDELO_FORK_IMPORTED_GLOBALS_SECTION,
    ] {
        assert_eq!(
            module
                .customs
                .iter()
                .filter(|(_, section)| section.name() == section_name)
                .count(),
            1,
            "state-only side module must carry exactly one {section_name} descriptor",
        );
    }
}

#[test]
fn reference_vector_finish_import_returns_a_canonical_ordinal() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    let finish = module
        .imports
        .iter()
        .find_map(|import| {
            (import.module == KANDELO_FORK_REFERENCE_CODEC_IMPORT_MODULE
                && import.name == names::IMPORT_REFERENCE_VECTOR_FINISH)
                .then(|| match import.kind {
                    ImportKind::Function(function) => Some(function),
                    _ => None,
                })
                .flatten()
        })
        .expect("reference-vector finish import");
    assert_eq!(
        func_signature(&module, finish),
        (vec![ValType::I32], vec![ValType::I32]),
        "finish consumes a transient builder handle and returns its canonical wire ordinal",
    );
}

#[test]
fn marks_dlopen_main_indirect_boundary_separately() {
    let wat = r#"
        (module
          (import "kernel" "kernel_fork" (func $fork (result i32)))
          (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func $dlsym (param i32 i32 i32) (result i32)))
          (type $callback (func (result i32)))
          (table 1 funcref)
          (memory 1)
          (func (export "dispatch") (result i32)
            i32.const 0
            call_indirect (type $callback)))
    "#;
    let output = instrument_wat(wat);
    assert_eq!(
        fork_capabilities(&output),
        vec![vec![
            KANDELO_FORK_CAPABILITIES_VERSION,
            KANDELO_FORK_CAP_DYLINK_MAIN
                | KANDELO_FORK_CAP_ACTIVATION_STATE_SAFE
                | KANDELO_FORK_CAP_ON_DEMAND_RESUME,
        ]],
    );
}

#[test]
fn marks_env_fork_side_entry_separately() {
    let input = wat::parse_str(
        r#"
        (module
          (import "env" "fork" (func $fork (result i32)))
          (memory 1)
          (func (export "side_fork") (result i32) call $fork))
        "#,
    )
    .expect("wat parse");
    let output = instrument(
        &input,
        &Options {
            entry_import: "env.fork".into(),
            ..Options::default()
        },
    )
    .expect("instrument side");
    assert_eq!(
        fork_capabilities(&output),
        vec![vec![
            KANDELO_FORK_CAPABILITIES_VERSION,
            KANDELO_FORK_CAP_SIDE_ENTRY
                | KANDELO_FORK_CAP_ACTIVATION_STATE_SAFE
                | KANDELO_FORK_CAP_ON_DEMAND_RESUME,
        ]],
    );
}

#[test]
fn dylink_module_without_env_fork_claims_complete_side_boundaries() {
    let input = wat::parse_str(
        r#"
        (module
          (@custom "dylink.0" (before first) "side")
          (import "env" "side_b" (func $side_b (result i32)))
          (memory 1)
          (func (export "side_a") (result i32) call $side_b))
        "#,
    )
    .expect("wat parse");
    let output = instrument(&input, &Options::default()).expect("instrument side boundaries");
    validate(&output);
    assert_eq!(
        fork_capabilities(&output),
        vec![vec![
            KANDELO_FORK_CAPABILITIES_VERSION,
            KANDELO_FORK_CAP_SIDE_ENTRY
                | KANDELO_FORK_CAP_ACTIVATION_STATE_SAFE
                | KANDELO_FORK_CAP_ON_DEMAND_RESUME,
        ]],
        "SIDE_ENTRY means every cross-module activation boundary is covered, \
         even when fork itself is downstream in another module",
    );
}

#[test]
fn generic_runtime_exports_do_not_claim_side_or_dylink_coverage() {
    let output = instrument_wat(EMPTY_MODULE_WITH_FORK);
    assert_eq!(
        fork_capabilities(&output),
        vec![vec![
            KANDELO_FORK_CAPABILITIES_VERSION,
            KANDELO_FORK_CAP_ACTIVATION_STATE_SAFE | KANDELO_FORK_CAP_ON_DEMAND_RESUME,
        ]],
    );
}

#[test]
fn injects_state_global_mutable_i32_init_zero() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();

    let (state_global, _) = runtime_globals(&module);

    assert_eq!(state_global.ty, ValType::I32);
    assert!(state_global.mutable, "state global must be mutable");
    assert!(matches!(
        state_global.kind,
        walrus::GlobalKind::Local(walrus::ConstExpr::Value(walrus::ir::Value::I32(0)))
    ));
}

#[test]
fn injects_buf_global_matches_memory_ptr_width_wasm32() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK); // memory 1 => wasm32
    let module = Module::from_buffer(&bytes).unwrap();

    let (_, buf_global) = runtime_globals(&module);

    assert_eq!(buf_global.ty, ValType::I32, "wasm32 buf should be i32");
    assert!(buf_global.mutable);
}

#[test]
fn injects_buf_global_matches_memory_ptr_width_wasm64() {
    let wat = r#"
        (module
          (import "kernel" "kernel_fork" (func $fork (result i32)))
          (memory i64 1))
    "#;
    let bytes = instrument_wat(wat);
    let module = Module::from_buffer(&bytes).unwrap();

    let (_, buf_global) = runtime_globals(&module);

    assert_eq!(buf_global.ty, ValType::I64, "wasm64 buf should be i64");
}

#[test]
fn exports_unwind_begin_taking_ptr() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    let id = export_function_id(&module, names::EXPORT_UNWIND_BEGIN);
    let (params, results) = func_signature(&module, id);
    assert_eq!(params, vec![ValType::I32]);
    assert_eq!(results, Vec::<ValType>::new());
}

#[test]
fn exports_unwind_end_taking_no_args_returning_nothing() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    let id = export_function_id(&module, names::EXPORT_UNWIND_END);
    let (params, results) = func_signature(&module, id);
    assert_eq!(params, Vec::<ValType>::new());
    assert_eq!(results, Vec::<ValType>::new());
}

#[test]
fn exports_rewind_begin_taking_ptr() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    let id = export_function_id(&module, names::EXPORT_REWIND_BEGIN);
    let (params, results) = func_signature(&module, id);
    assert_eq!(params, vec![ValType::I32]);
    assert_eq!(results, Vec::<ValType>::new());
}

#[test]
fn exports_state_returning_i32() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();
    let id = export_function_id(&module, names::EXPORT_STATE);
    let (params, results) = func_signature(&module, id);
    assert_eq!(params, Vec::<ValType>::new());
    assert_eq!(results, vec![ValType::I32]);
}

#[test]
fn nothing_but_the_five_controls_starts_or_ends_a_fork() {
    let bytes = instrument_wat(EMPTY_MODULE_WITH_FORK);
    let module = Module::from_buffer(&bytes).unwrap();

    for name in CONTROLS {
        assert!(
            module.exports.iter().any(|e| e.name == name),
            "export `{name}` missing"
        );
    }
    // A host resumes frames through code it generates, so no export of the
    // module restarts or re-enters its functions.
    for name in [
        "kandelo_fork_abort_begin",
        "kandelo_fork_abort_end",
        "kandelo_fork_resume_start",
        "kandelo_fork_resume_thread",
        "kandelo_fork_resume_sink",
        "__kandelo_fork_resume_catalog",
        "__kandelo_fork_resume_table_v1",
    ] {
        assert!(
            !module.exports.iter().any(|e| e.name == name),
            "export `{name}` present"
        );
    }
}
