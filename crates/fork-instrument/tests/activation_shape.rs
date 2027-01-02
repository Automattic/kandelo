//! The shape of an activation. Nothing re-enters it, so it carries only the
//! labels its capture uses: engines read every block of every fork-capable
//! function when they compile a program.
use fork_instrument::streaming::{NativePipeline, PipelineOptions, scan};
use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};

fn instrument(wat: &str) -> Vec<u8> {
    let input = wat::parse_str(wat).unwrap();
    let scan = scan(&input).unwrap();
    let reaching = scan.reaching_from_seeds([0], false).unwrap();
    let mut pipeline = NativePipeline::plan(
        scan,
        reaching,
        PipelineOptions::default(),
        Default::default(),
    )
    .unwrap();
    let mut output = Vec::new();
    pipeline.emit(&mut output).unwrap();
    Validator::new_with_features(WasmFeatures::all())
        .validate_all(&output)
        .unwrap();
    output
}

/// The source functions, which come first, as instructions.
fn source_functions(wat: &str, count: usize) -> Vec<Vec<String>> {
    let output = instrument(wat);
    Parser::new(0)
        .parse_all(&output)
        .filter_map(|payload| match payload.unwrap() {
            Payload::CodeSectionEntry(body) => Some(body),
            _ => None,
        })
        .take(count)
        .map(|body| {
            let operators = body.get_operators_reader().unwrap();
            operators
                .into_iter()
                .map(|op| match op.unwrap() {
                    Operator::Call { function_index } => format!("Call {function_index}"),
                    Operator::LocalSet { .. } => "LocalSet".into(),
                    Operator::LocalGet { .. } => "LocalGet".into(),
                    op => format!("{op:?}").split([' ', '{']).next().unwrap().into(),
                })
                .collect()
        })
        .collect()
}

fn count(body: &[String], op: &str) -> usize {
    body.iter().filter(|other| *other == op).count()
}

#[test]
fn an_activation_has_one_block_and_one_try_table_of_its_own() {
    // Forks in both arms of an `if`, before and after a loop that forks.
    let bodies = source_functions(
        r#"(module
        (import "h" "fork" (func $fork (result i32)))
        (memory 2)
        (func (param i32) (result i32) (local i32)
          (local.set 1 (call $fork))
          (if (local.get 0)
            (then (local.set 1 (call $fork)))
            (else (return (call $fork))))
          (loop $again (br_if $again (call $fork)))
          (i32.add (local.get 1) (call $fork)))
        (func (param i64) (result i32) (call $fork)))"#,
        2,
    );
    for (body, blocks) in bodies.iter().zip([1, 1]) {
        assert_eq!(count(body, "Block"), blocks, "{body:?}");
        assert_eq!(count(body, "TryTable"), 1, "{body:?}");
        assert!(
            !body.windows(2).any(|pair| pair == ["Block", "End"]),
            "empty block in {body:?}"
        );
        // Source returns are returns, and the save is the end of the body.
        assert_eq!(count(body, "Br"), 0, "{body:?}");
        assert_eq!(count(body, "Unreachable"), 0, "{body:?}");
        assert_eq!(count(body, "Throw"), 0, "{body:?}");
    }
    assert_eq!(count(&bodies[0], "Return"), 2, "{:?}", bodies[0]);
    assert_eq!(count(&bodies[1], "Return"), 1, "{:?}", bodies[1]);
    // Both return an i32, so they leave a finished save through one helper.
    let last = |body: &[String]| body[body.len() - 2..].to_vec();
    assert!(last(&bodies[0])[0].starts_with("Call "), "{:?}", bodies[0]);
    assert_eq!(last(&bodies[0]), last(&bodies[1]));
}

/// A large C++ library has tens of thousands of globals that only hold an
/// address. Generated resume code imports those its functions read.
#[test]
fn resume_exports_leave_out_address_globals_no_activation_uses() {
    let output = instrument(
        r#"(module
        (import "h" "fork" (func $fork (result i32)))
        (import "GOT.mem" "used" (global $used (mut i32)))
        (import "GOT.mem" "unused" (global $unused (mut i32)))
        (import "env" "__stack_limit" (global $limit (mut i32)))
        (memory 2)
        (global $constant_used i32 (i32.const 1))
        (global $constant_unused i32 (i32.const 2))
        (global $state (mut i32) (i32.const 3))
        (func (result i32)
          (i32.add
            (i32.add (global.get $used) (global.get $constant_used))
            (call $fork)))
        (func (result i32)
          (i32.add (global.get $unused) (global.get $constant_unused))))"#,
    );
    let prefix = wasm_posix_program_abi::abi::KANDELO_FORK_RESUME_GLOBAL_EXPORT_PREFIX;
    let mut exported = Vec::new();
    let mut source_globals = Vec::new();
    let mut globals = 0;
    for payload in Parser::new(0).parse_all(&output) {
        match payload.unwrap() {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.unwrap();
                    if matches!(import.ty, wasmparser::TypeRef::Global(_)) {
                        source_globals.push((globals, import.name.to_string()));
                        globals += 1;
                    }
                }
            }
            Payload::GlobalSection(section) => {
                for (offset, global) in section.into_iter().enumerate() {
                    let mut value = global.unwrap().init_expr.get_operators_reader();
                    if let (Operator::I32Const { value }, 0..3) = (value.read().unwrap(), offset) {
                        source_globals.push((globals, value.to_string()));
                    }
                    globals += 1;
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    if let Some(index) = export.unwrap().name.strip_prefix(prefix) {
                        exported.push(index.parse::<u32>().unwrap());
                    }
                }
            }
            _ => {}
        }
    }
    let left_out: Vec<_> = source_globals
        .iter()
        .filter(|(index, _)| !exported.contains(index))
        .map(|(_, name)| name.as_str())
        .collect();
    assert_eq!(left_out, ["unused", "2"]);
    // Those the instrumenter adds are all there.
    assert_eq!(exported.len(), globals as usize - 2);
}

/// The transform does not lower the older exception syntax. A function off
/// the fork path may use it.
#[test]
fn a_legacy_exception_handler_is_refused_only_on_a_fork_path() {
    let module = |handler: &str, forks: &str| {
        let text = format!(
            r#"(module
            (import "kernel" "kernel_fork" (func $fork (param i32) (result i32)))
            (memory 1)
            (tag $failure)
            (func $forks {forks} (drop (call $fork (i32.const 0))))
            (func $plain {handler})
            (func (export "_start") (call $forks) (call $plain)))"#
        );
        fork_instrument::instrument(&wat::parse_str(text).unwrap(), &Default::default())
    };
    let handlers = [
        "try throw $failure catch $failure end",
        "try throw $failure catch_all end",
        "try try throw $failure delegate 0 catch_all end",
    ];
    for handler in handlers {
        module(handler, "").unwrap();
        let error = format!("{:#}", module("", handler).unwrap_err());
        assert!(
            error.contains(
                "function forks has a legacy exception handler on a fork path; build it with \
                 -wasm-use-legacy-eh=false"
            ),
            "{error}"
        );
    }
}
