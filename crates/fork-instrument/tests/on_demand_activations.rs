//! The shape of an on-demand activation. Nothing re-enters it, so it carries
//! the labels its capture uses and nothing kept for replay: engines read every
//! block of every fork-capable function when they compile a program.
use fork_instrument::streaming::{NativePipeline, PipelineOptions, scan};
use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};

/// The source functions, which come first, as instructions.
fn source_functions(wat: &str, count: usize) -> Vec<Vec<String>> {
    let input = wat::parse_str(wat).unwrap();
    let scan = scan(&input).unwrap();
    let reaching = scan.reaching_from_seeds([0], false).unwrap();
    let mut pipeline = NativePipeline::plan(
        scan,
        reaching,
        PipelineOptions {
            on_demand: true,
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    let mut output = Vec::new();
    pipeline.emit(&mut output).unwrap();
    Validator::new_with_features(WasmFeatures::all())
        .validate_all(&output)
        .unwrap();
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
