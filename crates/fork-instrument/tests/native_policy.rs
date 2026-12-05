use fork_instrument::{
    Options, PlanSource,
    contract_inventory::{ArtifactAbiVersion, artifact_identity},
    native,
    streaming::*,
};

fn options() -> Options {
    Options {
        sinks: false,
        ..Default::default()
    }
}

#[test]
fn duplicate_entries_and_every_side_module_import_seed_the_closure() {
    let input = wat::parse_str(
        r#"(module
        (import "kernel" "kernel_fork" (func $first (result i32)))
        (import "kernel" "kernel_fork" (func $second (result i32)))
        (import "other" "callback" (func $callback))
        (func $a (result i32) call $first)
        (func $b (result i32) call $second)
        (func $c call $callback))"#,
    )
    .unwrap();
    let main = native::analyze(&input, &options(), Default::default()).unwrap();
    assert_eq!(main.decision.entry_imports, [0, 1]);
    assert!(main.reaching.activations.contains(&3));
    assert!(main.reaching.activations.contains(&4));
    assert!(!main.reaching.activations.contains(&5));
    let side = native::analyze(
        &input,
        &Options {
            entry_import: "env.fork".into(),
            ..options()
        },
        Default::default(),
    )
    .unwrap();
    assert!(side.decision.side_module);
    assert!(side.reaching.activations.contains(&5));
    assert_eq!(side.decision.source, PlanSource::Closure);
}

#[test]
fn loader_only_modules_freeze_the_generated_boundary_and_nonforking_inputs_stay_out() {
    let input = wat::parse_str(
        r#"(module
        (import "env" "__wasm_dlopen" (func $load (param i32 i32) (result i32)))
        (func $root (export "root") (result i32) i32.const 16 i32.const 8 call $load))"#,
    )
    .unwrap();
    let analysis = native::analyze(&input, &Options::default(), Default::default()).unwrap();
    assert!(analysis.decision.participates && analysis.decision.dynamic_linker);
    assert!(analysis.reaching.control_reachable.contains(&0));
    let (mut pipeline, _) = analysis.freeze(Default::default()).unwrap();
    let mut output = Vec::new();
    pipeline.emit(&mut output).unwrap();
    wasmparser::Validator::new_with_features(features())
        .validate_all(&output)
        .unwrap();
    let plain = wat::parse_str("(module (func))").unwrap();
    let analysis = native::analyze(&plain, &Options::default(), Default::default()).unwrap();
    assert!(!analysis.decision.participates);
    assert!(analysis.freeze(Default::default()).is_err());
}

