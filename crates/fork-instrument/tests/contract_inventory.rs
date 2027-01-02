use fork_instrument::contract_inventory::{
    ArtifactAbiVersion, artifact_identity, legacy_asyncify_exports, reserved_env_imports,
};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[test]
fn artifact_identity_reads_abi_thunks_without_decoding_modern_helpers_as_text() {
    let bytes = wat::parse_str(
        r#"
        (module
          (type $cell (struct (field (mut i32))))
          (memory i64 1)
          (func $modern_helper (result (ref null $cell))
            ref.null $cell)
          (func $ctors)
          (func $abi_actual (result i32)
            i32.const 43)
          (func (export "__abi_version") (result i32)
            call $ctors
            call $abi_actual))
        "#,
    )
    .expect("compile artifact identity WAT");
    let identity = artifact_identity(&bytes).expect("inspect artifact identity");

    assert_eq!(identity.relocatable, 0);
    assert_eq!(identity.memory_count, 1);
    assert_eq!(identity.memory64_count, 1);
    assert_eq!(identity.abi_version, ArtifactAbiVersion::Present(43));
    assert_eq!(identity.imports_kernel_fork, 0);
    assert_eq!(identity.imports_side_fork, 0);
    assert_eq!(identity.has_fork_exports, 0);
    assert_eq!(identity.dylink_section_count, 0);
    assert_eq!(identity.dylink_is_first_section, 0);
    assert_eq!(identity.env_memory_count, 0);
    assert_eq!(identity.unsupported_side_import_count, 0);
    assert_eq!(
        identity.to_string(),
        "0\t1\t1\tpresent\t43\t0\t0\t0\t0\t0\t0\t0"
    );
}

#[test]
fn artifact_identity_captures_side_module_loader_contract() {
    let module = wat::parse_str(
        r#"
        (module
          (import "env" "memory" (memory 1))
          (import "env" "fork" (func (result i32)))
          (import "GOT.mem" "state" (global i32))
          (import "GOT.func" "callback" (global i32)))
        "#,
    )
    .expect("compile side-module WAT");
    let dylink = [
        0x00, 0x0f, 0x08, b'd', b'y', b'l', b'i', b'n', b'k', b'.', b'0', 0x01, 0x04, 0x00,
        0x00, 0x00, 0x00,
    ];
    let mut side_module = Vec::with_capacity(module.len() + dylink.len());
    side_module.extend_from_slice(&module[..8]);
    side_module.extend_from_slice(&dylink);
    side_module.extend_from_slice(&module[8..]);

    let identity = artifact_identity(&side_module).expect("inspect side-module identity");
    assert_eq!(identity.dylink_section_count, 1);
    assert_eq!(identity.dylink_is_first_section, 1);
    assert_eq!(identity.env_memory_count, 1);
    assert_eq!(identity.unsupported_side_import_count, 0);
    assert_eq!(identity.imports_side_fork, 1);
    assert_eq!(identity.imports_kernel_fork, 0);
}

#[test]
fn inventories_only_exported_legacy_asyncify_functions() {
    // The retired Asyncify transform exports asyncify_start_unwind and its
    // siblings. Binaryen's wasm-opt, which implements that transform, carries
    // the same names as data and must not be mistaken for its output.
    let exporting = wat::parse_str(
        r#"
        (module
          (func $unwind)
          (func $state (result i32) i32.const 0)
          (export "asyncify_start_unwind" (func $unwind))
          (export "asyncify_get_state" (func $state))
          (export "main" (func $unwind)))
        "#,
    )
    .expect("compile exporting WAT");
    assert_eq!(
        legacy_asyncify_exports(&exporting).expect("inventory exports"),
        vec!["asyncify_start_unwind", "asyncify_get_state"],
    );

    let text_only = wat::parse_str(
        r#"
        (module
          (memory 1)
          (data (i32.const 0) "asyncify_start_unwind asyncify_get_state")
          (func $main)
          (export "main" (func $main)))
        "#,
    )
    .expect("compile text-only WAT");
    assert!(legacy_asyncify_exports(&text_only).expect("inventory exports").is_empty());
}

