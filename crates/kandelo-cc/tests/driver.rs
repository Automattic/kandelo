//! The compiler driver's argument building and its reading of clang's
//! `-###` traces and LLVM response files. Ported from sdk/test/cc.test.ts.

use kandelo_cc::Result;
use kandelo_cc::arch::{Language, WasmArch};
use kandelo_cc::driver::{
    Glue, LinkerPreparation, SKIP_CONSTRAINT_ANALYSIS, TempDir, build_clang_args,
    build_cxx_glue_compile_args, build_glue_compile_args, decode_llvm_response_file, glue_sources,
    default_link_optimization, linker_args_from_clang_trace, post_link_wasm_opt_job,
    run_compiler_driver, SMALL_ONE_CALLER_INLINING,
    working_directory_from_clang_trace,
};
use kandelo_cc::flags::{
    CallTypesPlugin, filter_args, parse_args,
    MAX_MAIN_THREAD_STACK_SIZE, MIN_FUNCTION_TABLE_BASE, STACK_SIZE_REQUESTED_SYMBOL,
};
use kandelo_cc::toolchain::{LocalDirs, Toolchain};

const MIB: u64 = 1024 * 1024;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

fn toolchain() -> Toolchain {
    Toolchain {
        llvm_dir: "/opt/llvm/bin".into(),
        lld_major: Some(21),
        cc: "/opt/llvm/bin/clang".into(),
        cxx: "/opt/llvm/bin/clang++".into(),
        sysroot: "/tmp/sysroot".into(),
        glue_dir: "/tmp/glue".into(),
        calltypes_plugin: None,
        local_dirs: LocalDirs::default(),
    }
}

/// An executable link prepared with `stack` bytes of main-thread stack.
fn executable_link(stack: u64) -> Option<LinkerPreparation> {
    Some(LinkerPreparation::ExecutableLink {
        main_thread_stack_size_bytes: stack,
        stack_size_requested: false,
        function_table_base: MIN_FUNCTION_TABLE_BASE,
    })
}

fn try_build_with(user_args: &[&str], toolchain: &Toolchain, stack: u64) -> Result<Vec<String>> {
    build_clang_args(
        &strings(user_args),
        toolchain,
        WasmArch::Wasm32,
        Language::C,
        executable_link(stack),
        None,
    )
}

/// wasm32 arguments for `user_args`, prepared as an 8 MiB-stack executable link.
fn build(user_args: &[&str]) -> Vec<String> {
    try_build_with(user_args, &toolchain(), 8 * MIB).unwrap()
}

fn has(args: &[String], value: &str) -> bool {
    args.iter().any(|a| a == value)
}

/// TypeScript's `args.join(' ').includes(text)`.
fn joined_contains(args: &[String], text: &str) -> bool {
    args.join(" ").contains(text)
}

/// TypeScript's `args.indexOf(value)` (`None` for -1).
fn index_of(args: &[String], value: &str) -> Option<usize> {
    args.iter().position(|a| a == value)
}

fn last_stack_size_flag(args: &[String]) -> Option<&str> {
    args.iter()
        .filter(|a| a.contains("stack-size="))
        .next_back()
        .map(String::as_str)
}

// buildClangArgs

#[test]
fn compiles_disable_the_red_zone_and_links_or_assembles_do_not() {
    // The linear-memory stack check sees a frame only when the function moves
    // __stack_pointer; clang's -mno-red-zone does nothing for wasm.
    for compile in [&["-c", "foo.c", "-o", "foo.o"][..], &["foo.c", "-o", "foo"], &["-S", "foo.c"]] {
        let args = build(compile);
        assert!(joined_contains(&args, "-Xclang -disable-red-zone"), "{compile:?}: {args:?}");
        assert!(!has(&args, "-mno-red-zone"), "{compile:?}");
    }
    // No compile job runs, so clang would warn that the flag went unused.
    for other in [&["foo.o", "-o", "foo"][..], &["-c", "foo.s", "-o", "foo.o"], &["-E", "foo.c"]] {
        assert!(!has(&build(other), "-disable-red-zone"), "{other:?}");
    }
}

#[test]
fn compile_only_adds_compile_flags_and_no_link_flags() {
    let args = build(&["-c", "foo.c", "-o", "foo.o"]);
    assert!(has(&args, "--target=wasm32-unknown-unknown"));
    assert!(has(&args, "-D__unix__=1"));
    assert!(has(&args, "-D__unix=1"));
    assert!(has(&args, "--sysroot=/tmp/sysroot"));
    assert!(has(&args, "-c"));
    assert!(has(&args, "foo.c"));
    assert!(!has(&args, "-Wl,--entry=_start"));
    assert!(!joined_contains(&args, "syscall_glue.c"));
}

#[test]
fn compile_and_link_adds_compile_and_link_flags_plus_glue() {
    let args = build(&["foo.c", "-o", "foo.wasm"]);
    assert!(has(&args, "--target=wasm32-unknown-unknown"));
    assert!(has(&args, "-Wl,--no-entry"));
    assert!(has(&args, "-Wl,--import-memory"));
    assert!(joined_contains(&args, "channel_syscall.c"));
    assert!(joined_contains(&args, "compiler_rt.c"));
    assert!(joined_contains(&args, "crt1.o"));
    assert!(joined_contains(&args, "libc.a"));
    assert!(has(&args, "-Wl,-z,stack-size=8388608"));
}

#[test]
fn links_can_generate_code_as_the_compiles_do() {
    let options = ["-Wl,-mllvm,-wasm-enable-sjlj", "-Wl,-mllvm,-wasm-enable-eh", "-Wl,-mllvm,-wasm-use-legacy-eh=false"];
    // Bitcode can be in a link that doesn't say -flto.
    for args in [
        build(&["-flto=thin", "foo.o", "-o", "foo.wasm"]),
        build(&["-flto", "-shared", "foo.o", "-o", "foo.so"]),
        build(&["foo.o", "-o", "foo.wasm"]),
    ] {
        for option in options {
            assert!(has(&args, option), "{option} missing from {args:?}");
        }
        assert!(!joined_contains(&args, "--lto-O"), "{args:?}");
    }
    let compile = build(&["-flto=thin", "-flto-jobs=4", "-O3", "-c", "foo.c", "-o", "foo.o"]);
    assert!(has(&compile, "-flto=thin"));
    assert!(!joined_contains(&compile, "-Wl,") && !has(&compile, "-flto-jobs=4"), "{compile:?}");
}

#[test]
fn links_take_their_optimization_level_and_jobs_from_the_command_line() {
    for (given, expected) in [
        ("-O0", "-Wl,--lto-O0"),
        ("-O", "-Wl,--lto-O1"),
        ("-Og", "-Wl,--lto-O1"),
        ("-Os", "-Wl,--lto-O2"),
        ("-O3", "-Wl,--lto-O3"),
        ("-Ofast", "-Wl,--lto-O3"),
    ] {
        assert!(has(&build(&["-O1", given, "-flto", "foo.o", "-o", "foo.wasm"]), expected), "{given}");
    }
    let own = build(&["-O3", "-Wl,--lto-O1", "foo.o", "-o", "foo.wasm"]);
    assert!(!has(&own, "-Wl,--lto-O3") && has(&own, "-Wl,--lto-O1"));
    let jobs = build(&["-flto=thin", "-flto-jobs=4", "foo.o", "-o", "foo.wasm"]);
    assert!(has(&jobs, "-Wl,--thinlto-jobs=4") && !has(&jobs, "-flto-jobs=4"));
}

#[test]
fn links_give_wasm_ld_the_facts_plugin_unless_it_is_built_in() {
    let link = |plugin| {
        let toolchain = Toolchain { calltypes_plugin: Some(plugin), ..toolchain() };
        try_build_with(&["foo.o", "-o", "foo.wasm"], &toolchain, 8 * MIB).unwrap()
    };
    let library = link(CallTypesPlugin::Library("/tmp/a,b/plugin.so".into()));
    let at = index_of(&library, "--kandelo-lto-facts=/tmp/a,b/plugin.so").unwrap();
    assert_eq!(library[at - 1], "-Xlinker");
    assert!(!joined_contains(&link(CallTypesPlugin::BuiltIn), "--kandelo-lto-facts"));
}

#[test]
fn dropping_extra_arguments_is_the_plugins_to_do() {
    let toolchain = Toolchain { calltypes_plugin: Some(CallTypesPlugin::BuiltIn), ..toolchain() };
    let build = |args: &[&str]| try_build_with(args, &toolchain, 8 * MIB).unwrap();
    let flag = "-fkandelo-drop-extra-arguments";
    let compile = build(&[flag, "-c", "a.c"]);
    let at = index_of(&compile, "drop-extra-arguments").unwrap();
    assert_eq!(compile[at - 3..at], strings(&["-Xclang", "-plugin-arg-kandelo-fncasts", "-Xclang"]));
    assert!(!has(&compile, flag));
    assert!(!has(&build(&["-c", "a.c"]), "drop-extra-arguments"));
    // A link of objects compiles nothing, and clang would reject the flag.
    let link = build(&[flag, "a.o", "-o", "a.wasm"]);
    assert!(!has(&link, "drop-extra-arguments") && !has(&link, flag));
}

#[test]
fn fat_lto_objects_are_ignored_with_a_warning() {
    let result = filter_args(&strings(&["-flto", "-ffat-lto-objects", "-c", "a.c"]), WasmArch::Wasm32);
    assert_eq!(result.filtered, strings(&["-flto", "-c", "a.c"]));
    assert!(result.warnings.len() == 1 && result.warnings[0].contains("-ffat-lto-objects"));
}

