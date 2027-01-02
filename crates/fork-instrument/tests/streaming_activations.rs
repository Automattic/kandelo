use fork_instrument::streaming::*;
use std::collections::BTreeSet;
use wasm_encoder::{ValType, reencode::Reencode};

#[test]
fn large_simple_support_catalog_fits_its_metadata_budget() {
    // Large C++ tools have many simple callees. Their shared signatures and
    // compact helper records must fit without treating each as a 2 KiB object.
    const FUNCTIONS: u32 = 10_000;
    let input = wat::parse_str(format!(
        "(module (memory 1) {})",
        "(func)".repeat(FUNCTIONS as usize)
    ))
    .unwrap();
    let scan = scan(&input).unwrap();
    let mut runtime = NativeRuntime::plan(&scan, Default::default(), 1 << 24).unwrap();
    let environment = FrameEnvironment::discover(&scan, &mut runtime, 1 << 24).unwrap();
    let first_type = scan.types.as_ref().core_type_count_in_module()
        + runtime.function_declarations().type_count();
    let first_function = runtime.imports_plan().helper_function_base() + helper_count(false, false);
    let mut catalog = ActivationSupportCatalog::new(
        environment,
        runtime.indices(),
        first_type,
        first_function,
        1 << 24,
    )
    .unwrap();
    for function in 0..FUNCTIONS {
        let target = ActivationCallTarget::Direct(runtime.function_index(function).unwrap());
        let helper = catalog.transport(target, &[], &[]).unwrap();
        assert_eq!(helper, first_function + function + 1);
        assert_eq!(catalog.transport(target, &[], &[]).unwrap(), helper);
    }
    let frozen = catalog.freeze().unwrap();
    assert_eq!(frozen.declarations().function_count(), FUNCTIONS + 1);
    assert_eq!(frozen.declarations().type_count(), 2);

    // The same guard must still reject a request that cannot fit, without
    // consuming an index or leaving a half-interned declaration behind.
    let mut bounded = ActivationSupportCatalog::new(
        environment,
        runtime.indices(),
        first_type,
        first_function,
        2048,
    )
    .unwrap();
    assert!(
        bounded
            .transport(ActivationCallTarget::Direct(0), &[], &[])
            .is_err()
    );
    assert_eq!(bounded.freeze().unwrap().declarations().function_count(), 1);
}

#[test]
fn reference_helpers_enforce_budgets() {
    let input = wat::parse_str(
        r#"(module
          (import "h" "fork" (func $fork))
          (memory 1)
          (func (param externref) call $fork))"#,
    )
    .unwrap();
    let scan = scan(&input).unwrap();
    let source_types = SourceTypes::new(&scan);
    let mut runtime = NativeRuntime::plan(&scan, Default::default(), 1 << 20).unwrap();
    assert!(FrozenReferenceKinds::new(&scan, &mut runtime, 0).is_err());
    let kinds = FrozenReferenceKinds::new(&scan, &mut runtime, 1 << 20).unwrap();
    let environment = FrameEnvironment::discover(&scan, &mut runtime, 1 << 20).unwrap();
    let body = scan.body_provider(Default::default()).load(1).unwrap();
    let plan = NativeActivationPlan::plan(
        &scan,
        &body,
        &source_types,
        &mut runtime,
        environment,
        &BTreeSet::from([0]),
        Default::default(),
    )
    .unwrap();
    let references = &plan.continuation.references;
    assert!(NativeReferenceIo::plan(references, &kinds, 0).is_err());
    let io = NativeReferenceIo::plan(references, &kinds, 1 << 20).unwrap();
    let mut output = plan.continuation.frame.new_function();
    let error = io
        .emit_save(
            references,
            &plan.continuation.frame,
            environment,
            runtime.indices(),
            &mut output,
            1,
        )
        .unwrap_err();
    assert!(error.to_string().contains("budget"), "{error:#}");

    let first_type = scan.types.as_ref().core_type_count_in_module()
        + runtime.function_declarations().type_count();
    let first_function = runtime.imports_plan().helper_function_base() + helper_count(false, false);
    let mut catalog = ActivationSupportCatalog::new(
        environment,
        runtime.indices(),
        first_type,
        first_function,
        8192,
    )
    .unwrap();
    // Failed requests must leave the declaration/index sequence usable.
    assert!(
        catalog
            .transport(ActivationCallTarget::Direct(0), &[ValType::I32; 32], &[])
            .is_err()
    );
    let helper = catalog
        .transport(ActivationCallTarget::Direct(0), &[], &[])
        .unwrap();
    assert_eq!(helper, first_function + 1);
    let frozen = catalog.freeze().unwrap();
    assert_eq!(frozen.declarations().function_count(), 2);
    assert!(frozen.emit_helper(0, 1).is_err());
    assert!(frozen.emit_helper(1, 1).is_err());
}
