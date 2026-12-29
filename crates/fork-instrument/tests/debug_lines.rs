//! The actual VM frame PCs must resolve through linked DWARF from separate
//! compilation units. Run with scripts/dev-shell.sh for pinned LLVM and Node.
use fork_instrument::{
    Options,
    debug_info::{Limits, LineTable, SourceMap},
    native,
};
use std::{fs, process::Command};

fn output(command: &mut Command) -> Vec<u8> {
    let result = command.output().expect("start declared test tool");
    assert!(
        result.status.success(),
        "command {command:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn frames(module: &std::path::Path) -> serde_json::Value {
    let json = output(Command::new("node").args(["--input-type=module", "-e", r#"
        import { readFileSync } from 'node:fs';
        let stack;
        const module = new WebAssembly.Module(readFileSync(process.argv[1]));
        const imports = { env: { capture() { stack = new Error().stack; } } };
        // This is an instrumenter fixture, not a kernel/fork test. Every
        // imported callback outside capture must remain unused in normal
        // execution; throw rather than silently emulate missing behavior.
        for (const entry of WebAssembly.Module.imports(module)) {
            const namespace = imports[entry.module] ??= {};
            if (entry.name in namespace) continue;
            if (entry.kind === 'function') namespace[entry.name] = () => { throw new Error(`unexpected ${entry.name}`); };
            else if (entry.kind === 'global') namespace[entry.name] = entry.name.includes('generation') ? 0n : 7;
            else if (entry.kind === 'table') namespace[entry.name] = new WebAssembly.Table({ element: entry.name === '__wpk_fork_ref_gc_transit' ? 'anyref' : 'anyfunc', initial: 128 });
            else if (entry.kind === 'tag') namespace[entry.name] = new WebAssembly.Tag({ parameters: [] });
            else throw new Error(`unexpected ${entry.kind} ${entry.name}`);
        }
        const instance = new WebAssembly.Instance(module, imports);
        instance.exports.wpk_fork_module_bootstrap?.();
        instance.exports.outer();
        const frames = [...stack.matchAll(/at (?:[^\s]+\.)?(inner|outer) .*wasm-function\[\d+\]:0x([a-f0-9]+)/g)]
            .map(([,name,pc]) => ({ name, pc: parseInt(pc, 16) }));
        if (frames.length !== 2) throw new Error(stack);
        console.log(JSON.stringify(frames));
    "#]).arg(module));
    serde_json::from_slice(&json).unwrap()
}

fn check_locations(
    files: &[String],
    frames: &serde_json::Value,
    lookup: impl Fn(u64) -> Option<fork_instrument::debug_info::Location>,
) {
    for (frame, (file, line, column)) in frames
        .as_array()
        .unwrap()
        .iter()
        .zip([("inner.c", 4, 5), ("outer.c", 3, 3)])
    {
        let location =
            lookup(frame["pc"].as_u64().unwrap()).unwrap_or_else(|| panic!("unresolved {frame}"));
        assert_eq!(
            files[location.file as usize],
            format!("/kandelo-debug-fixture/{file}")
        );
        assert_eq!(
            (location.line + 1, location.column + 1),
            (line, column),
            "{frame}"
        );
    }
}

#[test]
fn linked_dwarf4_and_dwarf5_resolve_executed_frame_locations() {
    let llvm = std::path::PathBuf::from(
        std::env::var_os("LLVM_BIN").expect("run this test using scripts/dev-shell.sh"),
    );
    let directory = tempfile::tempdir().unwrap();
    let source_root = directory.path().canonicalize().unwrap();
    fs::write(
        directory.path().join("inner.c"),
        include_str!("fixtures/debug-lines/inner.c"),
    )
    .unwrap();
    fs::write(
        directory.path().join("outer.c"),
        include_str!("fixtures/debug-lines/outer.c"),
    )
    .unwrap();
    let module = directory.path().join("linked.wasm");
    // The DWARF harness instantiates a freestanding module with its own
    // env.capture import and calls outer directly.
    for version in [4, 5] {
        output(
            Command::new(llvm.join("clang"))
                .current_dir(&source_root)
                .args([
                    "--target=wasm32-unknown-unknown",
                    "-g",
                    &format!("-gdwarf-{version}"),
                    "-O0",
                    "-nostdlib",
                ])
                .arg(format!("-fuse-ld={}", llvm.join("wasm-ld").display()))
                .arg(format!(
                    "-fdebug-prefix-map={}=/kandelo-debug-fixture",
                    source_root.display()
                ))
                .args([
                    "-Wl,--export=outer",
                    "-Wl,--no-entry",
                    "inner.c",
                    "outer.c",
                    "-o",
                ])
                .arg(&module),
        );
        let input = fs::read(&module).unwrap();
        let lines = LineTable::read(&input, Limits::default()).unwrap();
        check_locations(&lines.files, &frames(&module), |pc| lines.lookup(pc));

        for participates in [false, true] {
            let options = Options {
                entry_import: if participates {
                    "env.capture"
                } else {
                    "kernel.kernel_fork"
                }
                .into(),
                sinks: false,
                ..Options::replay()
            };
            let artifact = native::instrument_with_debug(
                &input,
                &options,
                Default::default(),
                Default::default(),
            )
            .unwrap();
            assert_eq!(artifact.decision.participates, participates);
            assert_eq!(
                artifact.bytes.bytes(),
                native::instrument(&input, &options, Default::default())
                    .unwrap()
                    .bytes
                    .bytes(),
                "debug metadata must not change executable emission"
            );
            let map = SourceMap::read(
                artifact.source_map.as_ref().unwrap().bytes(),
                Default::default(),
            )
            .unwrap();
            let prepared = directory.path().join("prepared.wasm");
            fs::write(&prepared, artifact.bytes.bytes()).unwrap();
            check_locations(&map.files, &frames(&prepared), |pc| map.lookup(pc));
            if participates {
                // Original C has three defined bodies (ctors/inner/outer).
                // None of the generated runtime helpers may acquire lines.
                let mut defined = 0;
                for payload in wasmparser::Parser::new(0).parse_all(artifact.bytes.bytes()) {
                    if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
                        defined += 1;
                        if defined > 3 {
                            for offset in body.range() {
                                assert_eq!(map.lookup(offset as u64), None);
                            }
                        }
                    }
                }
                assert!(defined > 3);
            }
            for (resume, optimize) in [
                ("on-demand", "none"),
                ("replay", "none"),
                ("replay", "O1"),
                ("replay", "Os"),
            ] {
                let prepared = directory.path().join("cli-prepared.wasm");
                output(
                    Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
                        .arg(&module)
                        .arg("-o")
                        .arg(&prepared)
                        .args([
                            "--entry",
                            &options.entry_import,
                            "--no-sinks",
                            "--keep-names",
                            if optimize == "Os" {
                                "--debug-map-if-present"
                            } else {
                                "--debug-map"
                            },
                            "--resume",
                            resume,
                            "--post-optimize",
                            optimize,
                        ]),
                );
                let bytes = fs::read(&prepared).unwrap();
                let map = fork_instrument::debug_info::embedded_map(&bytes, Default::default())
                    .unwrap()
                    .unwrap();
                let actual_frames = frames(&prepared);
                check_locations(&map.files, &actual_frames, |pc| map.lookup(pc));
                let pc = actual_frames[0]["pc"].as_u64().unwrap();
                let resolved = output(
                    Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
                        .arg(&prepared)
                        .args(["--debug-location", &format!("0x{pc:x}")]),
                );
                let resolved: serde_json::Value = serde_json::from_slice(&resolved).unwrap();
                use sha2::{Digest, Sha256};
                assert_eq!(resolved["sha256"], format!("{:x}", Sha256::digest(&bytes)));
                assert_eq!(
                    resolved["location"]["file"],
                    "/kandelo-debug-fixture/inner.c"
                );
                assert_eq!(resolved["location"]["line"], 4);
                assert_eq!(resolved["location"]["column"], 5);
                if !participates {
                    let copied = native::instrument(&bytes, &options, Default::default()).unwrap();
                    assert!(
                        fork_instrument::debug_info::embedded_map(
                            copied.bytes.bytes(),
                            Default::default()
                        )
                        .unwrap()
                        .is_none(),
                        "ordinary preparation must not preserve a stale map"
                    );
                }
            }
        }
        assert!(
            LineTable::read(
                &input,
                Limits {
                    rows: 1,
                    ..Limits::default()
                }
            )
            .unwrap_err()
            .to_string()
            .contains("row budget")
        );
        assert!(
            LineTable::read(
                &input,
                Limits {
                    files: 1,
                    ..Limits::default()
                }
            )
            .unwrap_err()
            .to_string()
            .contains("file budget")
        );
        assert!(
            LineTable::read(
                &input,
                Limits {
                    path_bytes: 1,
                    ..Limits::default()
                }
            )
            .unwrap_err()
            .to_string()
            .contains("path budget")
        );
        assert!(
            LineTable::read(
                &input,
                Limits {
                    section_bytes: 1,
                    ..Limits::default()
                }
            )
            .unwrap_err()
            .to_string()
            .contains("metadata budget")
        );
    }
}

/// `(global.set __stack_pointer, call __kandelo_stack_overflow)` counts,
/// found through the exports the fixture links with.
fn stack_checks(module: &[u8]) -> (usize, usize) {
    let (mut pointer, mut overflow) = (None, None);
    let (mut sets, mut calls) = (0, 0);
    for payload in wasmparser::Parser::new(0).parse_all(module) {
        match payload.unwrap() {
            wasmparser::Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.unwrap();
                    match export.name {
                        "__stack_pointer" => pointer = Some(export.index),
                        "__kandelo_stack_overflow" => overflow = Some(export.index),
                        _ => {}
                    }
                }
            }
            wasmparser::Payload::CodeSectionEntry(body) => {
                let mut reader = body.get_operators_reader().unwrap();
                while !reader.eof() {
                    match reader.read().unwrap() {
                        wasmparser::Operator::GlobalSet { global_index } if Some(global_index) == pointer => sets += 1,
                        wasmparser::Operator::Call { function_index } if Some(function_index) == overflow => calls += 1,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    (sets, calls)
}

#[test]
fn source_locations_survive_the_shadow_stack_guard() {
    let llvm = std::path::PathBuf::from(
        std::env::var_os("LLVM_BIN").expect("run this test using scripts/dev-shell.sh"),
    );
    let directory = tempfile::tempdir().unwrap();
    let source_root = directory.path().canonicalize().unwrap();
    for (name, source) in [
        ("inner.c", include_str!("fixtures/debug-lines/inner.c")),
        ("outer.c", include_str!("fixtures/debug-lines/outer.c")),
        ("stack-guard.s", include_str!("fixtures/debug-lines/stack-guard.s")),
    ] {
        fs::write(directory.path().join(name), source).unwrap();
    }
    // Assembled on its own: `-g` on hand-written Wasm assembly makes the
    // assembler fail ("section doesn't have defining symbol").
    output(
        Command::new(llvm.join("clang"))
            .current_dir(&source_root)
            .args(["--target=wasm32-unknown-unknown", "-c", "stack-guard.s", "-o", "stack-guard.o"]),
    );
    // DWARF 5 moves through re-encoded range lists and `.debug_addr`.
    for debug in ["-g", "-gdwarf-5"] {
    let module = directory.path().join(format!("linked{debug}.wasm"));
    output(
        Command::new(llvm.join("clang"))
            .current_dir(&source_root)
            .args(["--target=wasm32-unknown-unknown", debug, "-O0", "-nostdlib"])
            .arg(format!("-fuse-ld={}", llvm.join("wasm-ld").display()))
            .arg(format!(
                "-fdebug-prefix-map={}=/kandelo-debug-fixture",
                source_root.display()
            ))
            .args([
                "-Wl,--export=outer",
                "-Wl,--no-entry",
                "-Wl,--export=__stack_pointer",
                "-Wl,--export=__stack_limit",
                "-Wl,--export=__stack_base",
                "-Wl,--export=__stack_check_suspend",
                "-Wl,--export=__kandelo_stack_overflow",
                "inner.c",
                "outer.c",
                "stack-guard.o",
                "-o",
            ])
            .arg(&module),
    );
    let input = fs::read(&module).unwrap();
    let (sets, calls) = stack_checks(&input);
    assert!(sets > 0, "the -O0 fixture must move its stack pointer");
    assert_eq!(calls, 0);
    // The SDK link step guards a program it does not expect to be
    // instrumented, moving its DWARF with the inline checks. Preparation
    // builds the source map from that DWARF.
    let sdk_linked = directory.path().join(format!("sdk-linked{debug}.wasm"));
    let guarded = stack_check::guard(&input, true).unwrap().unwrap();
    assert_eq!(guarded.dwarf_removed, None);
    assert_eq!(stack_checks(&guarded.module), (sets, sets));
    fs::write(&sdk_linked, &guarded.module).unwrap();
    // A program that imports no seed is copied, then guarded; one that
    // imports the fork or the checkpoint seed is instrumented and optimized
    // first. All must keep their lines and end with one check per
    // assignment, whether or not the link guarded it.
    for linked in [&module, &sdk_linked] {
    for (seed, entry) in [
        ("--entry", "kernel.kernel_fork"),
        ("--entry", "env.capture"),
        ("--checkpoint-entry", "env.capture"),
    ] {
        for optimize in ["none", "O1"] {
            let prepared = directory.path().join("prepared.wasm");
            output(
                Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
                    .arg(linked)
                    .arg("-o")
                    .arg(&prepared)
                    .args([
                        seed,
                        entry,
                        "--no-sinks",
                        "--keep-names",
                        "--debug-map",
                        "--resume",
                        // Only replay output is optimized after instrumentation.
                        if optimize == "none" { "on-demand" } else { "replay" },
                        "--post-optimize",
                        optimize,
                    ]),
            );
            let bytes = fs::read(&prepared).unwrap();
            let (sets, calls) = stack_checks(&bytes);
            assert!(
                sets > 0 && calls == sets,
                "{} {seed} {entry} {optimize}: {sets} sets, {calls} checks",
                linked.display()
            );
            let map = fork_instrument::debug_info::embedded_map(&bytes, Default::default())
                .unwrap()
                .unwrap();
            check_locations(&map.files, &frames(&prepared), |pc| map.lookup(pc));

            // Preparing a program that cannot fork again (its SDK link already
            // guarded it, then preparation runs) keeps one check each. An
            // instrumented program cannot be prepared again.
            if entry != "kernel.kernel_fork" {
                continue;
            }
            let again = directory.path().join("again.wasm");
            output(
                Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
                    .arg(&prepared)
                    .arg("-o")
                    .arg(&again)
                    .args(["--entry", "kernel.kernel_fork", "--no-sinks", "--keep-names"]),
            );
            assert_eq!(stack_checks(&fs::read(&again).unwrap()), (sets, calls));
        }
    }
    }
    }
}

#[test]
fn missing_dwarf_fails_before_replacing_the_destination() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input.wasm");
    let destination = directory.path().join("prepared.wasm");
    fs::write(&input, wat::parse_str("(module (func))").unwrap()).unwrap();
    fs::write(&destination, b"existing destination").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
        .arg(input)
        .arg("-o")
        .arg(&destination)
        .arg("--debug-map")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("no DWARF line information"));
    assert_eq!(fs::read(destination).unwrap(), b"existing destination");
}

#[test]
fn optional_debug_maps_admit_stripped_builds_but_reject_invalid_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input.wasm");
    let destination = directory.path().join("prepared.wasm");
    let plain = wat::parse_str("(module (func (export \"user_entry\")))").unwrap();
    fs::write(&input, &plain).unwrap();
    output(
        Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg(&input)
            .arg("-o")
            .arg(&destination)
            .args(["--debug-map-if-present", "--keep-names"]),
    );
    let prepared = fs::read(&destination).unwrap();
    assert!(
        fork_instrument::debug_info::embedded_map(&prepared, Default::default())
            .unwrap()
            .is_none()
    );
    let module = walrus::Module::from_buffer(&prepared).unwrap();
    assert!(
        module
            .exports
            .iter()
            .any(|export| export.name == "user_entry")
    );

    let mut broken = plain;
    use wasm_encoder::Encode;
    for name in [".debug_line", ".debug_info"] {
        let section = wasm_encoder::CustomSection {
            name: name.into(),
            data: (&[255u8][..]).into(),
        };
        broken.push(0);
        section.encode(&mut broken);
    }
    fs::write(&input, broken).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
        .arg(&input)
        .arg("-o")
        .arg(&destination)
        .arg("--debug-map-if-present")
        .output()
        .unwrap();
    assert!(
        !result.status.success(),
        "invalid metadata must not silently become an absent map"
    );
    assert_eq!(fs::read(destination).unwrap(), prepared);
}

#[test]
fn rust_source_locations_survive_the_full_optimized_cli() {
    let directory = tempfile::tempdir().unwrap();
    let source_root = directory.path().canonicalize().unwrap();
    let source = directory.path().join("frames.rs");
    fs::write(&source, include_str!("fixtures/debug-lines/frames.rs")).unwrap();
    // Build a freestanding cdylib for the same direct-call DWARF harness.
    let module = directory.path().join("rust.wasm");
    output(
        Command::new("rustc")
            .current_dir(&source_root)
            .args([
                "--edition=2024",
                "--crate-type=cdylib",
                "--target=wasm32-unknown-unknown",
                "-g",
                "-Cpanic=abort",
                "-Copt-level=0",
            ])
            .arg(format!(
                "--remap-path-prefix={}=/kandelo-debug-fixture",
                source_root.display()
            ))
            .arg("frames.rs")
            .arg("-o")
            .arg(&module),
    );
    let prepared = directory.path().join("rust-prepared.wasm");
    let original = fs::read(&module).unwrap();
    let lines = LineTable::read(&original, Default::default()).unwrap();
    let original_frames = frames(&module);
    for (frame, (line, column)) in original_frames
        .as_array()
        .unwrap()
        .iter()
        .zip([(15, 9), (21, 5)])
    {
        let location = lines.lookup(frame["pc"].as_u64().unwrap()).unwrap();
        assert_eq!(
            lines.files[location.file as usize],
            "/kandelo-debug-fixture/frames.rs"
        );
        assert_eq!((location.line + 1, location.column + 1), (line, column));
    }
    // The second form is the one the Rust compiler entry points run through
    // scripts/run-wasm-fork-instrument.sh (`prepare` in crates/kandelo-rustc).
    for arguments in [
        &[
            "--entry",
            "env.capture",
            "--no-sinks",
            "--debug-map",
            "--resume",
            "replay",
            "--post-optimize",
            "O1",
        ][..],
        &["--checkpoint-entry", "env.capture", "--debug-map-if-present"],
    ] {
    output(
        Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg(&module)
            .arg("-o")
            .arg(&prepared)
            .arg("--keep-names")
            .args(arguments),
    );
    let bytes = fs::read(&prepared).unwrap();
    let map = fork_instrument::debug_info::embedded_map(&bytes, Default::default())
        .unwrap()
        .unwrap();
    let actual_frames = frames(&prepared);
    for (frame, (line, column)) in actual_frames
        .as_array()
        .unwrap()
        .iter()
        .zip([(15, 9), (21, 5)])
    {
        let location = map.lookup(frame["pc"].as_u64().unwrap()).unwrap();
        assert_eq!(
            map.files[location.file as usize],
            "/kandelo-debug-fixture/frames.rs",
            "{arguments:?}"
        );
        assert_eq!(
            (location.line + 1, location.column + 1),
            (line, column),
            "{arguments:?} {frame}"
        );
    }
    }
}

/// The engine's offset of `outer`'s frame when `capture` runs.
fn outer_pc(module: &std::path::Path) -> u64 {
    let json = output(Command::new("node").args(["--input-type=module", "-e", r#"
        import { readFileSync } from 'node:fs';
        let stack;
        const module = new WebAssembly.Module(readFileSync(process.argv[1]));
        const imports = { env: { capture() { stack = new Error().stack; } } };
        for (const entry of WebAssembly.Module.imports(module)) {
            const namespace = imports[entry.module] ??= {};
            if (entry.name in namespace) continue;
            if (entry.kind === 'function') namespace[entry.name] = () => { throw new Error(`unexpected ${entry.name}`); };
            else if (entry.kind === 'global') namespace[entry.name] = entry.name.includes('generation') ? 0n : 7;
            else if (entry.kind === 'table') namespace[entry.name] = new WebAssembly.Table({ element: entry.name === '__wpk_fork_ref_gc_transit' ? 'anyref' : 'anyfunc', initial: 128 });
            else if (entry.kind === 'tag') namespace[entry.name] = new WebAssembly.Tag({ parameters: [] });
            else throw new Error(`unexpected ${entry.kind} ${entry.name}`);
        }
        const instance = new WebAssembly.Instance(module, imports);
        instance.exports.wpk_fork_module_bootstrap?.();
        instance.exports.outer();
        const frame = /at (?:[^\s]+\.)?outer .*wasm-function\[\d+\]:0x([a-f0-9]+)/.exec(stack);
        if (!frame) throw new Error(stack);
        console.log(parseInt(frame[1], 16));
    "#]).arg(module));
    String::from_utf8(json).unwrap().trim().parse().unwrap()
}

/// Inlined C functions keep their own frames: `leaf` and `middle` are
/// inlined into `outer`, and the map names each with its line and where its
/// caller called it, both when the program is prepared without
/// instrumentation and when it is instrumented and optimized by Binaryen.
#[test]
fn inlined_functions_keep_their_frames() {
    let llvm = std::path::PathBuf::from(
        std::env::var_os("LLVM_BIN").expect("run this test using scripts/dev-shell.sh"),
    );
    let directory = tempfile::tempdir().unwrap();
    let source_root = directory.path().canonicalize().unwrap();
    fs::write(
        directory.path().join("inlined.c"),
        include_str!("fixtures/debug-lines/inlined.c"),
    )
    .unwrap();
    let expected = [
        ("outer", 10, 3),
        ("middle", 7, 3),
        ("leaf", 4, 5),
    ];
    for version in [4, 5] {
        let module = directory.path().join(format!("inlined-{version}.wasm"));
        // always_inline inlines at -O0, which keeps full DWARF.
        output(
            Command::new(llvm.join("clang"))
                .current_dir(&source_root)
                .args([
                    "--target=wasm32-unknown-unknown",
                    &format!("-gdwarf-{version}"),
                    "-O0",
                    "-nostdlib",
                ])
                .arg(format!("-fuse-ld={}", llvm.join("wasm-ld").display()))
                .arg(format!(
                    "-fdebug-prefix-map={}=/kandelo-debug-fixture",
                    source_root.display()
                ))
                .args(["-Wl,--export=outer", "-Wl,--no-entry", "inlined.c", "-o"])
                .arg(&module),
        );
        for (entry, optimize) in [("kernel.kernel_fork", "none"), ("env.capture", "O1")] {
            let prepared = directory.path().join(format!("prepared-{version}-{optimize}.wasm"));
            output(
                Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
                    .arg(&module)
                    .arg("-o")
                    .arg(&prepared)
                    .args([
                        "--entry",
                        entry,
                        "--no-sinks",
                        "--keep-names",
                        "--debug-map",
                        "--resume",
                        // Only replay output is optimized after instrumentation.
                        if optimize == "none" { "on-demand" } else { "replay" },
                        "--post-optimize",
                        optimize,
                    ]),
            );
            let bytes = fs::read(&prepared).unwrap();
            let map = fork_instrument::debug_info::embedded_map(&bytes, Default::default())
                .unwrap()
                .unwrap();
            let pc = outer_pc(&prepared);
            let location = map
                .lookup(pc)
                .unwrap_or_else(|| panic!("DWARF {version} {entry}: unresolved {pc:#x}"));
            let frames: Vec<_> = map
                .inlining
                .frames(location)
                .into_iter()
                .map(|frame| {
                    (
                        frame.name.map(|name| map.inlining.names[name as usize].as_str()),
                        map.files[frame.location.file as usize].as_str(),
                        frame.location.line + 1,
                        frame.location.column + 1,
                    )
                })
                .collect();
            let wanted: Vec<_> = expected
                .iter()
                .map(|&(name, line, column)| {
                    (Some(name), "/kandelo-debug-fixture/inlined.c", line, column)
                })
                .collect();
            assert_eq!(frames, wanted, "DWARF {version} {entry} {optimize}");
            // The lookup command reports the same stack.
            let report: serde_json::Value = serde_json::from_slice(&output(
                Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
                    .arg(&prepared)
                    .args(["--debug-location", &pc.to_string()]),
            ))
            .unwrap();
            let reported: Vec<_> = report["frames"]
                .as_array()
                .unwrap()
                .iter()
                .map(|frame| (frame["function"].as_str().unwrap().to_owned(), frame["line"].as_u64().unwrap()))
                .collect();
            assert_eq!(
                reported,
                [("outer".to_owned(), 10), ("middle".to_owned(), 7), ("leaf".to_owned(), 4)]
            );
            assert_eq!(report["location"]["line"], 4);
        }
    }
}
