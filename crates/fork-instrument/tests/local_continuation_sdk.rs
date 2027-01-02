//! Guest-local continuations on the SDK provider's link protocol
//! (`fixtures/sdk_continuation.wat`). One transform instruments a program for
//! fork and continuations. A program that cannot fork gets the continuations
//! alone, and they must behave the same. A fork-capable program's child must
//! be able to resume a continuation its parent suspended.
fn fixture(fork: bool) -> String {
    let source = include_str!("fixtures/sdk_continuation.wat");
    if fork {
        // A program with Wasm GC objects cannot fork (`fork_instrument::objects`).
        let without_objects: Vec<_> =
            source.lines().filter(|line| !line.contains("$small") && !line.contains("$pair")).collect();
        without_objects.join("\n").replacen(
            "(module\n",
            "(module\n  (import \"kernel\" \"kernel_fork\" (func (param i32) (result i32)))\n",
            1,
        )
    } else {
        source.to_owned()
    }
}

fn instrument(source: &str) -> anyhow::Result<Vec<u8>> {
    fork_instrument::instrument(&wat::parse_str(source).unwrap(), &Default::default())
}

/// Runs `fixtures/sdk_continuation.mjs`; see it for the scenario.
fn run(bytes: &[u8], scenario: &str) {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("program.wasm"), bytes).unwrap();
    let program = fork_resume::Program::parse(bytes, 1 << 16).unwrap();
    for site in program.sites() {
        // The generator refuses the dispatcher's frame, which a suspend does
        // not save.
        if let Ok(code) = fork_resume::generate_sites(&program, bytes, &[site]) {
            let name = format!("site-{}.{}.wasm", site.ordinal, site.call);
            std::fs::write(directory.path().join(name), code.bytes).unwrap();
        }
    }
    for (name, contents) in [
        ("test.mjs", include_str!("fixtures/sdk_continuation.mjs")),
        (
            "table_record_host.cjs",
            include_str!("fixtures/table_record_host.cjs"),
        ),
        (
            "reference_host.mjs",
            include_str!("fixtures/reference_host.mjs"),
        ),
        (
            "exception_recipe_host.cjs",
            include_str!("fixtures/exception_recipe_host.cjs"),
        ),
    ] {
        std::fs::write(directory.path().join(name), contents).unwrap();
    }
    let result = std::process::Command::new("node")
        .arg(directory.path().join("test.mjs"))
        .arg(scenario)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{scenario}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn forked_child_resumes_a_continuation_suspended_holding_references() {
    run(&instrument(&fixture(true)).unwrap(), "fork");
}

#[test]
fn local_capture_keeps_its_compiler_stack_reserved_during_frame_transport() {
    check_capture_stack_reservation(true);
}

#[test]
fn capture_without_fork_keeps_its_compiler_stack_reserved_during_frame_transport() {
    check_capture_stack_reservation(false);
}

fn check_capture_stack_reservation(fork: bool) {
    let params = " i64".repeat(34);
    let operands = "i32.const 0 i64.load ".repeat(34);
    let source = fixture(fork)
        .replace("(i32.const 1) func $body", "(i32.const 1) func $entry_body")
        .replace(
            "  (func $body (type $entry)",
            &format!(
                "  (func $entry_body (type $entry) local.get 0 call $body)\n  \
                 (func $suspend_with_args (param{params}) call $suspend)\n  \
                 (func $body (type $entry)"
            ),
        )
        .replace(
            "    call $suspend\n    local.get $object call $same",
            &format!(
                "    global.get $__stack_pointer i32.const 64 i32.sub global.set $__stack_pointer\n    \
                 {operands} call $suspend_with_args\n    local.get $object call $same"
            ),
        )
        .replace(
            "    local.get $size i32.const 24 i32.add call $allocate local.tee $node",
            "    global.get $__stack_pointer i32.const 0x40008 i32.load i32.eq call $require\n    \
             local.get $size i32.const 24 i32.add call $allocate local.tee $node",
        );
    run(&instrument(&source).unwrap(), if fork { "fork" } else { "local" });
}

#[test]
fn program_without_fork_keeps_references_and_exceptions_across_suspends() {
    run(&instrument(&fixture(false)).unwrap(), "local");
}

/// Each continuation keeps its own frames and stack while they share the
/// module's globals.
#[test]
fn two_suspended_continuations_resume_in_turn() {
    for fork in [true, false] {
        run(&instrument(&fixture(fork)).unwrap(), "interleaved");
    }
}

/// A suspend in a tail call leaves the caller no frame to save.
#[test]
fn continuation_suspends_in_a_tail_call() {
    for fork in [true, false] {
        run(&instrument(&fixture(fork)).unwrap(), "tail");
    }
}