#[test]
fn dlopen_main_without_a_fork_entry_instruments_nothing_under_traced_entries() {
    // WHY: no main-program function can fork, and the hosts coordinate a side
    // module's fork only in a main program with the fork entry, so no
    // main-program frame can be on a fork path.
    let input = wat::parse_str(
        r#"(module
        (import "env" "__wasm_dlopen" (func $load (param i32 i32) (result i32)))
        (table 1 funcref)
        (type $callback (func (result i32)))
        (func $root (export "root") (result i32)
          i32.const 16 i32.const 8 call $load
          i32.const 0 call_indirect (type $callback)
          i32.add))"#,
    )
    .unwrap();
    let analysis = native::analyze(&input, &Options::default(), Default::default()).unwrap();
    assert!(analysis.decision.participates && analysis.decision.dynamic_linker);
    assert_eq!(analysis.decision.source, PlanSource::NoForkEntry);
    assert!(
        analysis
            .reaching
            .activations
            .iter()
            .all(|function| *function < 1)
    );
    assert!(!analysis.reaching.control_reachable.contains(&1));
    assert!(analysis.decision.dlopen_contract.is_none());
    let output = native::instrument(&input, &Options::default(), Default::default()).unwrap();
    let bytes = output.bytes.bytes();
    wasmparser::Validator::new_with_features(features())
        .validate_all(bytes)
        .unwrap();
    // The historical loader import is still rewritten, and the artifact never
    // claims the dynamic-linker fork role.
    let imports: Vec<String> = wasmparser::Parser::new(0)
        .parse_all(bytes)
        .filter_map(Result::ok)
        .filter_map(|payload| match payload {
            wasmparser::Payload::ImportSection(section) => Some(section),
            _ => None,
        })
        .flat_map(|section| section.into_imports())
        .map(|import| {
            let import = import.unwrap();
            format!("{}.{}", import.module, import.name)
        })
        .collect();
    assert!(
        !imports.iter().any(|name| name == "env.__wasm_dlopen"),
        "{imports:?}"
    );
    let capabilities = wasmparser::Parser::new(0)
        .parse_all(bytes)
        .filter_map(Result::ok)
        .find_map(|payload| match payload {
            wasmparser::Payload::CustomSection(section)
                if section.name() == "kandelo.wpk_fork.capabilities" =>
            {
                Some(section.data().to_vec())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(capabilities[1] & 0x02, 0, "{capabilities:?}");

    let all = Options {
        side_modules: fork_instrument::SideModules::AssumeAllEntriesForkReturning,
        ..Default::default()
    };
    let analysis = native::analyze(&input, &all, Default::default()).unwrap();
    assert_eq!(analysis.decision.source, PlanSource::Closure);
    assert!(analysis.reaching.activations.contains(&1));
}

#[test]
fn dlopen_main_guards_indirect_calls_only_when_it_can_start_threads() {
    // WHY: each pthread Worker has its own table, so a program that can start
    // threads reconciles before every indirect call. A single-threaded
    // program has one table, which the loader writes directly, and should
    // not pay for the barrier.
    let program = |threads: &str| {
        wat::parse_str(format!(
            r#"(module
            (import "env" "__wasm_dlopen" (func $load (param i32 i32) (result i32)))
            {threads}
            (table 1 funcref)
            (export "__indirect_function_table" (table 0))
            (type $callback (func (result i32)))
            (func $root (export "root") (result i32)
              i32.const 16 i32.const 8 call $load
              i32.const 0 call_indirect (type $callback)
              i32.add))"#
        ))
        .unwrap()
    };
    // The bytes of the inline guard directly before root's call_indirect, or
    // None when the call is not guarded. See `InlineTableGuard`.
    let root_guard_bytes = |input: &[u8]| -> Option<usize> {
        use wasmparser::Operator as O;
        let output = native::instrument(input, &Options::default(), Default::default()).unwrap();
        let bytes = output.bytes.bytes();
        wasmparser::Validator::new_with_features(features())
            .validate_all(bytes)
            .unwrap();
        let mut imported = 0;
        let mut reconcile = None;
        let mut root = None;
        let mut bodies = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            match payload.unwrap() {
                wasmparser::Payload::ImportSection(section) => {
                    for import in section.into_imports() {
                        let import = import.unwrap();
                        if matches!(import.ty, wasmparser::TypeRef::Func(_)) {
                            if import.name == "__wpk_fork_module_state_table_reconcile" {
                                reconcile = Some(imported);
                            }
                            imported += 1;
                        }
                    }
                }
                wasmparser::Payload::ExportSection(section) => {
                    for export in section {
                        let export = export.unwrap();
                        if export.name == "root" {
                            root = Some(export.index);
                        }
                    }
                }
                wasmparser::Payload::CodeSectionEntry(body) => bodies.push(body),
                _ => {}
            }
        }
        let body = &bodies[(root.unwrap() - imported) as usize];
        let ops = body
            .get_operators_reader()
            .unwrap()
            .into_iter_with_offsets()
            .map(Result::unwrap)
            .collect::<Vec<_>>();
        let call = ops
            .iter()
            .position(|(op, _)| matches!(op, O::CallIndirect { .. }))
            .expect("root keeps its call_indirect");
        if call < 9 {
            return None;
        }
        let guard = &ops[call - 9..call];
        let shape = matches!(
            guard.iter().map(|(op, _)| op).collect::<Vec<_>>()[..],
            [
                O::GlobalGet { .. },
                O::I32WrapI64,
                O::I64Load { .. },
                O::GlobalGet { .. },
                O::I64Ne,
                O::If { .. },
                O::Call { .. },
                O::GlobalSet { .. },
                O::End,
            ]
        );
        if !shape {
            return None;
        }
        assert!(
            matches!(guard[6].0, O::Call { function_index } if Some(function_index) == reconcile),
            "the slow path calls the host reconcile import directly"
        );
        Some(ops[call].1 - guard[0].1)
    };
    assert_eq!(root_guard_bytes(&program("")), None);
    // With every index below 128, each guarded site costs 16 bytes on wasm32.
    assert_eq!(
        root_guard_bytes(&program(r#"(import "kernel" "kernel_clone" (func))"#)),
        Some(16)
    );
}

#[test]
fn side_modules_get_exact_current_abi_identity_and_reject_stale_markers() {
    let current = wasm_posix_program_abi::ABI_VERSION;
    for version in [None, Some(current), Some(current - 1)] {
        let marker = version
            .map(|version| {
                format!("(func (export \"__abi_version\") (result i32) i32.const {version})")
            })
            .unwrap_or_default();
        let input = wat::parse_str(format!(
            "(module (import \"other\" \"callback\" (func)) {marker})"
        ))
        .unwrap();
        let analysis = native::analyze(
            &input,
            &Options {
                entry_import: "env.fork".into(),
                ..options()
            },
            Default::default(),
        )
        .unwrap();
        let result = analysis.freeze(Default::default());
        if version.is_some_and(|version| version != current) {
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("stale __abi_version")
            );
        } else {
            let (mut pipeline, _) = result.unwrap();
            let mut output = Vec::new();
            pipeline.emit(&mut output).unwrap();
            wasmparser::Validator::new_with_features(features())
                .validate_all(&output)
                .unwrap();
            assert_eq!(
                artifact_identity(&output).unwrap().abi_version,
                ArtifactAbiVersion::Present(current)
            );
        }
    }
}

#[test]
fn partial_runtime_inputs_and_already_rewritten_modules_cannot_be_restamped() {
    for source in [
        "(module (func (export \"wpk_fork_state\") (result i32) i32.const 0))",
        "(module (type (func)) (import \"env\" \"__wpk_fork_unwind\" (tag (type 0))))",
        "(module (import \"env\" \"__wpk_fork_frame_commit\" (func (param i32))))",
    ] {
        let input = wat::parse_str(source).unwrap();
        assert!(native::analyze(&input, &Options::default(), Default::default()).is_err());
    }
    let input = wat::parse_str("(module (import \"kernel\" \"kernel_fork\" (func)))").unwrap();
    let (mut pipeline, _) = native::analyze(&input, &options(), Default::default())
        .unwrap()
        .freeze(Default::default())
        .unwrap();
    let mut output = Vec::new();
    pipeline.emit(&mut output).unwrap();
    assert!(native::analyze(&output, &options(), Default::default()).is_err());
}

#[test]
fn entry_selection_and_sink_work_fail_at_explicit_limits() {
    let input = wat::parse_str("(module (func))").unwrap();
    let mut limits = native::AnalysisLimits::default();
    limits.program.metadata_bytes = 0;
    assert!(native::analyze(&input, &Options::default(), limits).is_err());
    let input = wat::parse_str("(module (import \"kernel\" \"kernel_fork\" (func $fork (result i32))) (func $root (result i32) call $fork))").unwrap();
    let mut limits = native::AnalysisLimits::default();
    limits.sinks.work = 0;
    assert!(native::analyze(&input, &Options::default(), limits).is_err());
}

#[test]
fn sink_refinement_preserves_tail_paths_after_pruning_ordinary_calls() {
    for tail in [
        "return_call $fork",
        "i32.const 0 return_call_indirect (type $result)",
        "ref.func $fork return_call_ref $result",
    ] {
        let input = wat::parse_str(format!(
            r#"(module
            (type $result (func (result i32)))
            (import "kernel" "kernel_fork" (func $seed (param i32) (result i32)))
            (memory 2 16)
            (global (export "__stack_pointer") (mut i32) (i32.const 65536))
            (table 1 funcref) (elem (i32.const 0) $fork)
            (func $dead (result i32)
                i32.const 0 if i32.const 0 call $seed drop end i32.const 0)
            (func $fork (type $result) i32.const 0 call $seed)
            (func $root (export "root") (result i32) call $dead drop {tail}))"#
        ))
        .unwrap();
        let output = fork_instrument::instrument(&input, &Options::default()).unwrap();
        wasmparser::Validator::new_with_features(features())
            .validate_all(&output)
            .unwrap();
        let analysis = native::analyze(&input, &Options::default(), Default::default()).unwrap();
        assert_eq!(analysis.decision.source, PlanSource::Builtin);
        assert!(!analysis.reaching.control_reachable.contains(&1));
        assert!(analysis.reaching.control_reachable.contains(&3));
        assert!(!analysis.reaching.activations.contains(&3));
        assert!(
            analysis
                .reaching
                .tail_sites
                .iter()
                .any(|point| point.function == 3)
        );
    }
}

