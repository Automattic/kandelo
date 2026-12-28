//! Build the modules that run beside a program, on the program's own memory:
//! the syscall submit module (`crates/syscall-submit`) for memory32 and
//! memory64 programs, and the functions of WASI (`crates/wasi`), whose
//! programs are all memory32. Check each, and hand its path to the kernel,
//! which embeds it (`kernel_syscall_submit_module32_*`, `_module64_*` and
//! `kernel_wasi_module32_*`).
//!
//! WHY THE KERNEL CARRIES THEM: they are the kernel's transport and a client of
//! its system calls. They read the channel layout, so they must match the
//! kernel they talk to, and every host that has a kernel then has the right
//! module with no separate artifact to resolve, stage or package.
//!
//! WHY A NESTED CARGO BUILD: each is a different program from the kernel
//! (its own link flags: it imports a program's memory instead of the kernel's
//! and exports none), and Cargo cannot give one crate's link different flags
//! from another's in one build. The nested build uses its own target
//! directory under `OUT_DIR`, so it never waits on the outer build's lock.
//!
//! The check refuses a module that would put its own state in the program's
//! memory: a static of any kind (the linker's `__data_end` must be 0; on
//! shared memory a static also brings a `__wasm_init_memory` start
//! function), data or element segments (written at instantiation), a start
//! function, tables, or any instruction that reads or writes the stack
//! pointer. The linker still defines an unused `__stack_pointer`; the build
//! exports it, and the immutable `__data_end`, for this check alone. A module
//! may keep a number in a Wasm global of its own. Its imports must be exactly
//! the declared ones, and the memory import must accept every program memory
//! of its width.
use std::path::{Path, PathBuf};
use std::process::Command;
use wasm_posix_shared::{syscall_submit as submit, wasi};
use wasmparser::{
    CompositeInnerType, ExternalKind, FuncType, Operator, Parser, Payload, TypeRef, ValType,
};
use ValType::{I32, I64};

/// A module to build, and its declared interface.
pub struct Module {
    /// The crate, in `crates/`; its package and binary are `kandelo-<name>`.
    pub name: &'static str,
    /// rustc's `opt-level`.
    pub optimize: &'static str,
    /// Its immutable `i32` globals.
    globals: &'static [(&'static str, &'static str)],
    functions: &'static [Function],
    /// Its exports, all with one type: the address of a channel and two `i32`
    /// to an `i32`. `None` for a module whose exports only its programs know.
    submits: Option<&'static [&'static str]>,
}

/// The module and name of an import, its parameters and its results.
type Function = (&'static str, &'static str, &'static [ValType], &'static [ValType]);

pub const SYSCALL_SUBMIT: Module = Module {
    name: "syscall-submit",
    optimize: "3",
    globals: &[],
    functions: &[
        (submit::HOST_MODULE, submit::HOST_HEAP_SAFEPOINT, &[], &[I64]),
        (submit::HOST_MODULE, submit::HOST_DIRECT, &[I64], &[I32]),
    ],
    submits: Some(&submit::EXPORTS),
};

/// The engine of a program checks the types of its exports against the
/// program's imports.
pub const WASI: Module = Module {
    name: "wasi",
    // "s" calls small functions that return a pair, which needs a stack.
    optimize: "3",
    globals: &[(wasi::HOST_MODULE, wasi::HOST_CHANNEL)],
    functions: &[
        (wasi::HOST_MODULE, wasi::HOST_SUBMIT, &[I32, I32, I32], &[I32]),
        ("kernel", "kernel_exit", &[I32], &[]),
        ("kernel", "kernel_get_argc", &[], &[I32]),
        ("kernel", "kernel_argv_read", &[I32, I32, I32], &[I32]),
        ("kernel", "kernel_environ_count", &[], &[I32]),
        ("kernel", "kernel_environ_get", &[I32, I32, I32], &[I32]),
    ],
    submits: None,
};

/// The program memory width a module serves.
#[derive(Clone, Copy)]
pub enum Width {
    Memory32,
    Memory64,
}

impl Width {
    fn target(self) -> &'static str {
        match self {
            Width::Memory32 => "wasm32-unknown-unknown",
            Width::Memory64 => "wasm64-unknown-unknown",
        }
    }

    /// The memory import's maximum, in 64 KiB pages: the largest memory a
    /// program of this width can have, so every program memory satisfies the
    /// import. memory32 addresses 4 GiB. For memory64, 262144 pages (16 GiB)
    /// is the JavaScript API's limit for a 64-bit memory, which Chromium,
    /// Firefox and WebKit apply, so no host memory exceeds it.
    fn max_pages(self) -> u64 {
        match self {
            Width::Memory32 => 65536,
            Width::Memory64 => 262144,
        }
    }

    fn pointer(self) -> ValType {
        match self {
            Width::Memory32 => I32,
            Width::Memory64 => I64,
        }
    }

    fn bits(self) -> u32 {
        match self {
            Width::Memory32 => 32,
            Width::Memory64 => 64,
        }
    }
}

/// The module's link: programs' memory model (shared, atomics) on an imported
/// memory of any size, with no stack of its own. `build` adds the maximum.
/// A jump table can be a static.
const RUSTFLAGS: &[&str] = &[
    "-Ctarget-feature=+atomics,+bulk-memory,+mutable-globals",
    "-Zunstable-options",
    "-Cpanic=immediate-abort",
    "-Cjump-tables=no",
    "-Clink-arg=--no-entry",
    "-Clink-arg=--import-memory",
    "-Clink-arg=--shared-memory",
    "-Clink-arg=-zstack-size=0",
    "-Clink-arg=--initial-memory=65536",
    // Read by `check`: the end of the module's statics, which must be 0.
    "-Clink-arg=--export=__data_end",
    // Every function it exports, and the unused stack pointer, for `check`.
    "-Clink-arg=--export-dynamic",
];