/// What instrumentation adds to `source`: import and export names, then
/// custom sections. LLVM's `target_features` lists what the output uses.
fn added(source: &[u8]) -> [Vec<String>; 3] {
    let surface = |bytes: &[u8]| {
        let mut names = [Vec::new(), Vec::new(), Vec::new()];
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            match payload.unwrap() {
                wasmparser::Payload::ImportSection(section) => names[0].extend(
                    section.into_imports().map(|import| import.unwrap().name.to_owned()),
                ),
                wasmparser::Payload::ExportSection(section) => names[1].extend(
                    section.into_iter().map(|export| export.unwrap().name.to_owned()),
                ),
                wasmparser::Payload::CustomSection(section) => {
                    names[2].push(section.name().to_owned());
                }
                _ => {}
            }
        }
        names
    };
    let before = surface(source);
    let mut after = surface(&fork_instrument::instrument(source, &Default::default()).unwrap());
    for (after, before) in after.iter_mut().zip(&before) {
        after.retain(|name| !before.contains(name) && name != "target_features");
    }
    after
}

/// A program that cannot fork carries nothing for fork: no controls, frame
/// imports, module state or reference recipes.
#[test]
fn program_without_fork_has_no_fork_surface() {
    use wasm_posix_program_abi::{
        abi, program_extensions::{continuation_resume_v3 as resume, fork_functions_v1 as functions},
    };
    let source = wat::parse_str(fixture(false)).unwrap();
    // The host generates the resume code, so it needs the site import, the
    // function lookup's declaration and what generated code reads.
    let [imports, mut exports, mut sections] = added(&source);
    assert_eq!(imports, [functions::DECLARATION, resume::SITES]);
    exports.retain(|name| !name.starts_with(abi::KANDELO_FORK_RESUME_GLOBAL_EXPORT_PREFIX));
    exports.sort();
    assert!(exports.contains(&resume::SITES_TABLE.to_owned()));
    assert!(exports.contains(&functions::LOOKUP.to_owned()));
    assert!(
        exports.iter().all(|name| !name.starts_with("kandelo_fork_")
            && !name.starts_with("__kandelo_fork_ref")
            && !name.starts_with("__kandelo_fork_module")),
        "{exports:?}"
    );
    sections.sort();
    assert_eq!(
        sections,
        [abi::KANDELO_FORK_RESUME_HEADER_SECTION, abi::KANDELO_FORK_RESUME_MAP_SECTION]
    );
}

/// The names of `continuation_library_v1`, in the order of its imports.
fn library_names() -> Vec<String> {
    use wasm_posix_program_abi::program_extensions::continuation_library_v1 as library;
    let functions = library::FUNCTIONS.iter().map(|(name, _, _)| *name);
    let globals = library::GLOBALS.iter().map(|(name, _)| *name);
    let mut names: Vec<String> =
        globals.chain([library::SITES_TABLE]).chain(functions).map(str::to_owned).collect();
    names.sort();
    names
}

/// A program that loads side modules exports what their functions need on a
/// continuation's stack. The host defines the module's ID.
#[test]
fn a_program_with_a_loader_exports_its_continuations_to_side_modules() {
    use wasm_posix_program_abi::program_extensions::continuation_library_v1 as library;
    let source = fixture(true).replacen(
        "(module",
        "(module (import \"kandelo.loader.v3\" \"__kandelo_map_module_v3\" (func (param i32 i32 i32 i32 i32) (result i32)))",
        1,
    );
    let expected: Vec<String> =
        library_names().into_iter().filter(|name| name != library::ACTIVATION).collect();
    let exported = |source: &str| {
        let [_, mut exports, _] = added(&wat::parse_str(source).unwrap());
        exports.retain(|name| expected.contains(name));
        exports.sort();
        exports
    };
    assert_eq!(exported(&source), expected);
    // Every program with continuations exports the site table for its own
    // resume code.
    assert_eq!(exported(&fixture(true)), [library::SITES_TABLE]);
}

/// A side module's functions can be on a continuation's stack, so it imports
/// the program's continuations whether or not that program has any.
#[test]
fn a_side_module_imports_the_programs_continuations() {
    use wasm_posix_program_abi::program_extensions::continuation_library_v1 as library;
    let source = |pointer: &str| {
        format!(
            r#"(module (@custom "dylink.0" (before first) "")
              (import "env" "memory" (memory {pointer} 1))
              (import "env" "__stack_pointer" (global (mut {pointer})))
              (import "env" "callback" (func $callback (result i32)))
              (func (export "entry") (result i32) (i32.add (i32.const 1) (call $callback))))"#
        )
    };
    let imported = |source: &str| {
        let output = instrument(source).unwrap();
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(&output)
            .unwrap();
        let mut names = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(&output) {
            if let wasmparser::Payload::ImportSection(section) = payload.unwrap() {
                for import in section.into_imports() {
                    let import = import.unwrap();
                    if import.module == library::MODULE {
                        names.push(import.name.to_owned());
                    }
                }
            }
        }
        names.sort();
        names
    };
    assert_eq!(imported(&source("i32")), library_names());
    // The continuation provider is wasm32 only.
    assert!(imported(&source("i64")).is_empty());
}

