//! Build the wasm32 syscall submit module (`crates/syscall-submit`), check
//! it, and hand its path to the kernel, which embeds it
//! (`kernel_syscall_submit_module32_*`).
//!
//! WHY THE KERNEL CARRIES IT: the module is the kernel's transport. It reads
//! the channel layout and the in-thread entry's results, so it must match the
//! kernel it talks to, and every host that has a kernel then has the right
//! module with no separate artifact to resolve, stage or package.
//!
//! WHY A NESTED CARGO BUILD: the module is a different program from the kernel
//! (its own link flags: it imports a program's memory instead of the kernel's
//! and exports none), and Cargo cannot give one crate's link different flags
//! from another's in one build. The nested build uses its own target
//! directory under `OUT_DIR`, so it never waits on the outer build's lock.
//!
//! The check refuses a module that would put its own state in the program's
//! memory: a static of any kind (the linker's `__data_end` must be 0; on
//! shared memory a static also brings a `__wasm_init_memory` start
//! function), data or element segments (written at instantiation), a start
//! function, tables, or any instruction that reads or writes a global (a
//! stack pointer or TLS base). The linker still defines an unused
//! `__stack_pointer`, and rustc exports the linker's immutable `__heap_base`
//! and `__data_end` from every wasm link; nothing reads them. Imports and the
//! submit exports must be exactly `wasm_posix_shared::syscall_submit`'s, and
//! the memory import must accept every wasm32 program memory.
use std::path::{Path, PathBuf};
use std::process::Command;
use wasm_posix_shared::syscall_submit as contract;
use wasmparser::{
    CompositeInnerType, ExternalKind, FuncType, Operator, Parser, Payload, TypeRef, ValType,
};

const WASM32_MAX_PAGES: u64 = 65536;
const LINKER_CONSTANTS: [&str; 2] = ["__heap_base", "__data_end"];

/// The module's link: programs' memory model (shared, atomics) on an imported
/// memory of any size, with no stack of its own.
const RUSTFLAGS: &[&str] = &[
    "-Ctarget-feature=+atomics,+bulk-memory,+mutable-globals",
    "-Zunstable-options",
    "-Cpanic=immediate-abort",
    "-Copt-level=3",
    "-Clink-arg=--no-entry",
    "-Clink-arg=--import-memory",
    "-Clink-arg=--shared-memory",
    "-Clink-arg=-zstack-size=0",
    "-Clink-arg=--initial-memory=65536",
    "-Clink-arg=--max-memory=4294967296",
];

pub fn build(workspace: &Path, out_dir: &Path) -> PathBuf {
    for input in ["crates/syscall-submit", "crates/shared/src", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", workspace.join(input).display());
    }
    let target_dir = out_dir.join("syscall-submit-target");
    let mut flags: Vec<String> = RUSTFLAGS.iter().map(|flag| flag.to_string()).collect();
    for name in contract::EXPORTS {
        flags.push(format!("-Clink-arg=--export={name}"));
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(workspace)
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "kandelo-syscall-submit",
            "--bin",
            "kandelo-syscall-submit",
            "--target",
            "wasm32-unknown-unknown",
            "-Zbuild-std=core",
            "--target-dir",
        ])
        .arg(&target_dir)
        // The outer build's flags are the kernel's; replace them entirely.
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"));
    for variable in [
        "RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET",
    ] {
        command.env_remove(variable);
    }
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("run cargo for the syscall submit module: {error}"));
    assert!(status.success(), "building the syscall submit module failed: {status}");

    let built = target_dir.join("wasm32-unknown-unknown/release/kandelo-syscall-submit.wasm");
    let bytes = std::fs::read(&built)
        .unwrap_or_else(|error| panic!("read {}: {error}", built.display()));
    if let Err(error) = check(&bytes) {
        panic!("{}: not a valid syscall submit module: {error}", built.display());
    }
    let embedded = out_dir.join("kandelo_syscall_submit32.wasm");
    std::fs::write(&embedded, &bytes)
        .unwrap_or_else(|error| panic!("write {}: {error}", embedded.display()));
    embedded
}