#[test]
fn inventories_reserved_env_imports_in_modern_modules() {
    let bytes = wat::parse_str(
        r#"
        (module
          (type $cell (struct (field (mut i32))))
          (import "env" "__kandelo_after_fork_child" (func))
          (import "env" "__kandelo_vm_interrupt_after" (func (param i32 i32 i32)))
          (import "env" "gbm_private_memory" (memory 1))
          (import "env" "__kandelo_fork_module_activation" (global i32))
          (import "env" "package_callback" (func))
          (func (result (ref null $cell))
            ref.null $cell))
        "#,
    )
    .expect("compile modern reserved-import WAT");

    let imports = reserved_env_imports(&bytes).expect("inventory reserved imports");
    assert_eq!(
        imports
            .iter()
            .map(|import| (import.kind, import.identity.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("func", "env.__kandelo_after_fork_child"),
            ("func", "env.__kandelo_vm_interrupt_after"),
            ("memory", "env.gbm_private_memory"),
        ]
    );
}

/// A library that names the shared GL driver imports EGL and GLES from it.
/// Any other library that is given leaves them unresolved, and libdrm, GBM
/// and libc's private helpers exist only as archives.
#[test]
fn a_library_linked_against_the_shared_gl_driver_imports_it() {
    let library = |needed: &str| {
        // WASM_DYLINK_NEEDED (2) with one name.
        let section = format!("\\02\\{:02x}\\01\\{:02x}{needed}", needed.len() + 2, needed.len());
        wat::parse_str(format!(
            r#"(module
                 (@custom "dylink.0" (before first) "{section}")
                 (import "env" "eglInitialize" (func))
                 (import "env" "glClear" (func))
                 (import "env" "gbm_surface_create" (func))
                 (import "env" "drmAuthMagic" (func))
                 (import "env" "__kandelo_after_fork_child" (func)))"#
        ))
        .expect("compile a library")
    };
    let refused = |needed: &str| -> Vec<String> {
        reserved_env_imports(&library(needed)).unwrap().into_iter().map(|import| import.identity).collect()
    };
    let others = ["env.gbm_surface_create", "env.drmAuthMagic", "env.__kandelo_after_fork_child"];
    assert_eq!(refused("libkandelo-gl.so.1"), others);
    assert_eq!(refused("libscene.so.1"), [&["env.eglInitialize", "env.glClear"][..], &others].concat());
}

#[test]
fn inventories_sysroot_platform_library_imports() {
    // Entry points of sysroot/lib/{libdrm,libgbm,libEGL,libGLESv2}.a. The host
    // implements none of them, so an import is always a link that missed the
    // archive — the shape that shipped a broken sdl2.wasm.
    let bytes = wat::parse_str(
        r#"
        (module
          (import "env" "drmAuthMagic" (func (param i32 i32) (result i32)))
          (import "env" "gbm_surface_create" (func (result i32)))
          (import "env" "eglGetPlatformDisplay" (func (result i32)))
          (import "env" "glPixelStorei" (func (param i32 i32)))
          ;; Lowercase lookalikes belong to ordinary packages, not to the
          ;; platform libraries: the tail after the prefix must be uppercase.
          (import "env" "glob" (func (result i32)))
          (import "env" "drmgetenv" (func (result i32)))
          (import "env" "eglue" (func (result i32)))
          (import "env" "gbmfoo" (func (result i32)))
          (func (export "_start")))
        "#,
    )
    .expect("compile platform-library import WAT");

    let imports = reserved_env_imports(&bytes).expect("inventory reserved imports");
    assert_eq!(
        imports
            .iter()
            .map(|import| import.identity.as_str())
            .collect::<Vec<_>>(),
        vec![
            "env.drmAuthMagic",
            "env.gbm_surface_create",
            "env.eglGetPlatformDisplay",
            "env.glPixelStorei",
        ]
    );
}