/// Its fork-free output still says that it was instrumented.
#[test]
fn an_instrumented_program_without_fork_is_not_instrumented_again() {
    let options = Default::default();
    let source = wat::parse_str(fixture(false)).unwrap();
    let once = fork_instrument::instrument(&source, &options).unwrap();
    let error = format!("{:#}", fork_instrument::instrument(&once, &options).unwrap_err());
    assert!(error.contains("already contains wasm-fork-instrument metadata"), "{error}");
}

#[test]
fn continuations_in_a_side_module_are_refused() {
    let source = fixture(false).replacen("(module\n", "(module\n  (@custom \"dylink.0\" (before first) \"\")\n", 1);
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("not supported in a side module"), "{error}");
}

/// A dispatcher with another link name belongs to another provider.
#[test]
fn unknown_link_protocol_is_refused() {
    let source = fixture(false).replacen("continuation_dispatch_v2", "continuation_dispatch", 1);
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("dispatch_v2"), "{error}");
}

#[test]
fn reserved_link_symbols_are_refused() {
    let source = fixture(true).replacen(
        "(func $seven (type $seven_type)",
        "(func $seven (export \"__kandelo_local_continuation_enter_v3\") (type $seven_type)",
        1,
    );
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("enter_v3 is reserved"), "{error}");
    let source = fixture(true).replacen(
        "(func $seven (type $seven_type)",
        "(func $seven (export \"__kandelo_local_continuation_decode_funcref\") (type $seven_type)",
        1,
    );
    let error = format!("{:#}", instrument(&source).unwrap_err());
    assert!(error.contains("decode_funcref is reserved"), "{error}");
}

/// A provider built for another contract fails with the symbol's name.
#[test]
fn provider_signature_mismatch_is_refused() {
    for fork in [true, false] {
        let source = fixture(fork).replacen(
            "(func (export \"__kandelo_local_continuation_restored\")",
            "(func (export \"__kandelo_local_continuation_restored\") (param i32)",
            1,
        );
        let error = format!("{:#}", instrument(&source).unwrap_err());
        assert!(error.contains("restored has type"), "fork {fork}: {error}");
    }
    // Only generated code calls dispatch_finish, so the module stays valid.
    for fork in [true, false] {
        let source = fixture(fork).replacen(
            "(param $suspended i32)\n",
            "(param $suspended i32) (param i32)\n",
            1,
        );
        let error = format!("{:#}", instrument(&source).unwrap_err());
        assert!(
            error.contains("__kandelo_local_continuation_dispatch_finish has type"),
            "fork {fork}: {error}"
        );
    }
}

/// The report entry points see the program as instrumentation does, and no
/// link symbol reaches the output.
#[test]
fn link_symbols_are_consumed_before_fork_instrumentation() {
    let source = fixture(true)
        .replacen("(import \"kernel\" \"kernel_fork\" (func ", "(import \"kernel\" \"kernel_fork\" (func $process_fork ", 1)
        .replacen("    local.get 0 call $child", "    i32.const 0 call $process_fork drop\n    local.get 0 call $child", 1);
    let raw = wat::parse_str(&source).unwrap();
    let options = Default::default();
    assert!(!fork_instrument::analyze(&raw, &options).unwrap().fork_path.is_empty());
    assert!(!fork_instrument::sink_report(&raw, &options).unwrap().instrumented.is_empty());
    let instrumented = fork_instrument::instrument(&raw, &options).unwrap();
    let scan = fork_instrument::streaming::scan(&instrumented).unwrap();
    assert!(scan.exports.iter().any(|(name, _, _)| name == "kandelo_fork_state"));
    assert!(
        scan.exports
            .iter()
            .all(|(name, _, _)| !name.starts_with("__kandelo_local_continuation_"))
    );
}

#[test]
fn a_program_with_wasm_gc_objects_is_refused_only_if_it_can_fork() {
    let source = include_str!("fixtures/sdk_continuation.wat");
    instrument(source).unwrap();
    let forks = source.replacen("(module\n", "(module\n  (import \"kernel\" \"kernel_fork\" (func (param i32) (result i32)))\n", 1);
    let error = instrument(&forks).unwrap_err().to_string();
    assert!(error.contains("cannot fork in Kandelo") && error.contains("the struct type"), "{error}");
    // A program that loads libraries is prepared even if it cannot fork.
    let plugins = r#"(module
      (type $pair (struct (field i32)))
      (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func $map (param i32 i32 i32) (result i32)))
      (import "env" "memory" (memory 1 2 shared))
      (global $kept (mut (ref null $pair)) (ref.null $pair))
      (table 2 4 anyref)
      (func (export "run") (local $held (ref null $pair))
        (local.set $held (struct.new $pair (i32.const 1)))
        (drop (call $map (i32.const 0) (i32.const 0) (i32.const 0)))
        (global.set $kept (local.get $held))
        (table.set (i32.const 0) (local.get $held)))
      (func (export "_start")))"#;
    let output = instrument(plugins).unwrap();
    wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all()).validate_all(&output).unwrap();
}