fn check(bytes: &[u8]) -> Result<(), String> {
    let mut types: Vec<FuncType> = Vec::new();
    let mut functions: Vec<u32> = Vec::new();
    let mut imports: Vec<(String, String, u32)> = Vec::new();
    let mut exports: Vec<(String, u32)> = Vec::new();
    let mut memory_ok = false;
    let mut global_values: Vec<Option<i32>> = Vec::new();
    let mut data_end: Option<u32> = None;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(|error| error.to_string())? {
            Payload::Version { encoding, .. } if encoding != wasmparser::Encoding::Module => {
                return Err("expected a core WebAssembly module".into());
            }
            Payload::TypeSection(section) => {
                for group in section {
                    for subtype in group.map_err(|error| error.to_string())?.types() {
                        let CompositeInnerType::Func(function) = &subtype.composite_type.inner
                        else {
                            return Err("non-function type".into());
                        };
                        types.push(function.clone());
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.map_err(|error| error.to_string())?;
                    match import.ty {
                        TypeRef::Func(index) => {
                            functions.push(index);
                            imports.push((import.module.into(), import.name.into(), index));
                        }
                        TypeRef::Memory(memory) => {
                            if import.module != contract::MEMORY_MODULE
                                || import.name != contract::MEMORY_NAME
                            {
                                return Err(format!(
                                    "memory import {}.{}, expected {}.{}",
                                    import.module,
                                    import.name,
                                    contract::MEMORY_MODULE,
                                    contract::MEMORY_NAME
                                ));
                            }
                            if !memory.shared || memory.memory64 || memory.page_size_log2.is_some()
                            {
                                return Err("memory import must be shared wasm32 memory".into());
                            }
                            if memory.initial > 1 || memory.maximum != Some(WASM32_MAX_PAGES) {
                                return Err(format!(
                                    "memory import limits {}..{:?}; expected at most one page \
                                     minimum and a {WASM32_MAX_PAGES}-page maximum, so any \
                                     program memory satisfies them",
                                    memory.initial, memory.maximum
                                ));
                            }
                            memory_ok = true;
                        }
                        other => return Err(format!("unexpected import kind {other:?}")),
                    }
                }
            }
            Payload::FunctionSection(section) => {
                for index in section {
                    functions.push(index.map_err(|error| error.to_string())?);
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    let export = export.map_err(|error| error.to_string())?;
                    if export.kind == ExternalKind::Global
                        && LINKER_CONSTANTS.contains(&export.name)
                    {
                        if export.name == "__data_end" {
                            data_end = Some(export.index);
                        }
                        continue;
                    }
                    if export.kind != ExternalKind::Func {
                        return Err(format!("export {} is not a function", export.name));
                    }
                    exports.push((export.name.into(), export.index));
                }
            }
            Payload::GlobalSection(section) => {
                for global in section {
                    let global = global.map_err(|error| error.to_string())?;
                    let mut init = global.init_expr.get_operators_reader();
                    global_values.push(match init.read().map_err(|error| error.to_string())? {
                        Operator::I32Const { value } => Some(value),
                        _ => None,
                    });
                }
            }
            Payload::CodeSectionEntry(body) => {
                let mut operators = body
                    .get_operators_reader()
                    .map_err(|error| error.to_string())?;
                while !operators.eof() {
                    match operators.read().map_err(|error| error.to_string())? {
                        Operator::GlobalGet { .. } | Operator::GlobalSet { .. } => {
                            return Err("code uses a global (a stack pointer or TLS base), \
                                        which would place state in the program's memory"
                                .into());
                        }
                        _ => {}
                    }
                }
            }
            Payload::DataSection(_) | Payload::DataCountSection { .. } => {
                return Err("data segments would write into the program's memory".into());
            }
            Payload::StartSection { .. } => return Err("start function".into()),
            Payload::TableSection(section) if section.count() > 0 => {
                return Err("tables".into());
            }
            Payload::ElementSection(section) if section.count() > 0 => {
                return Err("element segments".into());
            }
            _ => {}
        }
    }
    if !memory_ok {
        return Err("no memory import".into());
    }
    match data_end.and_then(|index| global_values.get(index as usize).copied().flatten()) {
        Some(0) => {}
        Some(end) => {
            return Err(format!(
                "__data_end is {end}: the module reserves bytes of the program's memory \
                 for a static"
            ));
        }
        None => return Err("no constant __data_end export to show the module has no statics".into()),
    }

    let signature = |type_index: u32| -> Result<&FuncType, String> {
        types
            .get(type_index as usize)
            .ok_or_else(|| format!("type index {type_index} out of range"))
    };
    let expect = |actual: &FuncType, params: &[ValType], results: &[ValType], what: &str| {
        if actual.params() == params && actual.results() == results {
            Ok(())
        } else {
            Err(format!("{what} has signature {actual}, expected {params:?} -> {results:?}"))
        }
    };

    let mut expected_imports = vec![
        (contract::HOST_HEAP_SAFEPOINT, &[][..], &[ValType::I64][..]),
        (contract::HOST_DIRECT, &[ValType::I64][..], &[ValType::I32][..]),
    ];
    for (module, name, type_index) in &imports {
        if module != contract::HOST_MODULE {
            return Err(format!("import {module}.{name}: unexpected module"));
        }
        let Some(position) = expected_imports.iter().position(|(n, _, _)| n == name) else {
            return Err(format!("import {module}.{name}: unexpected function"));
        };
        let (_, params, results) = expected_imports.remove(position);
        expect(signature(*type_index)?, params, results, &format!("import {module}.{name}"))?;
    }
    if let Some((name, _, _)) = expected_imports.first() {
        return Err(format!("missing import {}.{name}", contract::HOST_MODULE));
    }

    let submit = [ValType::I32, ValType::I32, ValType::I32];
    let mut expected_exports: Vec<&str> = contract::EXPORTS.to_vec();
    for (name, function_index) in &exports {
        let Some(position) = expected_exports.iter().position(|n| n == name) else {
            return Err(format!("unexpected export {name}"));
        };
        expected_exports.remove(position);
        let type_index = *functions
            .get(*function_index as usize)
            .ok_or_else(|| format!("export {name}: function index out of range"))?;
        expect(signature(type_index)?, &submit, &[ValType::I32], &format!("export {name}"))?;
    }
    if let Some(name) = expected_exports.first() {
        return Err(format!("missing export {name}"));
    }
    Ok(())
}
