//! Build the wasm32 fork resume generator (`crates/fork-resume`, binary
//! `fork-resume-module`), check it, and hand its path to the kernel, which
//! embeds it (`kernel_fork_resume_module32_*`).
//!
//! WHY THE KERNEL CARRIES IT: the generator reads the resume maps that this
//! tree's fork instrumenter writes and emits modules that this tree's hosts
//! link, so it must match them. Every host that has a kernel then has the
//! right generator with no separate artifact to resolve, stage or package,
//! as for the syscall submit module (build/syscall_submit.rs).
//!
//! Unlike the submit module the generator runs on a private memory of its
//! own, so it may keep statics and data there, and the linker's start
//! function may initialize them. The check holds it to the
//! contract the hosts rely on: one imported non-shared wasm32 memory with
//! the declared limits, the program reader import, no other imports, and
//! exactly the declared exports.
use std::path::{Path, PathBuf};
use std::process::Command;
use wasm_posix_shared::abi;
use wasmparser::{CompositeInnerType, ExternalKind, FuncType, Parser, Payload, TypeRef, ValType};

const LINKER_CONSTANTS: [&str; 2] = ["__heap_base", "__data_end"];

pub fn build(workspace: &Path, out_dir: &Path) -> PathBuf {
    for input in ["crates/fork-resume", "crates/program-abi/src", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", workspace.join(input).display());
    }
    let target_dir = out_dir.join("fork-resume-target");
    let page = 65536;
    let mut flags: Vec<String> = [
        "-Ctarget-feature=+bulk-memory",
        "-Zunstable-options",
        "-Cpanic=immediate-abort",
        // A machine's first fork waits for engines to compile this module as
        // well as for it to run. "s" resumes that fork as fast as 3 on Node,
        // Chromium, Firefox and WebKit and is 218 KB smaller; "z" is slower.
        "-Copt-level=s",
        "-Clink-arg=--no-entry",
        "-Clink-arg=--import-memory",
    ]
    .iter()
    .map(|flag| flag.to_string())
    .collect();
    flags.push(format!(
        "-Clink-arg=--initial-memory={}",
        abi::WPK_FORK_RESUME_MODULE_INITIAL_PAGES * page
    ));
    flags.push(format!(
        "-Clink-arg=--max-memory={}",
        abi::WPK_FORK_RESUME_MODULE_MAX_PAGES * page
    ));
    for (name, _, _) in abi::WPK_FORK_RESUME_MODULE_EXPORTS {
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
            "fork-resume",
            "--bin",
            "fork-resume-module",
            "--features",
            "standalone",
            "--target",
            "wasm32-unknown-unknown",
            "-Zbuild-std=core,alloc",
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
        .unwrap_or_else(|error| panic!("run cargo for the fork resume module: {error}"));
    assert!(
        status.success(),
        "building the fork resume module failed: {status}"
    );

    let built = target_dir.join("wasm32-unknown-unknown/release/fork-resume-module.wasm");
    let bytes =
        std::fs::read(&built).unwrap_or_else(|error| panic!("read {}: {error}", built.display()));
    if let Err(error) = check(&bytes) {
        panic!(
            "{}: not a valid fork resume module: {error}",
            built.display()
        );
    }
    let embedded = out_dir.join("kandelo_fork_resume32.wasm");
    std::fs::write(&embedded, &bytes)
        .unwrap_or_else(|error| panic!("write {}: {error}", embedded.display()));
    embedded
}

fn check(bytes: &[u8]) -> Result<(), String> {
    let mut types: Vec<FuncType> = Vec::new();
    let mut functions: Vec<u32> = Vec::new();
    let mut exports: Vec<(String, u32)> = Vec::new();
    let mut memory_ok = false;
    let mut read_ok = false;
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
                    if let TypeRef::Func(ty) = import.ty {
                        let signature = types
                            .get(ty as usize)
                            .ok_or_else(|| format!("import {}: bad type", import.name))?;
                        if import.module != abi::WPK_FORK_RESUME_MODULE_MEMORY_MODULE
                            || import.name != abi::WPK_FORK_RESUME_MODULE_IMPORT_READ
                            || read_ok
                            || signature.params() != [ValType::I32; 4]
                            || signature.results() != [ValType::I32]
                        {
                            return Err(format!(
                                "unexpected function import {}.{}",
                                import.module, import.name
                            ));
                        }
                        // Imported functions come first in the index space.
                        functions.push(ty);
                        read_ok = true;
                        continue;
                    }
                    let TypeRef::Memory(memory) = import.ty else {
                        return Err(format!(
                            "import {}.{}: the module may import only its memory and reader",
                            import.module, import.name
                        ));
                    };
                    if import.module != abi::WPK_FORK_RESUME_MODULE_MEMORY_MODULE
                        || import.name != abi::WPK_FORK_RESUME_MODULE_MEMORY_NAME
                        || memory_ok
                    {
                        return Err(format!(
                            "unexpected memory import {}.{}",
                            import.module, import.name
                        ));
                    }
                    if memory.shared || memory.memory64 || memory.page_size_log2.is_some() {
                        return Err("the memory import must be private wasm32 memory".into());
                    }
                    if memory.initial != abi::WPK_FORK_RESUME_MODULE_INITIAL_PAGES
                        || memory.maximum != Some(abi::WPK_FORK_RESUME_MODULE_MAX_PAGES)
                    {
                        return Err(format!(
                            "memory import limits {}..{:?}, expected {}..{}",
                            memory.initial,
                            memory.maximum,
                            abi::WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
                            abi::WPK_FORK_RESUME_MODULE_MAX_PAGES
                        ));
                    }
                    memory_ok = true;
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
                        continue;
                    }
                    if export.kind != ExternalKind::Func {
                        return Err(format!("export {} is not a function", export.name));
                    }
                    exports.push((export.name.into(), export.index));
                }
            }
            _ => {}
        }
    }
    if !memory_ok {
        return Err("no memory import".into());
    }
    if !read_ok {
        return Err("no program reader import".into());
    }
    let mut expected: Vec<(&str, usize, usize)> = abi::WPK_FORK_RESUME_MODULE_EXPORTS.to_vec();
    for (name, function_index) in &exports {
        let Some(position) = expected.iter().position(|(n, _, _)| n == name) else {
            return Err(format!("unexpected export {name}"));
        };
        let (_, params, results) = expected.remove(position);
        let ty = functions
            .get(*function_index as usize)
            .and_then(|&ty| types.get(ty as usize))
            .ok_or_else(|| format!("export {name}: function index out of range"))?;
        let all_i32 = |list: &[ValType]| list.iter().all(|&ty| ty == ValType::I32);
        if ty.params().len() != params
            || ty.results().len() != results
            || !all_i32(ty.params())
            || !all_i32(ty.results())
        {
            return Err(format!("export {name} has signature {ty}"));
        }
    }
    if let Some((name, _, _)) = expected.first() {
        return Err(format!("missing export {name}"));
    }
    Ok(())
}