#[test]
fn a_relocatable_link_adds_no_program_parts() {
    // Without an executable preparation, as the driver itself makes none.
    let args = build_clang_args(
        &strings(&["-r", "a.o", "b.o", "-o", "part.o"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap();
    assert!(has(&args, "-r") && has(&args, "-nostdlib"));
    for absent in ["crt1.o", "libc.a", "--export", "--import-memory", "stack-size", "channel_syscall"] {
        assert!(!joined_contains(&args, absent), "{absent} in {args:?}");
    }
}

#[test]
fn ldl_requests_fork_support_for_named_loading() {
    let args = build(&["foo.c", "-ldl", "-o", "foo.wasm"]);
    assert!(!has(&args, "-ldl"));
    assert!(has(&args, "/tmp/glue/dlopen.c"));
    assert!(has(&args, "/tmp/glue/dynsym.c"));
    assert!(has(&args, "-Wl,--kandelo-fork-for-plugins"));
    assert!(!has(&args, "-Wl,--export=fork"));

    let automatic = build(&["foo.c", "-o", "foo.wasm"]);
    assert!(!has(&automatic, "-Wl,--kandelo-fork-for-plugins"));

    let side = build(&["-shared", "plugin.c", "-ldl", "-o", "plugin.so"]);
    assert!(!has(&side, "-Wl,--kandelo-fork-for-plugins"));

    // wasm-ld takes the last of the pair, so a build's negation after the
    // driver's request declares that the program's plugins never fork.
    let declared = build(&["foo.c", "-ldl", "-Wl,--no-kandelo-fork-for-plugins", "-o", "foo.wasm"]);
    let request = index_of(&declared, "-Wl,--kandelo-fork-for-plugins").unwrap();
    let negation = index_of(&declared, "-Wl,--no-kandelo-fork-for-plugins").unwrap();
    assert!(request < negation);
}

#[test]
fn pthread_requests_thread_support_for_named_loading() {
    const REQUEST: &str = "-Wl,--kandelo-threads-for-plugins";
    for flag in ["-pthread", "-lpthread"] {
        assert!(has(&build(&["foo.c", flag, "-o", "foo.wasm"]), REQUEST));
        assert!(!has(&build(&["-shared", "plugin.c", flag, "-o", "plugin.so"]), REQUEST));
        assert!(!has(
            &build(&["foo.c", flag, "--kandelo-thread-slots=0", "-o", "foo.wasm"]),
            REQUEST
        ));
    }
    assert!(!has(&build(&["foo.c", "-o", "foo.wasm"]), REQUEST));
}

#[test]
fn shared_library_can_limit_exports_to_its_explicit_abi() {
    for controls in [
        vec!["-Wl,--no-export-dynamic"],
        vec!["-Wl,--no-export-dynamic,--gc-sections"],
        vec!["-Xlinker", "--no-export-dynamic"],
    ] {
        let mut input = vec!["-shared", "libentry.a", "-Wl,--export=entry"];
        input.extend(controls);
        let args = build_clang_args(
            &strings(&input), &toolchain(), WasmArch::Wasm32, Language::C, None, None,
        ).unwrap();
        assert!(has(&args, "-nostdlib"));
        assert!(has(&args, "-Wl,--export=entry"));
        assert!(has(&args, "-Wl,--kandelo-side-dynsym"));
        assert!(!has(&args, "-Wl,--export-all"));
        assert!(!joined_contains(&args, "crt1.o"));
        assert!(!joined_contains(&args, "channel_syscall.c"));
    }
    let ordinary = build_clang_args(
        &strings(&["-shared", "libentry.a"]), &toolchain(),
        WasmArch::Wasm32, Language::C, None, None,
    ).unwrap();
    assert!(has(&ordinary, "-Wl,--export-dynamic"));
}

#[test]
fn every_shared_link_builds_a_library_that_programs_link_against() {
    let library = build(&["-fPIC", "-shared", "a.c", "-Wl,-soname,liba.so.1", "-o", "liba.so.1"]);
    for flag in ["-Wl,--export-dynamic", "-Wl,-soname,liba.so.1", "-fPIC", "-Wl,--kandelo-link-default=shared"] {
        assert!(has(&library, flag), "{flag}");
    }
    assert!(!has(&library, "-Wl,--export-all"));
    // It shares C++ type information with its program, as on other systems,
    // and programs with loader version 1 or 2 find its functions by their
    // exports.
    for flag in ["-Wl,--Bsymbolic", "-Wl,--kandelo-table-bound-dynsym"] {
        assert!(!has(&library, flag), "{flag}");
        assert!(has(&build(&["-fkandelo-shared-libraries", "-shared", "a.c", "-o", "liba.so"]), flag), "{flag}");
    }
    // zlib's name for position-independent objects.
    assert!(has(&build(&["-shared", "a.lo", "-o", "liba.so"]), "-nostdlib"));
    let fixed = build(&["-shared", "a.c", "-fkandelo-link-default=static", "-o", "liba.so"]);
    assert!(has(&fixed, "-Wl,--kandelo-link-default=static"));

    // A library that only links to another has no object file to tell the
    // linker which features it uses.
    let forwards = build(&["-shared", "-Wl,-soname,libb.so", "liba.so.1", "-o", "libb.so"]);
    assert_eq!(forwards[index_of(&forwards, "--extra-features=atomics,bulk-memory").unwrap() - 1], "-Xlinker");

    let option = "-fkandelo-shared-libraries";
    let compact = build(&[option, "-shared", "a.c", "-o", "liba.so"]);
    assert!(has(&compact, "-fPIC") && !has(&compact, option));
    assert!(has(&compact, "-Wl,--kandelo-table-bound-dynsym"));
}

#[test]
fn a_cxx_library_takes_its_runtime_from_the_program() {
    let cxx = |args: &[&str]| {
        build_clang_args(&strings(args), &toolchain(), WasmArch::Wasm32, Language::Cxx, None, None).unwrap()
    };
    let library = cxx(&["-fkandelo-shared-libraries", "-shared", "a.cpp", "-lc++abi"]);
    assert!(has(&library, "-lunwind-module") && !has(&library, "-lc++abi"));
    // Elsewhere the unwinder's object is linked when libcxx is installed.
    assert!(!has(&cxx(&["-shared", "a.cpp"]), "-lunwind-module"));
    let dir = TempDir::new("kandelo-cc-unwind-").unwrap();
    std::fs::write(dir.path().join("libunwind-module.a"), "").unwrap();
    let search = format!("-L{}", dir.path().display());
    assert!(has(&cxx(&["-shared", "a.cpp", &search]), "-lunwind-module"));
}

#[test]
fn a_program_chooses_how_to_link_one_library_or_all() {
    let program = build(&["main.c", "-lgtk-3", "-lz", "-o", "main.wasm"]);
    assert!(!joined_contains(&program, "--kandelo-link="));
    let program = build(&["main.c", "-static", "-fkandelo-link=gtk-3:shared,z:static", "-lgtk-3"]);
    let at = |flag: &str| index_of(&program, flag).unwrap_or_else(|| panic!("{flag}: {program:?}"));
    // The linker takes the choice for one library over the one for all.
    assert!(at("-Wl,--kandelo-link=static") < at("-Wl,--kandelo-link=gtk-3:shared"));
    at("-Wl,--kandelo-link=z:static");
    for bad in ["-fkandelo-link=dynamic", "-fkandelo-link=z:", "-fkandelo-link-default=yes"] {
        assert!(kandelo_cc::flags::parse_args(&strings(&["main.c", bad])).is_err(), "{bad}");
    }
}

#[test]
fn every_executable_link_offers_the_dlopen_loader_as_a_lazy_member() {
    // With or without -ldl, the loader is a lazy member after the caller's
    // inputs and ahead of libc.a, so a program that calls dlopen gets it
    // instead of musl's static stub and a program that never calls dlopen
    // gets none of it.
    for user_args in [
        &["foo.c", "-ldl", "-o", "foo.wasm"][..],
        &["foo.c", "-o", "foo.wasm"][..],
    ] {
        let args = build(user_args);
        assert!(!has(&args, "-ldl"));
        let loader = index_of(&args, "/tmp/glue/dlopen.c").unwrap();
        assert_eq!(args[loader + 1], "-Wl,--end-lib");
        let group = args[..loader]
            .iter()
            .rposition(|a| a == "-Wl,--start-lib")
            .unwrap();
        assert!(index_of(&args, "foo.c").unwrap() < group);
        assert!(loader < index_of(&args, "/tmp/sysroot/lib/libc.a").unwrap());
    }
}

#[test]
fn a_language_option_ends_before_the_drivers_own_objects() {
    // `-x c++` applies to every file after it, so clang would read crt and
    // glue objects as C++ source.
    for option in [&["-x", "c++"][..], &["-xc++"]] {
        let link = |rest: &[&str]| build(&[option, rest].concat());
        let args = link(&["a.cpp", "-o", "a.wasm"]);
        let end = index_of(&args, "none").unwrap();
        assert_eq!(args[end - 2..=end], strings(&["a.cpp", "-x", "none"]));
        assert!(end < index_of(&args, "/tmp/glue/dlopen.c").unwrap());

        // The loader goes before a libc the caller names, among its files.
        let args = link(&["a.cpp", "-lc", "b.cpp", "-o", "a.wasm"]);
        let loader = index_of(&args, "/tmp/glue/dlopen.c").unwrap();
        let end = args[..loader].iter().rposition(|arg| arg == "none").unwrap();
        assert!(index_of(&args, "a.cpp").unwrap() < end);
        let again = args[loader..].windows(2).position(|pair| pair[0] == "-x" && pair[1] == "c++").unwrap() + loader;
        let second = index_of(&args, "b.cpp").unwrap();
        assert!(again < second && args[second..].windows(2).any(|pair| pair[0] == "-x" && pair[1] == "none"));
    }
    let ended = build(&["-x", "c++", "a.cpp", "-x", "none", "b.o"]);
    assert_eq!(ended.iter().filter(|arg| *arg == "none").count(), 1);
    assert!(!has(&build(&["-x", "c++", "-c", "a.cpp"]), "none"));
}

#[test]
fn the_dlopen_loader_precedes_a_libc_the_caller_names() {
    // A caller's own libc (librsvg's pkg-config file adds -lc) would offer
    // musl's stubs first, so the loader goes just before it, still after
    // the inputs ahead of it.
    for (user_args, libc) in [
        (&["foo.c", "-lc", "bar.o", "-o", "foo.wasm"][..], "-lc"),
        (&["foo.c", "-l", "c", "bar.o", "-o", "foo.wasm"][..], "-l"),
        (
            &["foo.c", "-l:libc.a", "bar.o", "-o", "foo.wasm"][..],
            "-l:libc.a",
        ),
        (
            &[
                "foo.c",
                "/tmp/sysroot/lib/libc.a",
                "bar.o",
                "-o",
                "foo.wasm",
            ][..],
            "/tmp/sysroot/lib/libc.a",
        ),
    ] {
        let args = build(user_args);
        let loader = index_of(&args, "/tmp/glue/dlopen.c").unwrap();
        assert_eq!(
            args[loader - 2..=loader + 2],
            strings(&[
                "-Wl,--start-lib",
                "/tmp/glue/dynsym.c",
                "/tmp/glue/dlopen.c",
                "-Wl,--end-lib",
                libc
            ])[..],
            "{user_args:?}"
        );
        assert!(index_of(&args, "foo.c").unwrap() < loader, "{user_args:?}");
        assert!(loader < index_of(&args, "bar.o").unwrap(), "{user_args:?}");
        assert_eq!(args.iter().filter(|a| a.ends_with("dlopen.c")).count(), 1);
    }
}

#[test]
fn rdynamic_exports_the_executable_symbols() {
    let args = build(&["foo.c", "-rdynamic", "-o", "foo.wasm"]);
    assert!(!has(&args, "-rdynamic"));
    assert!(has(&args, "-Wl,--export-dynamic"));
}

#[test]
fn a_static_link_of_prebuilt_inputs_ignores_dynamic() {
    // ncurses' configure wraps its libraries in `-static ... -dynamic`.
    // Upstream clang accepts that pair in a link of prebuilt inputs and
    // rejects it only in compile jobs; the SDK's glue must not add the error.
    let args = build(&["main.o", "-static", "-lncursesw", "-dynamic", "-o", "tic"]);
    assert!(has(&args, "-static"));
    assert!(!has(&args, "-dynamic"));
    let args = build(&["main.o", "-static", "-mdynamic-no-pic", "-o", "tic"]);
    assert!(!has(&args, "-mdynamic-no-pic"));
}

#[test]
fn a_static_compile_and_link_keeps_dynamic_for_clang_to_reject() {
    // Upstream clang rejects the pair when the command compiles a source.
    let args = build(&["main.c", "-static", "-dynamic", "-o", "main"]);
    assert!(has(&args, "-dynamic"));
}

#[test]
fn a_program_can_ask_for_another_memory_limit() {
    let maximums = |args: &[&str]| -> Vec<String> {
        build(args).into_iter().filter(|arg| arg.contains("--max-memory=")).collect()
    };
    assert_eq!(maximums(&["foo.c", "-o", "foo.wasm"]), ["-Wl,--max-memory=4294901760"]);
    // wasm-ld takes the last.
    assert_eq!(
        maximums(&["foo.c", "-Wl,--max-memory=1073741824", "-o", "foo.wasm"]),
        ["-Wl,--max-memory=4294901760", "-Wl,--max-memory=1073741824"]
    );
}

#[test]
fn uses_the_8_mib_stack_floor_for_default_and_smaller_requests() {
    // The prepared size is what links; the caller's smaller -z request is
    // forwarded but followed by the prepared value.
    let default_args = build(&["foo.c", "-o", "foo.wasm"]);
    let smaller_args = build(&["foo.c", "-Wl,-z,stack-size=1048576", "-o", "foo.wasm"]);

    assert_eq!(
        last_stack_size_flag(&default_args),
        Some("-Wl,-z,stack-size=8388608")
    );
    assert_eq!(
        last_stack_size_flag(&smaller_args),
        Some("-Wl,-z,stack-size=8388608")
    );
}

#[test]
fn emits_the_prepared_larger_stack_after_preserving_the_original_arguments() {
    let user_args = [
        "foo.c",
        "-Wl,-z",
        "-iquote",
        "/tmp/include",
        "-Wl,stack-size=16777216",
        "-o",
        "foo.wasm",
    ];
    let args = try_build_with(&user_args, &toolchain(), 16 * MIB).unwrap();
    let forwarded = strings(&user_args[..user_args.len() - 2]);

    let start = index_of(&args, &forwarded[0]).unwrap();
    let end = index_of(&args, forwarded.last().unwrap()).unwrap();
    assert_eq!(args[start..=end], forwarded[..]);
    assert_eq!(
        last_stack_size_flag(&args),
        Some("-Wl,-z,stack-size=16777216")
    );
}

#[test]
fn rejects_malformed_utf16_response_text_like_llvm() {
    // A lone surrogate, in each byte order.
    assert!(decode_llvm_response_file(&[0xff, 0xfe, 0x00, 0xd8]).is_err());
    assert!(decode_llvm_response_file(&[0xfe, 0xff, 0xd8, 0x00]).is_err());
    let error = decode_llvm_response_file(&[0xff, 0xfe, 0x41]).unwrap_err();
    assert!(error.contains("odd-length UTF-16LE"), "{error}");
}

#[test]
fn decodes_both_llvm_utf16_response_file_encodings() {
    let contents = "-z\nstack-size=16777216\n";
    let mut little_endian = vec![0xff, 0xfe];
    let mut big_endian = vec![0xfe, 0xff];
    for unit in contents.encode_utf16() {
        little_endian.extend(unit.to_le_bytes());
        big_endian.extend(unit.to_be_bytes());
    }

    for encoded in [little_endian, big_endian] {
        assert_eq!(decode_llvm_response_file(&encoded).unwrap(), contents);
    }
}

#[test]
fn link_only_gets_link_flags_plus_compile_flags_for_glue() {
    let args = build(&["foo.o", "bar.o", "-o", "out.wasm"]);
    assert!(has(&args, "-Wl,--no-entry"));
    assert!(joined_contains(&args, "libc.a"));
    assert!(has(&args, "--target=wasm32-unknown-unknown"));
    // Compile flags are present because glue .c files are compiled during linking.
    assert!(has(&args, "-fno-trapping-math"));
    assert!(joined_contains(&args, "channel_syscall.c"));
}

#[test]
fn preserves_user_linker_input_order_across_argument_categories() {
    // --whole-archive is order-sensitive and accepted by wasm-ld, so it is a
    // real test of ordering. (--start-group/--end-group are dropped: wasm-ld
    // rejects them and resolves archives order-independently.)
    let user_link_args = [
        "main.o",
        "-Wl,--whole-archive",
        "-lfoo",
        "libbar.a",
        "-Wl,--no-whole-archive",
    ];
    let mut user_args = user_link_args.to_vec();
    user_args.extend(["-o", "out.wasm"]);
    let args = build(&user_args);
    let start = index_of(&args, "main.o").unwrap();
    let end = index_of(&args, "-Wl,--no-whole-archive").unwrap();
    assert_eq!(args[start..=end], strings(&user_link_args)[..]);
}

#[test]
fn links_precompiled_glue_objects_in_place_of_the_glue_sources() {
    let objects = Glue {
        leading: strings(&["/tmp/g/channel_syscall.o", "/tmp/g/compiler_rt.o"]),
        loader: strings(&["/tmp/g/dlopen.o"]),
        fallback: strings(&["/tmp/g/cxxrt.o"]),
        ..Glue::default()
    };
    let args = build_clang_args(
        &strings(&["main.o", "-o", "out.wasm"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::C,
        executable_link(8 * MIB),
        Some(&objects),
    )
    .unwrap();
    assert!(!joined_contains(&args, "channel_syscall.c"));
    let first = index_of(&args, &objects.leading[0]).unwrap();
    assert_eq!(args[first..first + 2], objects.leading[..]);
    assert!(first < index_of(&args, "/tmp/sysroot/lib/crt1.o").unwrap());
    let fallback = index_of(&args, "/tmp/g/cxxrt.o").unwrap();
    assert_eq!(
        args[fallback - 1..=fallback + 2],
        strings(&[
            "-Wl,--start-lib",
            "/tmp/g/cxxrt.o",
            "/tmp/g/dlopen.o",
            "-Wl,--end-lib"
        ])[..]
    );
    assert!(index_of(&args, "main.o").unwrap() < fallback);
    assert!(fallback < index_of(&args, "/tmp/sysroot/lib/libc.a").unwrap());
}

#[test]
fn links_declared_fictions_lazily_ahead_of_the_callers_inputs() {
    let objects = Glue {
        leading: strings(&["/tmp/g/channel_syscall.o", "/tmp/g/compiler_rt.o"]),
        fallback: strings(&["/tmp/g/cxxrt.o"]),
        fictions: strings(&["/tmp/g/kandelo_fiction_mprotect.o"]),
        fiction_libraries: strings(&["-lkandelo-mprotect"]),
        ..Glue::default()
    };
    let args = build_clang_args(
        &strings(&["main.o", "-lkandelo-mprotect", "-o", "out.wasm"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::C,
        executable_link(8 * MIB),
        Some(&objects),
    )
    .unwrap();
    let fiction = index_of(&args, "/tmp/g/kandelo_fiction_mprotect.o").unwrap();
    assert_eq!(
        args[fiction - 1..=fiction + 1],
        strings(&["-Wl,--start-lib", "/tmp/g/kandelo_fiction_mprotect.o", "-Wl,--end-lib"])[..]
    );
    // Ahead of everything that could define mprotect, including a caller's
    // own -lkandelo-mprotect, so its lazy definition is the one lld keeps.
    assert!(fiction < index_of(&args, "/tmp/sysroot/lib/crt1.o").unwrap());
    assert!(fiction < index_of(&args, "main.o").unwrap());
    let caller_library = index_of(&args, "-lkandelo-mprotect").unwrap();
    assert!(fiction < caller_library);
    // The support library follows the caller's inputs.
    let support = args.iter().rposition(|a| a == "-lkandelo-mprotect").unwrap();
    assert!(support > caller_library);
    assert!(support < index_of(&args, "/tmp/sysroot/lib/libc.a").unwrap());
}

#[test]
fn consumes_the_fiction_flag_instead_of_forwarding_it() {
    let parsed = kandelo_cc::flags::parse_args(&strings(&[
        "--kandelo-fiction=mprotect:prot_none=accept-unenforced",
        "--kandelo-fiction",
        "mprotect:read_only=accept-unenforced",
        "main.c",
    ]))
    .unwrap();
    assert_eq!(
        parsed.fictions,
        strings(&["mprotect:prot_none=accept-unenforced", "mprotect:read_only=accept-unenforced"])
    );
    assert_eq!(parsed.forwarded_args, strings(&["main.c"]));
}

#[test]
fn compiles_glue_as_optimized_c_regardless_of_the_link_command() {
    let toolchain = toolchain();
    assert_eq!(
        glue_sources(&toolchain, false),
        Glue {
            leading: strings(&["/tmp/glue/channel_syscall.c", "/tmp/glue/compiler_rt.c"]),
            loader: strings(&["/tmp/glue/dynsym.c", "/tmp/glue/dlopen.c"]),
            fallback: strings(&["/tmp/glue/cxxrt.c"]),
            ..Glue::default()
        }
    );
    let args = build_glue_compile_args(
        &strings(&[
            "/tmp/glue/channel_syscall.c",
            "/tmp/glue/compiler_rt.c",
            "/tmp/glue/cxxrt.c",
        ]),
        &toolchain,
        WasmArch::Wasm32,
        &strings(&["-DSLOTS=4"]),
    );
    assert!(has(&args, "-O2"));
    assert!(has(&args, "-DSLOTS=4"));
    assert!(has(&args, "--target=wasm32-unknown-unknown"));
    // The glue stays hidden.
    assert!(has(&args, "-fvisibility=hidden"));
    assert!(!has(&args, "-fvisibility=default"));
    assert!(has(&args, "--sysroot=/tmp/sysroot"));
    let x = index_of(&args, "-x").unwrap();
    assert_eq!(args[x..x + 2], strings(&["-x", "c"])[..]);
    assert_eq!(
        args[args.len() - 4..],
        strings(&[
            "-c",
            "/tmp/glue/channel_syscall.c",
            "/tmp/glue/compiler_rt.c",
            "/tmp/glue/cxxrt.c"
        ])[..]
    );
    assert!(has(
        &args,
        "-ffile-prefix-map=/tmp/glue=/usr/src/kandelo-sdk/libc/glue"
    ));
}

#[test]
fn links_with_the_cxx_runtime_get_the_cxx_entry_glue_last_among_the_leading_glue() {
    let toolchain = toolchain();
    assert_eq!(
        glue_sources(&toolchain, true).leading,
        strings(&[
            "/tmp/glue/channel_syscall.c",
            "/tmp/glue/compiler_rt.c",
            "/tmp/glue/cxxrt_entry.cpp",
        ])
    );
    let args = build_cxx_glue_compile_args(
        &strings(&["/tmp/glue/cxxrt_entry.cpp"]),
        &toolchain,
        WasmArch::Wasm32,
    );
    assert!(has(&args, "-fwasm-exceptions"));
    assert!(has(&args, "-O2"));
    assert!(has(&args, "--sysroot=/tmp/sysroot"));
    assert_eq!(
        args[args.len() - 4..],
        strings(&["-x", "c++", "-c", "/tmp/glue/cxxrt_entry.cpp"])[..]
    );
}

#[test]
fn cxx_entry_glue_follows_the_cxx_runtime_not_the_driver_language() {
    let entry = "/tmp/glue/cxxrt_entry.cpp";
    // The C++ driver adds libc++abi, so its links get the entry glue...
    assert!(has(&build_cxx(&["main.cpp", "-o", "app.wasm"]), entry));
    // ...unless the caller opts out of the C++ library.
    assert!(!has(
        &build_cxx(&["main.cpp", "-nostdlib++", "-o", "app.wasm"]),
        entry
    ));
    // A C link gets it only when it names libc++abi itself.
    assert!(!has(&build(&["main.c", "-o", "app.wasm"]), entry));
    for named in [
        &["main.o", "-lc++", "-lc++abi", "-o", "app.wasm"][..],
        &["main.o", "-l", "c++abi", "-o", "app.wasm"][..],
        &["main.o", "/deps/lib/libc++abi.a", "-o", "app.wasm"][..],
    ] {
        let args = build(named);
        assert!(
            index_of(&args, entry).unwrap() < index_of(&args, "/tmp/sysroot/lib/crt1.o").unwrap(),
            "{named:?}"
        );
    }
}

#[test]
fn the_minimal_cxx_runtime_is_a_lazy_member_after_the_cxx_library() {
    // libc++'s operator new throws std::bad_alloc. Both it and cxxrt.c's
    // abort-on-failure fallback are weak definitions, so the fallback must
    // not be an object linked ahead of libc++.
    let args = build_cxx(&["main.cpp", "-o", "app.wasm"]);
    let cxxrt = position(&args, "/tmp/glue/cxxrt.c");
    assert_eq!(args[cxxrt - 1], "-Wl,--start-lib");
    // The dlopen loader shares the lazy group.
    assert_eq!(args[cxxrt + 1], "/tmp/glue/dynsym.c");
    assert_eq!(args[cxxrt + 2], "/tmp/glue/dlopen.c");
    assert_eq!(args[cxxrt + 3], "-Wl,--end-lib");
    assert!(position(&args, "-lc++abi") < cxxrt);
    assert!(cxxrt < position(&args, "/tmp/sysroot/lib/libc.a"));
}

#[test]
fn orders_explicit_libc_and_user_libraries_after_syscall_glue() {
    let args = build(&[
        "main.o",
        "-L",
        "/deps/lib",
        "-lxml2",
        "support.a",
        "-lc",
        "-o",
        "out.wasm",
    ]);
    let order = [
        "/tmp/glue/channel_syscall.c",
        "/tmp/sysroot/lib/crt1.o",
        "main.o",
        "-L",
        "-lxml2",
        "support.a",
        "-lc",
        "/tmp/sysroot/lib/libc.a",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|value| index_of(&args, value).unwrap())
        .collect();
    for (pair, names) in positions.windows(2).zip(order.windows(2)) {
        assert!(
            pair[0] < pair[1],
            "{} must come before {}",
            names[0],
            names[1]
        );
    }
}

#[test]
fn maps_sdk_owned_glue_and_sysroot_paths_to_stable_debug_identities() {
    let args = build(&[
        "-ffile-prefix-map=/tmp=/caller-source",
        "foo.c",
        "-o",
        "foo.wasm",
    ]);

    for kind in ["file", "debug", "macro"] {
        assert!(has(
            &args,
            &format!("-f{kind}-prefix-map=/tmp/glue=/usr/src/kandelo-sdk/libc/glue")
        ));
        assert!(has(
            &args,
            &format!("-f{kind}-prefix-map=/tmp/sysroot/include=/usr/src/kandelo-sdk/sysroot/include")
        ));
    }
    // After the caller's broader mapping, so the SDK's more specific one wins.
    assert!(
        index_of(
            &args,
            "-ffile-prefix-map=/tmp/glue=/usr/src/kandelo-sdk/libc/glue"
        )
        .unwrap()
            > index_of(&args, "-ffile-prefix-map=/tmp=/caller-source").unwrap()
    );
}

/// A toolchain whose clang reports `resource_dir` as its resource directory.
fn toolchain_with_resource_dir(
    name: &str,
    resource_dir: &str,
) -> (Toolchain, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "kandelo-cc-resource-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let clang = dir.join("clang");
    std::fs::write(&clang, format!("#!/bin/sh\necho '{resource_dir}'\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut toolchain = toolchain();
    toolchain.cc = clang.to_string_lossy().into_owned();
    (toolchain, dir)
}

#[test]
fn maps_the_build_machine_clang_resource_directory_to_the_guest_one_for_debug_info() {
    let (toolchain, dir) =
        toolchain_with_resource_dir("debug", "/nix/store/h-clang-23.1.3-lib/lib/clang/23");
    let args = build_clang_args(
        &strings(&["-g", "-O2", "-c", "foo.c", "-o", "foo.o"]),
        &toolchain,
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap();
    for kind in ["file", "debug", "macro"] {
        assert!(has(
            &args,
            &format!(
                "-f{kind}-prefix-map=/nix/store/h-clang-23.1.3-lib/lib/clang/23=/usr/lib/llvm/lib/clang/23"
            )
        ));
    }
    // A compile without debug information records no header paths, so it
    // does not pay for the probe.
    let args = build_clang_args(
        &strings(&["-O2", "-c", "foo.c", "-o", "foo.o"]),
        &toolchain,
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap();
    assert!(!args.iter().any(|arg| arg.contains("/nix/store/h-clang")));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn leaves_a_clang_resource_directory_that_is_already_the_guest_one_unmapped() {
    let (toolchain, dir) = toolchain_with_resource_dir("guest", "/usr/lib/llvm/lib/clang/23");
    let args = build_clang_args(
        &strings(&["-g", "-c", "foo.c", "-o", "foo.o"]),
        &toolchain,
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap();
    assert!(!args.iter().any(|arg| arg.contains("=/usr/lib/llvm/lib/clang/23")));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn uses_an_architecture_specific_stable_identity_for_the_wasm64_sysroot() {
    let args = build_clang_args(
        &strings(&["-c", "foo.c", "-o", "foo.o"]),
        &toolchain(),
        WasmArch::Wasm64,
        Language::C,
        None,
        None,
    )
    .unwrap();

    assert!(has(
        &args,
        "-ffile-prefix-map=/tmp/sysroot/include=/usr/src/kandelo-sdk/sysroot64/include"
    ));
}

#[test]
fn preprocess_only_has_no_link_flags() {
    let args = build(&["-E", "foo.c"]);
    assert!(!has(&args, "-Wl,--entry=_start"));
    let args = build(&["--driver-mode=cpp", "foo.in"]);
    assert!(has(&args, "--driver-mode=cpp"));
    assert!(!has(&args, "-E"));
    assert!(!has(&args, "-Wl,--entry=_start"));
}

#[test]
fn preserves_pthread_compiler_semantics_while_filtering_lpthread() {
    let args = build_clang_args(
        &strings(&["-c", "-pthread", "-lpthread", "-fPIC", "foo.c"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap();
    assert!(has(&args, "-pthread"));
    assert!(!has(&args, "-lpthread"));
    assert!(has(&args, "-fPIC"));
}

#[test]
fn honors_an_authoritative_no_link_trace_for_direct_and_response_file_inputs() {
    for user_args in [&["-fsyntax-only", "foo.c"][..], &["@/tmp/syntax-only.rsp"]] {
        let args = build_clang_args(
            &strings(user_args),
            &toolchain(),
            WasmArch::Wasm32,
            Language::C,
            Some(LinkerPreparation::NoLink),
            None,
        )
        .unwrap();
        assert!(has(&args, "-fno-trapping-math"));
        assert!(!has(&args, "-fuse-ld=/opt/llvm/bin/wasm-ld"));
        assert!(!has(&args, "-Wl,--entry=_start"));
        assert!(!joined_contains(&args, "channel_syscall.c"));
    }
}

#[test]
fn normalizes_equivalent_configure_supplied_wasm_target_aliases() {
    let args = build(&["--target=wasm32-linux-musl", "-c", "foo.c"]);
    let targets: Vec<&String> = args.iter().filter(|a| a.starts_with("--target=")).collect();
    assert_eq!(targets, ["--target=wasm32-unknown-unknown"]);
}

#[test]
fn normalizes_the_kandelo_target_to_the_sdk_target() {
    let args = build(&["--target=wasm32-unknown-kandelo-musl", "-c", "foo.c"]);
    let targets: Vec<&String> = args.iter().filter(|a| a.starts_with("--target=")).collect();
    assert_eq!(targets, ["--target=wasm32-unknown-unknown"]);
}

#[test]
fn treats_linker_response_lists_as_link_commands() {
    let args = build(&["-fuse-ld=lld", "-o", "out.wasm", "-Wl,@/tmp/objects.list"]);
    assert!(has(&args, "-Wl,--no-entry"));
    assert!(joined_contains(&args, "channel_syscall.c"));
    assert!(joined_contains(&args, "libc.a"));
}

#[test]
fn preserves_the_relative_order_of_link_inputs_and_l_flags() {
    let args = build(&["foo.o", "-L/deps/lib", "-lz", "bar.o", "-o", "out.wasm"]);
    assert!(index_of(&args, "foo.o").unwrap() < index_of(&args, "-lz").unwrap());
    assert!(index_of(&args, "-lz").unwrap() < index_of(&args, "bar.o").unwrap());
}

#[test]
fn emits_explicit_process_thread_slot_declarations_into_the_glue_compile() {
    let args = build(&["--kandelo-thread-slots=2", "foo.c", "-o", "foo.wasm"]);
    assert!(has(&args, "-DWASM_POSIX_THREAD_SLOT_DECL=2"));
    assert!(!has(&args, "--kandelo-thread-slots=2"));
}

#[test]
fn pins_lld_to_the_same_resolved_llvm_tree_as_clang() {
    let args = build(&["foo.c", "-o", "foo.wasm"]);

    assert!(has(&args, "-fuse-ld=/opt/llvm/bin/wasm-ld"));
}

#[test]
fn records_only_used_libraries_unless_the_caller_says_otherwise() {
    for shared in [&["-shared"][..], &[]] {
        let args = build(&[&["foo.o", "-Wl,--no-as-needed", "-lbar", "-o", "out"], shared].concat());
        let at = |arg: &str| args.iter().position(|a| a == arg).unwrap();
        assert!(at("-Wl,--as-needed") < at("foo.o"));
        assert!(at("foo.o") < at("-Wl,--no-as-needed"));
    }
    for args in [build(&["-c", "foo.c"]), build(&["-r", "foo.o", "-o", "bar.o"])] {
        assert!(!has(&args, "-Wl,--as-needed"));
    }
}

#[test]
fn rejects_executable_link_arguments_before_wasm_ld_is_versioned() {
    let unversioned = Toolchain {
        lld_major: None,
        ..toolchain()
    };
    let error = build_clang_args(
        &strings(&["foo.c", "-o", "foo.wasm"]),
        &unversioned,
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap_err();
    assert!(error.contains("wasm-ld version is unresolved"), "{error}");
}

#[test]
fn rejects_executable_links_without_the_matching_clang_trace_preparation() {
    let error = build_clang_args(
        &strings(&["foo.c", "-o", "foo.wasm"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::C,
        None,
        None,
    )
    .unwrap_err();
    assert!(
        error.contains("executable linker arguments are unprepared"),
        "{error}"
    );
    // Over-ceiling prepared sizes are still rejected: that is a structural
    // requirement of the linker invocation, not the 8 MiB floor. (The
    // TypeScript test also rejected 1.5 and -1; a u64 cannot hold either.)
    // A sub-floor size is a valid caller choice, asserted below.
    let error = try_build_with(
        &["foo.c", "-o", "foo.wasm"],
        &toolchain(),
        MAX_MAIN_THREAD_STACK_SIZE + 1,
    )
    .unwrap_err();
    assert!(
        error.contains("prepared main-thread stack size must be a non-negative integer"),
        "{error}"
    );
}

#[test]
fn honours_a_prepared_stack_size_below_the_8_mib_default_floor() {
    // The floor is main_thread_stack_size's default for an absent request,
    // not an invariant of an already-prepared LinkerPreparation: a caller
    // that decided on a smaller value gets exactly that value linked in.
    let args = try_build_with(&["foo.c", "-o", "foo.wasm"], &toolchain(), 1024).unwrap();
    assert!(has(&args, "-Wl,-z,stack-size=1024"));
}

#[test]
fn only_a_requested_stack_size_becomes_the_thread_default() {
    let requested_symbol = format!("-Wl,-u,{STACK_SIZE_REQUESTED_SYMBOL}");
    // The SDK's floor sizes the main thread only.
    assert!(!has(
        &build(&["foo.c", "-o", "foo.wasm"]),
        &requested_symbol
    ));
    // A request, even one equal to the floor, also sizes new threads.
    let args = build_clang_args(
        &strings(&["foo.c", "-Wl,-z,stack-size=8388608", "-o", "foo.wasm"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::C,
        Some(LinkerPreparation::ExecutableLink {
            main_thread_stack_size_bytes: 8 * MIB,
            stack_size_requested: true,
            function_table_base: MIN_FUNCTION_TABLE_BASE,
        }),
        None,
    )
    .unwrap();
    assert!(has(&args, &requested_symbol));
}

#[test]
fn extracts_the_exact_pinned_wasm_ld_argv_from_a_clang_trace() {
    const LD: &str = "/opt/llvm/bin/wasm-ld";
    let expect_error = |trace: &str, linker: &str, message: &str| {
        let error = linker_args_from_clang_trace(trace, linker).unwrap_err();
        assert!(
            error.contains(message),
            "expected {message:?}, got {error:?}"
        );
    };
    let trace = [
        "clang version 21.1.7",
        r#" "/opt/llvm/bin/clang-21" "-cc1" "-iquote" "/tmp/include""#,
        r#" "/opt/llvm/bin/wasm-ld" "-m" "wasm32" "main.o" "-z" "stack-size=16777216""#,
    ]
    .join("\n");

    assert_eq!(
        linker_args_from_clang_trace(&trace, LD).unwrap(),
        Some(strings(&[
            "-m",
            "wasm32",
            "main.o",
            "-z",
            "stack-size=16777216"
        ]))
    );
    expect_error(&trace, "/other/wasm-ld", "emitted 0 commands");

    let no_link_trace = r#" "/opt/llvm/bin/clang-21" "-cc1" "-triple" "wasm32-unknown-unknown""#;
    assert_eq!(
        linker_args_from_clang_trace(no_link_trace, LD).unwrap(),
        None
    );
    // Clang assembles with -cc1as, and runs no -cc1 when every input is
    // assembly.
    let assembly_trace = " \"/opt/llvm/bin/clang-21\" \"-cc1as\" \"-filetype\" \"obj\"\n \"/opt/llvm/bin/wasm-ld\" \"main.o\"";
    assert_eq!(
        linker_args_from_clang_trace(assembly_trace, LD).unwrap(),
        Some(strings(&["main.o"]))
    );
    expect_error(
        " \"/opt/llvm/bin/clang-21\" \"-cc1\"\n \"/opt/llvm/bin/wasm-ld\" \"one.o\"\n \"/opt/llvm/bin/wasm-ld\" \"two.o\"",
        LD,
        "emitted 2 commands",
    );
    expect_error(
        " \"/opt/llvm/bin/clang-21\" \"-cc1\"\n \"/other/wasm-ld\" \"main.o\"",
        LD,
        "emitted 0 commands",
    );
    expect_error(
        " \"/opt/llvm/bin/clang-21\" \"-cc1\"\n \"/opt/llvm/bin/wasm-ld\" \"main.o\"\n \"/other/wasm-ld\" \"other.o\"",
        LD,
        "emitted 1 commands",
    );
    // A post-link wasm-opt job is expected, not a second linker.
    assert_eq!(
        linker_args_from_clang_trace(
            " \"/opt/llvm/bin/clang-21\" \"-cc1\"\n \"/opt/llvm/bin/wasm-ld\" \"main.o\"\n \"/opt/bin/wasm-opt\" \"a.wasm\"",
            LD,
        )
        .unwrap(),
        Some(strings(&["main.o"]))
    );
    expect_error(
        r#" "/opt/bin/wasm-opt" "a.wasm""#,
        LD,
        "no compiler or pinned linker jobs",
    );
    expect_error("clang version 21.1.7", LD, "no recognizable jobs");

    // A quoted newline belongs to its argument, not a new line of the trace.
    let newline_path_trace =
        " \"/opt/llvm/bin/wasm-ld\" \"main\nobject.o\" \"-z\" \"stack-size=16777216\"\n";
    assert_eq!(
        linker_args_from_clang_trace(newline_path_trace, LD).unwrap(),
        Some(strings(&["main\nobject.o", "-z", "stack-size=16777216"]))
    );
    // An unterminated quote on a non-job line does not swallow the jobs after it.
    assert_eq!(
        linker_args_from_clang_trace(&format!("\"unrelated unterminated diagnostic\n{trace}"), LD)
            .unwrap(),
        Some(strings(&[
            "-m",
            "wasm32",
            "main.o",
            "-z",
            "stack-size=16777216"
        ]))
    );
    expect_error(
        " \"/opt/llvm/bin/wasm-ld\" \"unterminated\n",
        LD,
        "unterminated quoted command",
    );

    // The driver working directory is the -working-directory in the slot
    // right after -resource-dir, not a later -Xclang one or -ffile-compilation-dir.
    let working_directory_trace = [
        concat!(
            r#" "/opt/llvm/bin/clang-21" "-cc1" "-ffile-compilation-dir=/spoofed" "#,
            r#""-resource-dir" "/opt/llvm/lib/clang/21" "-working-directory" "/tmp/build" "#,
            r#""-internal-isystem" "/opt/include" "-working-directory" "/xclang-only""#,
        ),
        r#" "/opt/llvm/bin/wasm-ld" "main.o""#,
    ]
    .join("\n");
    assert_eq!(
        working_directory_from_clang_trace(&working_directory_trace, "/tmp/project").unwrap(),
        "/tmp/build"
    );

    let initial_directory_trace = concat!(
        r#" "/opt/llvm/bin/clang-21" "-cc1" "-resource-dir" "/opt/llvm/lib/clang/21" "#,
        r#""-internal-isystem" "/opt/include" "-working-directory" "/xclang-only""#,
    );
    assert_eq!(
        working_directory_from_clang_trace(initial_directory_trace, "/tmp/project").unwrap(),
        "/tmp/project"
    );

    let inconsistent = "did not emit one consistent driver working directory";
    let error = working_directory_from_clang_trace(
        " \"/opt/llvm/bin/wasm-ld\" \"main.o\"\n",
        "/tmp/project",
    )
    .unwrap_err();
    assert!(error.contains(inconsistent), "{error}");
    let conflicting = [
        working_directory_trace.as_str(),
        r#" "/opt/llvm/bin/clang-21" "-cc1" "-resource-dir" "/opt/llvm/lib/clang/21" "-working-directory" "/other""#,
    ]
    .join("\n");
    let error = working_directory_from_clang_trace(&conflicting, "/tmp/project").unwrap_err();
    assert!(error.contains(inconsistent), "{error}");
}

// [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] The rerun post-link
// job keeps clang's command and skips the constraint-analysis pass.
#[test]
fn post_link_wasm_opt_skips_constraint_analysis() {
    assert_eq!(SKIP_CONSTRAINT_ANALYSIS, "--skip-pass=constraint-analysis");
    let scheduled = strings(&["/opt/bin/wasm-opt", "-Oz", "a.wasm", "-o", "a.wasm"]);
    assert_eq!(
        post_link_wasm_opt_job(&scheduled, false),
        strings(&[
            "/opt/bin/wasm-opt",
            "-Oz",
            "a.wasm",
            "-o",
            "a.wasm",
            "--skip-pass=constraint-analysis",
            SMALL_ONE_CALLER_INLINING,
        ])
    );
}

#[test]
fn post_link_wasm_opt_keeps_names_and_calls_on_request() {
    let scheduled = strings(&["/opt/bin/wasm-opt", "a.wasm", "-O3", "-o", "a.wasm"]);
    assert_eq!(
        post_link_wasm_opt_job(&scheduled, true),
        strings(&[
            "/opt/bin/wasm-opt",
            "--strip-dwarf",
            "-g",
            "--no-inline=*",
            "a.wasm",
            "-O3",
            "-o",
            "a.wasm",
            "--skip-pass=constraint-analysis",
        ])
    );
}

#[test]
fn a_command_that_only_links_a_program_is_optimized_unless_it_says_otherwise() {
    let link = |command: &[&str], package_build| {
        let command = strings(command);
        default_link_optimization(&parse_args(&command).unwrap(), &command, package_build)
    };
    let level = |command: &[&str]| link(command, false);
    assert_eq!(level(&["a.o", "libb.a", "-lm", "-o", "a.wasm"]), Some("-Os"));
    assert_eq!(level(&["a.o", "-g0", "-o", "a.wasm"]), Some("-Os"));
    for command in [
        // The command names a level, and wins.
        &["-O2", "a.o", "-o", "a.wasm"][..],
        &["-O0", "a.o", "-o", "a.wasm"],
        // A program to debug.
        &["-g", "a.o", "-o", "a.wasm"],
        // It compiles too: no level means -O0 to a C compiler.
        &["a.c", "b.o", "-o", "a.wasm"],
        &["-x", "c", "-", "b.o"],
        // Not a program.
        &["-shared", "a.o", "-o", "a.so"],
        &["-r", "a.o", "-o", "b.o"],
        &["-c", "a.c"],
    ] {
        assert_eq!(level(command), None, "{command:?}");
    }
    // Installing a package discards its DWARF, so there `-g` does not count.
    assert_eq!(link(&["-g", "a.o", "-o", "a.wasm"], true), Some("-Os"));
    assert_eq!(link(&["-g", "-O0", "a.o", "-o", "a.wasm"], true), None);
}

// [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] The driver itself
// runs the post-link job through `post_link_wasm_opt_job`: a fake clang
// schedules `wasm-opt -Oz` after its link of a module that does not fork,
// and a fake wasm-opt records the argv the driver gives it.
#[cfg(unix)]
#[test]
fn the_driver_runs_the_post_link_job_without_constraint_analysis() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("kandelo-cc-post-link-").unwrap();
    let bin = dir.path().to_str().unwrap().to_string();
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // Traces (-###) list a wasm-ld job and, unless --no-wasm-opt holds it
    // back, a wasm-opt job; a real run writes an empty module to -o.
    script(
        "clang",
        r#"#!/bin/sh
bin=$(dirname "$0")
out=; prev=; trace=0; held=0
for arg in "$@"; do
  [ "$prev" = -o ] && out=$arg
  [ "$arg" = "-###" ] && trace=1
  [ "$arg" = --no-wasm-opt ] && held=1
  prev=$arg
done
if [ "$trace" = 1 ]; then
  printf ' "%s/wasm-ld" "main.o" "-o" "%s"\n' "$bin" "$out" >&2
  [ "$held" = 1 ] || printf ' "%s/wasm-opt" "-Oz" "%s" "-o" "%s"\n' "$bin" "$out" "$out" >&2
  exit 0
fi
printf '\000asm\001\000\000\000' > "$out"
"#,
    );
    script(
        "wasm-opt",
        r#"#!/bin/sh
printf '%s\n' "$@" > "$(dirname "$0")/wasm-opt.args"
"#,
    );

    let output = format!("{bin}/a.wasm");
    let status = run_compiler_driver(
        &format!("{bin}/clang"),
        &strings(&["main.o", "-o", &output]),
        true,
        None,
        kandelo_cc::driver::LinkTarget::Cross {
            defer_checkpoint_executables: false,
        },
    )
    .unwrap();
    assert_eq!(status, 0);
    let recorded = std::fs::read_to_string(dir.path().join("wasm-opt.args")).unwrap();
    assert_eq!(
        recorded.lines().collect::<Vec<_>>(),
        vec![
            "-Oz",
            output.as_str(),
            "-o",
            output.as_str(),
            SKIP_CONSTRAINT_ANALYSIS,
            SMALL_ONE_CALLER_INLINING
        ]
    );
}

#[test]
fn preserves_stack_after_data_layout_with_lld_22_and_newer() {
    let lld_22 = Toolchain {
        lld_major: Some(22),
        ..toolchain()
    };
    let args = try_build_with(&["foo.c", "-o", "foo.wasm"], &lld_22, 8 * MIB).unwrap();

    assert!(has(&args, "-Wl,--no-stack-first"));
}

#[test]
fn uses_lld_21_defaults_without_passing_its_unsupported_negative_option() {
    let lld_21 = Toolchain {
        lld_major: Some(21),
        ..toolchain()
    };
    let args = try_build_with(&["foo.c", "-o", "foo.wasm"], &lld_21, 8 * MIB).unwrap();

    assert!(!has(&args, "-Wl,--no-stack-first"));
}

fn build_cxx(user_args: &[&str]) -> Vec<String> {
    build_clang_args(
        &strings(user_args),
        &toolchain(),
        WasmArch::Wasm32,
        Language::Cxx,
        executable_link(8 * MIB),
        None,
    )
    .unwrap()
}

fn position(args: &[String], value: &str) -> usize {
    args.iter()
        .position(|a| a == value)
        .unwrap_or_else(|| panic!("{value} missing from {args:?}"))
}

#[test]
fn cxx_executable_links_get_the_cxx_library_between_the_callers_inputs_and_libc() {
    // POSIX names no C++ compiler; every Unix C++ driver links its C++
    // library by default, and clang's choice for this target is these two.
    let args = build_cxx(&["main.cpp", "-lfoo", "-o", "app.wasm"]);
    let (lcxx, lcxxabi) = (position(&args, "-lc++"), position(&args, "-lc++abi"));
    assert_eq!(lcxxabi, lcxx + 1);
    assert!(position(&args, "-lfoo") < lcxx);
    assert!(lcxxabi < position(&args, "/tmp/sysroot/lib/libc.a"));
}

/// A shared library that imports `symbol` and needs the libraries `needed`.
fn shared_library(dir: &std::path::Path, file: &str, symbol: &str, needed: &[&str]) -> String {
    let name = |text: &str| [&[text.len() as u8], text.as_bytes()].concat();
    let mut list = vec![needed.len() as u8];
    for library in needed {
        list.extend(name(library));
    }
    let mut dylink = name("dylink.0");
    dylink.extend([2, list.len() as u8]);
    dylink.extend(list);
    let mut imports = vec![1];
    imports.extend(name("env"));
    imports.extend(name(symbol));
    imports.extend([0, 0]);
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    for (id, body) in [(0, dylink), (1, vec![1, 0x60, 0, 0]), (2, imports)] {
        module.extend([id, body.len() as u8]);
        module.extend(body);
    }
    let path = dir.join(file);
    std::fs::write(&path, module).unwrap();
    path.to_str().unwrap().into()
}

/// On macOS, Linux and the BSDs a C++ shared library names its runtime, so a
/// C program links with the library alone.
#[test]
fn a_c_program_that_links_a_cxx_shared_library_gets_the_cxx_runtime() {
    let dir = TempDir::new("kandelo-cc-cxx-library-").unwrap();
    let search = format!("-L{}", dir.path().display());
    let cxx = shared_library(dir.path(), "libcxx-user.so", "_ZSt9terminatev", &[]);
    let through = shared_library(dir.path(), "libthrough.so", "puts", &["libcxx-user.so"]);
    let plain = shared_library(dir.path(), "libplain.so", "puts", &["libmissing.so"]);
    for link in [
        &["main.o", &cxx, "-o", "app"][..],
        &["main.o", &search, "-lcxx-user", "-o", "app"][..],
        &["main.o", "-L", dir.path().to_str().unwrap(), "-l", "cxx-user", "-o", "app"][..],
        &["main.o", &through, "-o", "app"][..],
    ] {
        let args = build(link);
        assert!(position(&args, "-lc++") < position(&args, "-lc++abi"), "{link:?}");
        assert!(has(&args, "/tmp/glue/cxxrt_entry.cpp"), "{link:?}");
    }
    for link in [
        &["main.o", &plain, "-o", "app"][..],
        &["main.o", &search, "-lplain", "-labsent", "-o", "app"][..],
        &["main.o", &cxx, "-nostdlib++", "-o", "app"][..],
    ] {
        let args = build(link);
        assert!(!has(&args, "-lc++"), "{link:?}");
        assert!(!has(&args, "/tmp/glue/cxxrt_entry.cpp"), "{link:?}");
    }
}

/// Clang does so on macOS and the BSDs, whose C++ library is libc++ too.
#[test]
fn linking_libstdcxx_links_libcxx() {
    for link in [&["main.o", "-lstdc++", "-o", "app"][..], &["main.o", "-l", "stdc++", "-o", "app"][..]] {
        let args = build(link);
        assert!(position(&args, "-lc++") < position(&args, "-lc++abi"), "{args:?}");
        assert!(has(&args, "/tmp/glue/cxxrt_entry.cpp"), "{args:?}");
        assert!(!joined_contains(&args, "stdc++"), "{args:?}");
    }
    let args = build(&["main.o", "-nostdlib", "-lstdc++", "-o", "app"]);
    assert!(has(&args, "-lstdc++") && !has(&args, "-lc++"), "{args:?}");
}

/// `clang++ -Werror -stdlib=libc++ -c` must not fail for an unused option.
#[test]
fn cxx_commands_accept_the_name_of_the_only_cxx_library() {
    for command in [&["-stdlib=libc++", "-c", "a.cpp"][..], &["-stdlib=libc++", "a.o", "-o", "app"][..]] {
        assert!(!has(&build_cxx(command), "-stdlib=libc++"), "{command:?}");
    }
}

#[test]
fn cxx_library_is_not_added_to_c_links_side_modules_or_opted_out_links() {
    assert!(!has(&build(&["main.c", "-o", "app.wasm"]), "-lc++"));
    for opt_out in ["-nostdlib", "-nodefaultlibs", "-nostdlib++"] {
        assert!(
            !has(
                &build_cxx(&["main.cpp", opt_out, "-o", "app.wasm"]),
                "-lc++"
            ),
            "{opt_out}"
        );
    }
    let side = build_clang_args(
        &strings(&["-shared", "-fPIC", "lib.cpp", "-o", "lib.so"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::Cxx,
        None,
        None,
    )
    .unwrap();
    assert!(!has(&side, "-lc++"));
    // Compile-only invocations link nothing.
    let compile = build_clang_args(
        &strings(&["-c", "a.cpp"]),
        &toolchain(),
        WasmArch::Wasm32,
        Language::Cxx,
        None,
        None,
    )
    .unwrap();
    assert!(!has(&compile, "-lc++"));
}

fn compile_cxx_driver(user_args: &[&str]) -> Vec<String> {
    build_clang_args(
        &strings(user_args),
        &toolchain(),
        WasmArch::Wasm32,
        Language::Cxx,
        None,
        None,
    )
    .unwrap()
}

#[test]
fn cxx_compiles_get_wasm_exception_handling_without_a_caller_flag() {
    // Build systems know nothing about Kandelo; the SDK supplies what C++
    // exceptions need on this target.
    assert!(has(
        &compile_cxx_driver(&["-c", "a.cpp"]),
        "-fwasm-exceptions"
    ));
    assert!(has(
        &build_cxx(&["main.cpp", "-o", "app.wasm"]),
        "-fwasm-exceptions"
    ));
    assert!(has(
        &compile_cxx_driver(&["-shared", "-fPIC", "lib.cc", "-o", "lib.so"]),
        "-fwasm-exceptions"
    ));
    // The C driver compiles C++ sources as C++, and so does any -x c++.
    assert!(has(&build(&["-c", "a.cpp"]), "-fwasm-exceptions"));
    assert!(has(
        &build(&["-x", "c++", "-c", "a.txt"]),
        "-fwasm-exceptions"
    ));
}

#[test]
fn c_compiles_and_object_links_keep_their_flags() {
    for args in [
        build(&["-c", "a.c"]),
        build(&["a.c", "-o", "a.wasm"]),
        build(&["a.o", "b.o", "-o", "a.wasm"]),
        build_cxx(&["a.o", "-o", "a.wasm"]),
        compile_cxx_driver(&["-x", "c", "-c", "a.c"]),
        compile_cxx_driver(&["-c", "start.s"]),
    ] {
        assert!(!has(&args, "-fwasm-exceptions"), "{args:?}");
    }
}

#[test]
fn an_explicit_no_exceptions_reaches_clang_after_the_sdk_default() {
    // The last of -fexceptions/-fno-exceptions wins in clang, and
    // -fno-exceptions leaves the Wasm EH backend nothing to lower.
    let args = compile_cxx_driver(&["-fno-exceptions", "-c", "a.cpp"]);
    assert!(position(&args, "-fwasm-exceptions") < position(&args, "-fno-exceptions"));
}

#[test]
fn glue_compiles_stay_c() {
    let args = build_glue_compile_args(
        &strings(&["/tmp/glue/channel_syscall.c"]),
        &toolchain(),
        WasmArch::Wasm32,
        &[],
    );
    assert!(!has(&args, "-fwasm-exceptions"));
}

// The guest's local directories (`toolchain::LocalDirs`).

/// The toolchain of a build for a Kandelo guest.
fn guest_toolchain() -> Toolchain {
    Toolchain {
        local_dirs: LocalDirs::guest(),
        ..toolchain()
    }
}

fn build_for(toolchain: &Toolchain, language: Language, user_args: &[&str]) -> Vec<String> {
    build_clang_args(
        &strings(user_args),
        toolchain,
        WasmArch::Wasm32,
        language,
        executable_link(8 * MIB),
        None,
    )
    .unwrap()
}

/// The command shapes the local directories matter to: compiles, links
/// with and without sources, side modules, C and C++.
const LOCAL_DIR_COMMANDS: &[(Language, &[&str])] = &[
    (Language::C, &["-c", "a.c", "-o", "a.o"]),
    (Language::C, &["-E", "a.c"]),
    (Language::C, &["a.c", "-lfoo", "-o", "a.wasm"]),
    (Language::C, &["a.o", "-lfoo", "-o", "a.wasm"]),
    (Language::C, &["-shared", "-fPIC", "lib.c", "-o", "lib.so"]),
    (Language::Cxx, &["-c", "a.cpp"]),
    (Language::Cxx, &["a.cpp", "-o", "a.wasm"]),
];

#[test]
fn a_cross_build_searches_no_local_directories() {
    // The build machine's /usr/local belongs to another system.
    for (language, command) in LOCAL_DIR_COMMANDS {
        let args = build_for(&toolchain(), *language, command);
        assert!(
            !joined_contains(&args, "/usr/local"),
            "{command:?}: {args:?}"
        );
        assert!(!has(&args, "-nostdinc++"), "{command:?}: {args:?}");
    }
}

#[test]
fn a_guest_build_searches_local_headers_after_the_callers_as_system_headers() {
    let args = build_for(
        &guest_toolchain(),
        Language::C,
        &[
            "-Iinc",
            "-isystem",
            "sys",
            "-idirafter",
            "late",
            "-c",
            "a.c",
        ],
    );
    let local = position(&args, "/usr/local/include");
    assert_eq!(args[local - 1], "-isystem", "{args:?}");
    assert!(position(&args, "-Iinc") < local, "{args:?}");
    assert!(position(&args, "sys") < local, "{args:?}");
    // An assembly-only compile reads no headers; clang must not warn.
    let start = position(&args, "--start-no-unused-arguments");
    let end = position(&args, "--end-no-unused-arguments");
    assert!(start < local && local < end, "{args:?}");
    // A compile links nothing: clang would warn about an unused -L.
    assert!(!joined_contains(&args, "-L/usr/local/lib"), "{args:?}");
    assert!(
        !has(&args, "-nostdinc++"),
        "C needs no C++ header order: {args:?}"
    );
}

#[test]
fn a_guest_link_searches_local_libraries_after_the_callers() {
    for command in [
        &["main.c", "-Llib", "-lfoo", "-o", "app.wasm"][..],
        &["main.o", "-L", "lib", "-lfoo", "-o", "app.wasm"],
        &[
            "-shared", "-fPIC", "lib.c", "-Llib", "-lfoo", "-o", "lib.so",
        ],
        // -nostdlib leaves out libraries, not directories: clang keeps its
        // sysroot's lib with it, and the local one stays too.
        &["main.o", "-nostdlib", "-Llib", "-o", "app.wasm"],
        &["main.o", "-nodefaultlibs", "-Llib", "-o", "app.wasm"],
    ] {
        let args = build_for(&guest_toolchain(), Language::C, command);
        let local = position(&args, "-L/usr/local/lib");
        let caller = args
            .iter()
            .position(|a| a == "-Llib" || a == "lib")
            .unwrap();
        assert!(caller < local, "{command:?}: {args:?}");
        assert_eq!(
            args.iter().filter(|a| a.contains("/usr/local/lib")).count(),
            1,
            "{args:?}"
        );
    }
}

#[test]
fn guest_cxx_compiles_search_libcxx_headers_before_the_local_ones() {
    // As a Unix C++ compiler does: the C++ library's headers, then the
    // local headers, then clang's and the sysroot's.
    let args = build_for(
        &guest_toolchain(),
        Language::Cxx,
        &["-isystem", "sys", "-c", "a.cpp"],
    );
    let libcxx = position(&args, "/tmp/sysroot/include/c++/v1");
    assert_eq!(args[libcxx - 1], "-isystem", "{args:?}");
    assert!(has(&args, "-nostdinc++"), "{args:?}");
    assert!(position(&args, "sys") < libcxx, "{args:?}");
    assert!(libcxx < position(&args, "/usr/local/include"), "{args:?}");
    // A caller who chooses the C++ headers keeps clang's handling of them.
    for chooser in [
        "-nostdinc++",
        "-stdlib=libstdc++",
        "-stdlib++-isystem/opt/cxx",
    ] {
        let args = build_for(&guest_toolchain(), Language::Cxx, &[chooser, "-c", "a.cpp"]);
        assert!(!joined_contains(&args, "c++/v1"), "{chooser}: {args:?}");
        let expected = usize::from(chooser == "-nostdinc++");
        assert_eq!(
            args.iter().filter(|a| *a == "-nostdinc++").count(),
            expected,
            "{args:?}"
        );
        assert!(has(&args, "/usr/local/include"), "{chooser}: {args:?}");
    }
    let args = build_for(
        &guest_toolchain(),
        Language::Cxx,
        &["-stdlib=libc++", "-c", "a.cpp"],
    );
    assert!(has(&args, "/tmp/sysroot/include/c++/v1"), "{args:?}");
}

#[test]
fn a_profiled_link_takes_the_runtime_that_the_sdk_ships() {
    let sysroot = std::env::temp_dir().join(format!("kandelo-cc-profile-{}", std::process::id()));
    std::fs::create_dir_all(sysroot.join("lib")).unwrap();
    let toolchain = Toolchain { sysroot: sysroot.to_str().unwrap().to_string(), ..toolchain() };
    let runtime = format!("{}/lib/libclang_rt.profile.a", toolchain.sysroot);
    let link = |args: &[&str]| try_build_with(args, &toolchain, 8 * 1024 * 1024).unwrap();
    // Without one, clang's own name for it stays, and wasm-ld reports it.
    assert!(!has(&link(&["-fprofile-instr-generate", "main.o"]), "-noprofilelib"));
    std::fs::write(&runtime, "").unwrap();
    for args in [&["-fprofile-instr-generate", "main.o"][..], &["-shared", "-fprofile-instr-generate", "main.o"]] {
        let args = link(args);
        assert!(has(&args, "-noprofilelib") && has(&args, &runtime), "{args:?}");
    }
    assert!(!has(&link(&["main.o"]), &runtime));
    assert!(!has(&link(&["-c", "-fprofile-instr-generate", "main.c"]), &runtime));
    std::fs::remove_dir_all(sysroot).unwrap();
}

/// A guest toolchain whose sysroot holds musl's `<stdc-predef.h>`.
fn toolchain_with_stdc_predef(name: &str) -> (Toolchain, String) {
    let sysroot = std::env::temp_dir().join(format!("kandelo-cc-{name}-{}", std::process::id()));
    std::fs::create_dir_all(sysroot.join("include")).unwrap();
    std::fs::write(sysroot.join("include/stdc-predef.h"), "#define __STDC_ISO_10646__ 201206L\n")
        .unwrap();
    let sysroot = sysroot.to_str().unwrap().to_string();
    (Toolchain { sysroot, ..guest_toolchain() }, "stdc-predef.h".to_string())
}

#[test]
fn a_compile_reads_musls_stdc_predef_header_first() {
    let (toolchain, header) = toolchain_with_stdc_predef("predef");
    for command in [&["-c", "a.c", "-o", "a.o"][..], &["-E", "a.c"], &["a.c", "-o", "a.wasm"]] {
        let args = build_for(&toolchain, Language::C, command);
        let at = index_of(&args, &header).expect("stdc-predef include");
        assert_eq!(args[at - 1], "-include", "{command:?}: {args:?}");
    }
    assert!(has(&build_for(&toolchain, Language::Cxx, &["-c", "a.cpp"]), &header));
}

#[test]
fn a_sysroot_without_stdc_predef_includes_nothing() {
    let args = build_for(&guest_toolchain(), Language::C, &["-c", "a.c"]);
    assert!(!joined_contains(&args, "stdc-predef.h"), "{args:?}");
}

#[test]
fn nostdinc_and_freestanding_leave_out_stdc_predef() {
    let (toolchain, header) = toolchain_with_stdc_predef("nostdinc");
    for option in ["-nostdinc", "--no-standard-includes", "-nostdlibinc", "-ffreestanding"] {
        let args = build_for(&toolchain, Language::C, &[option, "-c", "a.c"]);
        assert!(!has(&args, &header), "{option}: {args:?}");
    }
}

#[test]
fn nostdinc_and_nostdlibinc_leave_out_the_local_headers() {
    for option in ["-nostdinc", "--no-standard-includes", "-nostdlibinc"] {
        for language in [Language::C, Language::Cxx] {
            let source = if language == Language::C {
                "a.c"
            } else {
                "a.cpp"
            };
            let args = build_for(&guest_toolchain(), language, &[option, "-c", source]);
            assert!(
                !joined_contains(&args, "/usr/local/include"),
                "{option}: {args:?}"
            );
            assert!(!joined_contains(&args, "c++/v1"), "{option}: {args:?}");
            assert!(!has(&args, "-nostdinc++"), "{option}: {args:?}");
        }
    }
}

#[test]
fn a_link_searches_library_path_before_the_callers_inputs() {
    let toolchain = Toolchain {
        local_dirs: LocalDirs { library_path: strings(&["/host/a", "b"]), ..LocalDirs::guest() },
        ..toolchain()
    };
    for command in [&["a.o", "-lfoo", "-o", "a.wasm"][..], &["-shared", "a.o", "-lfoo", "-o", "lib.so"]] {
        let args = build_for(&toolchain, Language::C, command);
        let first = position(&args, "-L/host/a");
        assert_eq!(args[first - 1..first + 3], strings(&["-Xlinker", "-L/host/a", "-Xlinker", "-Lb"]), "{args:?}");
        assert!(first < position(&args, "a.o"), "{args:?}");
    }
    let compile = build_for(&toolchain, Language::C, &["-c", "a.c"]);
    assert!(!has(&compile, "-L/host/a"), "{compile:?}");
}

#[test]
fn a_delegated_call_builds_the_guests_arguments_at_host_paths() {
    // The build machine's driver serving a guest's call searches what the
    // guest's driver searches, where the build machine reaches it.
    let guest_sysroot = "/usr";
    let guest = Toolchain {
        sysroot: guest_sysroot.into(),
        ..guest_toolchain()
    };
    let delegated = Toolchain {
        sysroot: "/host/sdk/sysroot".into(),
        local_dirs: LocalDirs::from_delegated_maps(
            "/host/prefix/include=/usr/local/include\n/host/prefix/lib=/usr/local/lib",
        ),
        ..toolchain()
    };
    for (language, command) in LOCAL_DIR_COMMANDS {
        let in_guest = build_for(&guest, *language, command);
        let native: Vec<String> = build_for(&delegated, *language, command)
            .iter()
            .map(|arg| {
                arg.replace("/host/sdk/sysroot", guest_sysroot)
                    .replace("/host/prefix", "/usr/local")
            })
            .collect();
        assert_eq!(native, in_guest, "{command:?}");
    }
}
