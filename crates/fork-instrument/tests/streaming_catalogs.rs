#[path = "support/snapshot.rs"]
mod snapshot;

use fork_instrument::streaming;

#[path = "support/resume.rs"]
mod resume;

fn reference_globals(bytes: &[u8]) -> usize {
    wasmparser::Parser::new(0)
        .parse_all(bytes)
        .filter_map(|payload| {
            if let wasmparser::Payload::GlobalSection(section) = payload.unwrap() {
                Some(
                    section
                        .into_iter()
                        .filter(|global| {
                            matches!(
                                global.as_ref().unwrap().ty.content_type,
                                wasmparser::ValType::Ref(_)
                            )
                        })
                        .count(),
                )
            } else {
                None
            }
        })
        .sum()
}

fn section(bytes: &[u8], name: &str) -> Vec<u8> {
    wasmparser::Parser::new(0)
        .parse_all(bytes)
        .find_map(|payload| {
            if let wasmparser::Payload::CustomSection(section) = payload.unwrap() {
                (section.name() == name).then(|| section.data().to_vec())
            } else {
                None
            }
        })
        .unwrap()
}

fn run(input: &[u8], wide: bool, script: &str) {
    let scan = streaming::scan(input).unwrap();
    let exports = scan
        .exports
        .iter()
        .filter(|(_, kind, _)| *kind == wasmparser::ExternalKind::Func)
        .map(|(name, _, index)| format!("{index}\t{name}\n"))
        .collect::<String>();
    let width = if wide { "1" } else { "0" };
    resume::run(input, 1, script, &[width, &scan.functions.len().to_string(), &exports]);
}

#[test]
fn original_functions_and_static_roots_keep_a_fresh_identity_across_a_fork() {
    for wide in [false, true] {
        let input = wat::parse_str(
            include_str!("fixtures/streaming_catalogs.wat")
                .replace("@WIDTH@", if wide { "i64" } else { "" })
                .replace("@POINTER@", if wide { "i64" } else { "i32" }),
        )
        .unwrap();
        let output = resume::prepare(&input);
        assert_eq!(
            reference_globals(&output),
            reference_globals(&input),
            "harvest must not hoist allocations into private reference globals"
        );
        let name = "kandelo.wpk_fork.static_root_catalog";
        snapshot::check(&input, name, section(&output, name));
        run(&input, wide, include_str!("fixtures/streaming_catalogs.mjs"));
    }
}

#[test]
fn declared_allocating_elements_have_no_post_instantiation_identity_to_harvest() {
    let input = wat::parse_str(
        r#"(module
      (type $pair (struct (field i32)))
      (import "h" "fork" (func $fork (param i32) (result i32)))
      (memory 4)
      (elem declare (ref $pair) (struct.new $pair (i32.const 88)))
      (func (export "checkpoint") (result i32) i32.const 3 call $fork))"#,
    )
    .unwrap();
    run(&input, false, include_str!("fixtures/streaming_catalogs_declared.mjs"));
}
