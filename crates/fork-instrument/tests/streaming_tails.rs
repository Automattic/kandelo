use fork_instrument::streaming::*;

use std::collections::BTreeSet;

use wasm_encoder::ValType;

fn fixture(wide: bool) -> Vec<u8> {
    let source = include_str!("fixtures/streaming_tails.wat")
        .replace("@MEMORY_TYPE@", if wide { "i64" } else { "" })
        .replace("@POINTER@", if wide { "i64" } else { "i32" })
        .replace("@WIDE_PARAMETERS@", &vec!["i64"; 40].join(" "))
        .replace(
            "@WIDE_ARGUMENTS@",
            &vec!["global.get $operand"; 40].join("\n"),
        );
    wat::parse_str(source).unwrap()
}

#[test]
fn tail_plans_reject_stale_points_mismatched_bodies_and_resource_exhaustion() {
    let input = fixture(false);
    let scan = scan(&input).unwrap();
    let types = SourceTypes::new(&scan);
    let body = scan.body_provider(Default::default()).load(3).unwrap();
    let reaching = scan.reaching_from_seeds([0], false).unwrap();
    let mut runtime = NativeRuntime::plan(&scan, Default::default(), 1 << 20).unwrap();
    let environment = FrameEnvironment::discover(&scan, &mut runtime, 1 << 20).unwrap();
    let mut support = ActivationSupportCatalog::new(
        environment,
        runtime.indices(),
        scan.types.as_ref().core_type_count_in_module()
            + runtime.function_declarations().type_count(),
        runtime.imports_plan().helper_function_base() + helper_count(false, false),
        1 << 20,
    )
    .unwrap();
    assert!(
        TailTransferPlan::plan(
            &scan,
            &body,
            &types,
            &mut runtime,
            &reaching.tail_sites,
            &mut support,
            TailLimits {
                metadata_bytes: 0,
                ..Default::default()
            },
        )
        .is_err()
    );
    let wrong_points = [
        body.instructions[0].point,
        ProgramPoint {
            function: body.function,
            offset: usize::MAX,
        },
    ];
    for point in wrong_points {
        assert!(
            TailTransferPlan::plan(
                &scan,
                &body,
                &types,
                &mut runtime,
                &BTreeSet::from([point]),
                &mut support,
                Default::default(),
            )
            .is_err()
        );
    }
    assert!(
        TailTransferPlan::plan(
            &scan,
            &body,
            &types,
            &mut runtime,
            &reaching.tail_sites,
            &mut support,
            TailLimits {
                work: 0,
                ..Default::default()
            },
        )
        .is_err()
    );
    let plan = TailTransferPlan::plan(
        &scan,
        &body,
        &types,
        &mut runtime,
        &reaching.tail_sites,
        &mut support,
        Default::default(),
    )
    .unwrap();
    assert!(plan.emit_function(&body, &mut runtime, 1).is_err());
    let selected = *reaching
        .tail_sites
        .iter()
        .find(|point| point.function == body.function)
        .unwrap();
    assert!(
        plan.rewrite(selected, wasm_encoder::Instruction::Nop)
            .is_err()
    );
    let another = scan.body_provider(Default::default()).load(1).unwrap();
    assert!(plan.emit_function(&another, &mut runtime, 1 << 20).is_err());
    let frozen = support.freeze().unwrap();
    let rebuilt = TailTransferPlan::from_frozen(
        &scan,
        &body,
        &types,
        &mut runtime,
        &reaching.tail_sites,
        &frozen,
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        rebuilt
            .emit_function(&body, &mut runtime, 1 << 20)
            .unwrap()
            .into_raw_body(),
        plan.emit_function(&body, &mut runtime, 1 << 20)
            .unwrap()
            .into_raw_body(),
        "emission-pass rebuilding must use the original frozen helper identities",
    );
    assert!(
        frozen
            .lookup_transport(ActivationCallTarget::Direct(u32::MAX), &[], &[])
            .is_err()
    );
    assert!(
        frozen
            .lookup_transport(
                ActivationCallTarget::Direct(0),
                &vec![ValType::I32; 8192],
                &[]
            )
            .is_err()
    );
    let undiscovered = scan.body_provider(Default::default()).load(4).unwrap();
    assert!(
        TailTransferPlan::from_frozen(
            &scan,
            &undiscovered,
            &types,
            &mut runtime,
            &reaching.tail_sites,
            &frozen,
            Default::default(),
        )
        .is_err(),
        "emission cannot invent the missing reference transport"
    );
}