/// Where a threaded plugin host's guards land in each exported function:
/// `G` a guard's reconcile call, `L` a loop, `C` a call_indirect, `E` the
/// loop's end. Other instructions are omitted.
fn guard_layout(functions: &str) -> std::collections::BTreeMap<String, String> {
    use wasmparser::Operator as O;
    let input = wat::parse_str(format!(
        r#"(module
        (import "env" "__wasm_dlopen" (func $load (param i32 i32) (result i32)))
        (import "kernel" "kernel_clone" (func))
        (memory 1)
        (table 4 funcref)
        (export "__indirect_function_table" (table 0))
        (type $cb (func (param i32) (result i32)))
        (func $dl (export "dl") (result i32) i32.const 0 i32.const 0 call $load)
        {functions})"#
    ))
    .unwrap();
    let output = native::instrument(&input, &Options::default(), Default::default()).unwrap();
    let bytes = output.bytes.bytes();
    wasmparser::Validator::new_with_features(features())
        .validate_all(bytes)
        .unwrap();
    let mut imported = 0;
    let mut reconcile = None;
    let mut exports = Vec::new();
    let mut bodies = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        match payload.unwrap() {
            wasmparser::Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.unwrap();
                    if matches!(import.ty, wasmparser::TypeRef::Func(_)) {
                        if import.name == "__wpk_fork_module_state_table_reconcile" {
                            reconcile = Some(imported);
                        }
                        imported += 1;
                    }
                }
            }
            wasmparser::Payload::ExportSection(section) => {
                for export in section {
                    let export = export.unwrap();
                    if export.kind == wasmparser::ExternalKind::Func {
                        exports.push((export.name.to_string(), export.index));
                    }
                }
            }
            wasmparser::Payload::CodeSectionEntry(body) => bodies.push(body),
            _ => {}
        }
    }
    let reconcile = reconcile.unwrap();
    exports
        .into_iter()
        .filter(|(name, _)| name.starts_with("t_"))
        .map(|(name, index)| {
            let mut layout = String::new();
            let mut loops = Vec::new();
            for op in bodies[(index - imported) as usize]
                .get_operators_reader()
                .unwrap()
                .into_iter()
            {
                match op.unwrap() {
                    O::Call { function_index } if function_index == reconcile => {
                        layout.push('G')
                    }
                    O::CallIndirect { .. } => layout.push('C'),
                    O::Loop { .. } => {
                        layout.push('L');
                        loops.push(true);
                    }
                    O::Block { .. } | O::If { .. } => loops.push(false),
                    O::End => {
                        if loops.pop() == Some(true) {
                            layout.push('E');
                        }
                    }
                    _ => {}
                }
            }
            (name, layout)
        })
        .collect()
}