#[test]
fn artifact_identity_distinguishes_missing_and_invalid_abi_exports() {
    let missing = wat::parse_str(r#"(module (memory 1))"#).expect("compile missing ABI WAT");
    assert_eq!(
        artifact_identity(&missing)
            .expect("inspect missing ABI")
            .abi_version,
        ArtifactAbiVersion::Missing,
    );

    let dynamic = wat::parse_str(
        r#"
        (module
          (memory 1)
          (global $version i32 (i32.const 43))
          (func (export "__abi_version") (result i32)
            global.get $version))
        "#,
    )
    .expect("compile dynamic ABI WAT");
    assert_eq!(
        artifact_identity(&dynamic)
            .expect("inspect invalid ABI")
            .abi_version,
        ArtifactAbiVersion::Invalid,
    );
}

/// The rules have their tests in `wasm-artifact`. Here is that the tool's own
/// output passes them, and what a script reads.
#[test]
fn cli_fork_support_prints_one_word_and_then_what_is_wrong() {
    let raw = wat::parse_str(
        r#"(module
             (import "kernel" "kernel_fork" (func $fork (param i32) (result i32)))
             (memory 1)
             (func (export "_start") (drop (call $fork (i32.const 0)))))"#,
    )
    .expect("compile a forking program");
    let whole = fork_instrument::instrument(&raw, &Default::default()).expect("instrument");
    let mut damaged = whole.clone();
    let export = b"kandelo_fork_state";
    let at = damaged.windows(export.len()).position(|name| name == export).expect("find the export");
    damaged[at] = b'x';
    let run = |bytes: &[u8]| {
        let path = temp_wasm("fork-support", bytes);
        let output = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg("--fork-support")
            .arg(&path)
            .output()
            .expect("run fork support CLI");
        let _ = fs::remove_file(path);
        output
    };
    for (bytes, expected) in [
        (&raw, "missing\nimports kernel.kernel_fork and was not prepared with wasm-fork-instrument\n"),
        (&whole, "complete\n"),
        (&damaged, "incomplete\nincomplete wasm-fork-instrument exports; missing kandelo_fork_state\n"),
    ] {
        let output = run(bytes);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
    let unreadable = run(&whole[..whole.len() / 2]);
    assert_eq!(unreadable.status.code(), Some(1));
    assert!(unreadable.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unreadable.stderr).contains("malformed"));
}

#[test]
fn cli_reserved_import_inventory_emits_typed_rows() {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "kandelo-reserved-import-inventory-{}-{id}.wasm",
        std::process::id()
    ));
    fs::write(
        &path,
        wat::parse_str(
            r#"
            (module
              (import "env" "__kandelo_after_fork_child" (func))
              (import "env" "gbm_private_global" (global i32)))
            "#,
        )
        .expect("compile reserved-import WAT"),
    )
    .expect("write reserved-import module");

    let output = Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
        .arg("--reserved-env-imports")
        .arg(&path)
        .output()
        .expect("run reserved import inventory CLI");
    let _ = fs::remove_file(path);

    assert!(
        output.status.success(),
        "reserved import CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("UTF-8 reserved imports"),
        concat!(
            "func\tenv.__kandelo_after_fork_child\n",
            "global\tenv.gbm_private_global\n",
        )
    );
    assert!(output.stderr.is_empty());
}

fn temp_wasm(label: &str, bytes: &[u8]) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "kandelo-{label}-{}-{id}.wasm",
        std::process::id()
    ));
    fs::write(&path, bytes).expect("write temp module");
    path
}

#[test]
fn cli_legacy_asyncify_inventory_prints_only_exported_names() {
    let exporting = temp_wasm(
        "asyncify-exports",
        &wat::parse_str(r#"(module (func (export "asyncify_stop_rewind")) (func (export "main")))"#)
            .expect("compile exporting WAT"),
    );
    let text_only = temp_wasm(
        "asyncify-text",
        &wat::parse_str(r#"(module (memory 1) (data (i32.const 0) "asyncify_stop_rewind"))"#)
            .expect("compile text-only WAT"),
    );
    let run = |path: &PathBuf| {
        Command::new(env!("CARGO_BIN_EXE_wasm-fork-instrument"))
            .arg("--legacy-asyncify-exports")
            .arg(path)
            .output()
            .expect("run legacy Asyncify inventory CLI")
    };
    let exported = run(&exporting);
    let text = run(&text_only);
    let _ = fs::remove_file(exporting);
    let _ = fs::remove_file(text_only);
    assert!(exported.status.success() && text.status.success());
    assert_eq!(String::from_utf8_lossy(&exported.stdout), "asyncify_stop_rewind\n");
    assert!(text.stdout.is_empty());
}