pub fn build(workspace: &Path, out_dir: &Path, module: &Module, width: Width) -> PathBuf {
    let name = module.name;
    let package = format!("kandelo-{name}");
    let source = format!("crates/{name}");
    for input in [source.as_str(), "crates/program-abi/src", "crates/shared/src", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", workspace.join(input).display());
    }
    let target_dir = out_dir.join(format!("{name}-target"));
    let mut flags: Vec<String> = RUSTFLAGS.iter().map(|flag| flag.to_string()).collect();
    flags.push(format!("-Clink-arg=--max-memory={}", width.max_pages() * 65536));
    flags.push(format!("-Copt-level={}", module.optimize));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(workspace)
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            &package,
            "--bin",
            &package,
            "--target",
            width.target(),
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
        .unwrap_or_else(|error| panic!("run cargo for the {name} module: {error}"));
    assert!(status.success(), "building the {name} module failed: {status}");

    let built = target_dir
        .join(width.target())
        .join(format!("release/{package}.wasm"));
    let bytes = std::fs::read(&built)
        .unwrap_or_else(|error| panic!("read {}: {error}", built.display()));
    if let Err(error) = check(&bytes, module, width) {
        panic!("{}: not a valid {name} module: {error}", built.display());
    }
    let embedded = out_dir.join(format!("{package}{}.wasm", width.bits()));
    std::fs::write(&embedded, &bytes)
        .unwrap_or_else(|error| panic!("write {}: {error}", embedded.display()));
    embedded
}

fn check(bytes: &[u8], module: &Module, width: Width) -> Result<(), String> {
    let memory64 = matches!(width, Width::Memory64);
    let max_pages = width.max_pages();
    let mut types: Vec<FuncType> = Vec::new();
    let mut functions: Vec<u32> = Vec::new();
    let mut imports: Vec<(String, String, u32)> = Vec::new();
    let mut exports: Vec<(String, u32)> = Vec::new();
    let mut memory_ok = false;
    let mut global_values: Vec<Option<i64>> = Vec::new();
    let (mut data_end, mut stack_pointer) = (None, None);
    let mut expected_globals = module.globals.to_vec();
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
                            if import.module != submit::MEMORY_MODULE
                                || import.name != submit::MEMORY_NAME
                            {
                                return Err(format!(
                                    "memory import {}.{}, expected {}.{}",
                                    import.module,
                                    import.name,
                                    submit::MEMORY_MODULE,
                                    submit::MEMORY_NAME
                                ));
                            }
                            if !memory.shared
                                || memory.memory64 != memory64
                                || memory.page_size_log2.is_some()
                            {
                                return Err(format!(
                                    "memory import must be shared {} memory",
                                    width.target()
                                ));
                            }
                            if memory.initial > 1 || memory.maximum != Some(max_pages) {
                                return Err(format!(
                                    "memory import limits {}..{:?}; expected at most one page \
                                     minimum and a {max_pages}-page maximum, so any \
                                     program memory satisfies them",
                                    memory.initial, memory.maximum
                                ));
                            }
                            memory_ok = true;
                        }
                        TypeRef::Global(ty) if ty.content_type == I32 && !ty.mutable && !ty.shared => {
                            let position = expected_globals
                                .iter()
                                .position(|&global| global == (import.module, import.name))
                                .ok_or_else(|| {
                                    format!("unexpected global {}.{}", import.module, import.name)
                                })?;
                            expected_globals.remove(position);
                            // Imported globals come first in the index space.
                            global_values.push(None);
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
                    match (export.kind, export.name) {
                        (ExternalKind::Global, "__data_end") => {
                            data_end = Some(export.index);
                            continue;
                        }
                        (ExternalKind::Global, "__stack_pointer") => {
                            stack_pointer = Some(export.index);
                            continue;
                        }
                        _ => {}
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
                        Operator::I32Const { value } => Some(i64::from(value)),
                        Operator::I64Const { value } => Some(value),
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
                        Operator::GlobalGet { global_index } | Operator::GlobalSet { global_index }
                            if Some(global_index) == stack_pointer =>
                        {
                            return Err("code uses a stack, which would lie in the program's memory"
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
    if stack_pointer.is_none() {
        return Err("no __stack_pointer export to show that the module has no stack".into());
    }
    if let Some((module, name)) = expected_globals.first() {
        return Err(format!("missing import {module}.{name}"));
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

    let mut expected_imports = module.functions.to_vec();
    for (from, name, type_index) in &imports {
        let what = format!("import {from}.{name}");
        let position = expected_imports.iter().position(|(m, n, ..)| m == from && n == name);
        let position = position.ok_or_else(|| format!("unexpected {what}"))?;
        let (_, _, params, results) = expected_imports.remove(position);
        expect(signature(*type_index)?, params, results, &what)?;
    }
    if let Some((from, name, ..)) = expected_imports.first() {
        return Err(format!("missing import {from}.{name}"));
    }

    let Some(submits) = module.submits else { return Ok(()) };
    let submit = [width.pointer(), I32, I32];
    let mut expected_exports: Vec<&str> = submits.to_vec();
    for (name, function_index) in &exports {
        let Some(position) = expected_exports.iter().position(|n| n == name) else {
            return Err(format!("unexpected export {name}"));
        };
        expected_exports.remove(position);
        let type_index = *functions
            .get(*function_index as usize)
            .ok_or_else(|| format!("export {name}: function index out of range"))?;
        expect(signature(type_index)?, &submit, &[I32], &format!("export {name}"))?;
    }
    if let Some(name) = expected_exports.first() {
        return Err(format!("missing export {name}"));
    }
    Ok(())
}