#[test]
fn table_guards_cover_unchanged_locals_once() {
    // WHY: a guard makes every index this Worker already holds valid, so a
    // pointer kept in an unchanged local needs one check, not one per call.
    // See crates/fork-instrument/src/streaming/state/guards.rs.
    let layout = guard_layout(
        r#"
        (func (export "t_param_loop") (param $f i32) (param $n i32) (result i32)
          (local $acc i32)
          (loop $l
            (local.set $acc (call_indirect (type $cb) (local.get $acc) (local.get $f)))
            (local.set $n (i32.sub (local.get $n) (i32.const 1)))
            (br_if $l (local.get $n)))
          local.get $acc)
        (func (export "t_reloaded_in_loop") (param $n i32) (result i32)
          (local $acc i32) (local $f i32)
          (loop $l
            (local.set $f (i32.load (i32.const 0)))
            (local.set $acc (call_indirect (type $cb) (local.get $acc) (local.get $f)))
            (local.set $n (i32.sub (local.get $n) (i32.const 1)))
            (br_if $l (local.get $n)))
          local.get $acc)
        (func (export "t_loaded_index") (param $n i32) (result i32)
          (local $acc i32)
          (loop $l
            (local.set $acc (call_indirect (type $cb) (local.get $acc) (i32.load (i32.const 0))))
            (local.set $n (i32.sub (local.get $n) (i32.const 1)))
            (br_if $l (local.get $n)))
          local.get $acc)
        (func (export "t_twice") (param $f i32) (result i32)
          (call_indirect (type $cb) (call_indirect (type $cb) (i32.const 1) (local.get $f)) (local.get $f)))
        (func (export "t_rewritten") (param $f i32) (result i32)
          (local $x i32)
          (local.set $x (call_indirect (type $cb) (i32.const 1) (local.get $f)))
          (local.set $f (i32.load (i32.const 0)))
          (call_indirect (type $cb) (local.get $x) (local.get $f)))
        (func (export "t_one_branch") (param $f i32) (param $c i32) (result i32)
          (local $x i32)
          (if (local.get $c) (then (local.set $x (call_indirect (type $cb) (i32.const 1) (local.get $f)))))
          (call_indirect (type $cb) (local.get $x) (local.get $f)))
        (func (export "t_both_branches") (param $f i32) (param $c i32) (result i32)
          (local $x i32)
          (if (local.get $c)
            (then (local.set $x (call_indirect (type $cb) (i32.const 1) (local.get $f))))
            (else (local.set $x (call_indirect (type $cb) (i32.const 2) (local.get $f)))))
          (call_indirect (type $cb) (local.get $x) (local.get $f)))
        (func (export "t_branch_around") (param $f i32) (param $c i32) (result i32)
          (block $b
            (br_if $b (local.get $c))
            (drop (call_indirect (type $cb) (i32.const 1) (local.get $f))))
          (call_indirect (type $cb) (i32.const 2) (local.get $f)))
        "#,
    );
    let expect = |name: &str, want: &str| assert_eq!(layout[name], want, "{name}");
    // Checked once before the loop, then free in every iteration.
    expect("t_param_loop", "GLCE");
    // A pointer obtained inside the loop is checked where it is used.
    expect("t_reloaded_in_loop", "LGCE");
    expect("t_loaded_index", "LGCE");
    // The second call through the same unchanged local needs no check.
    expect("t_twice", "GCC");
    // A rewritten local is checked again.
    expect("t_rewritten", "GCGC");
    // Only one path checked, so the join checks again.
    expect("t_one_branch", "GCGC");
    // Both paths checked, so the join needs none.
    expect("t_both_branches", "GCGCC");
    // A branch can skip the first check, so the block's end checks again.
    expect("t_branch_around", "GCGC");
}
