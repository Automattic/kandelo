//! Build a wasm32 module that runs on a private memory of its own, check it,
//! and hand its path to the kernel, which embeds it. The kernel carries four:
//! the fork resume generator (`crates/fork-resume`, binary
//! `fork-resume-module`; `kernel_fork_resume_module32_*`), the retirement
//! checks rewriter (`crates/retirement-checks`, binary
//! `retirement-checks-module`; `kernel_retirement_checks_module32_*`), the
//! network gateway (`crates/kandelo-net`, binary `kandelo-net-module`;
//! `kernel_net_gateway_module32_*`) and the reader of Wasm files
//! (`crates/wasm-reader`, binary `wasm-reader-module`;
//! `kernel_wasm_reader_module32_*`).
//!
//! WHY THE KERNEL CARRIES THEM: the generator reads the resume maps that this
//! tree's fork instrumenter writes and emits modules that this tree's hosts
//! link, the rewriter's checks read the word this tree's hosts write, the
//! gateway calls the imports this tree's hosts give it, and the reader judges
//! programs as this kernel does, so each must match them. Every host that has a kernel then has the right
//! module with no separate artifact to resolve, stage or package, as for the
//! syscall submit module (build/program_module.rs).
//!
//! Unlike the submit module these run on a private memory of their own, so
//! they may keep statics and data there, and the linker's start function may
//! initialize them. The check holds each to the contract the hosts rely on:
//! one imported non-shared wasm32 memory with the declared limits, the
//! declared function imports, no other imports, and exactly the declared
//! exports.
use std::path::{Path, PathBuf};
use std::process::Command;
use wasm_posix_shared::{abi, net_gateway as gateway, retirement::module as rewriter, wasm_reader as reader};
use wasmparser::{CompositeInnerType, ExternalKind, FuncType, Parser, Payload, TypeRef, ValType};

/// A module to build, and its declared interface. All functions take and
/// return i32, and every import comes from `import_module`.
pub struct Module {
    /// The crate, in `crates/`; its binary is `<package>-module`.
    pub package: &'static str,
    /// What to watch besides the crate and Cargo.lock.
    pub inputs: &'static [&'static str],
    /// rustc's `opt-level`.
    pub optimize: &'static str,
    pub import_module: &'static str,
    pub memory: &'static str,
    pub pages: (u64, u64),
    /// Each function import and its parameter count; each returns one i32.
    pub functions: &'static [(&'static str, usize)],
    /// Each export with its parameter and result counts.
    pub exports: &'static [(&'static str, usize, usize)],
}

pub const FORK_RESUME: Module = Module {
    package: "fork-resume",
    inputs: &["crates/program-abi/src"],
    // A computer's first fork waits for engines to compile this module as
    // well as for it to run. "s" resumes that fork as fast as 3 on Node,
    // Chromium, Firefox and WebKit and is 218 KB smaller; "z" is slower.
    optimize: "s",
    import_module: abi::KANDELO_FORK_RESUME_MODULE_MEMORY_MODULE,
    memory: abi::KANDELO_FORK_RESUME_MODULE_MEMORY_NAME,
    pages: (abi::KANDELO_FORK_RESUME_MODULE_INITIAL_PAGES, abi::KANDELO_FORK_RESUME_MODULE_MAX_PAGES),
    functions: &[(abi::KANDELO_FORK_RESUME_MODULE_IMPORT_READ, 4)],
    exports: &abi::KANDELO_FORK_RESUME_MODULE_EXPORTS,
};

/// [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] `FORK_RESUME` still
/// needs the rest of this file without it.
pub const RETIREMENT_CHECKS: Module = Module {
    package: "retirement-checks",
    inputs: &["crates/program-abi/src", "crates/shared/src"],
    optimize: "3",
    import_module: rewriter::IMPORT_MODULE,
    memory: rewriter::IMPORT_MEMORY,
    pages: (rewriter::INITIAL_PAGES, rewriter::MAX_PAGES),
    functions: &[(rewriter::IMPORT_READ, 3), (rewriter::IMPORT_WRITE, 2)],
    exports: &rewriter::EXPORTS,
};

pub const NET_GATEWAY: Module = Module {
    package: "kandelo-net",
    inputs: &["crates/program-abi/src", "crates/shared/src"],
    optimize: "s",
    import_module: gateway::IMPORT_MODULE,
    memory: gateway::IMPORT_MEMORY,
    pages: (gateway::INITIAL_PAGES, gateway::MAX_PAGES),
    functions: &gateway::IMPORTS,
    exports: &gateway::EXPORTS,
};

pub const WASM_READER: Module = Module {
    package: "wasm-reader",
    inputs: &["crates/wasm-artifact", "crates/wasm-debug-info", "crates/program-abi/src", "crates/shared/src"],
    optimize: "s",
    import_module: reader::IMPORT_MODULE,
    memory: reader::IMPORT_MEMORY,
    pages: (reader::INITIAL_PAGES, reader::MAX_PAGES),
    functions: &[(reader::IMPORT_READ, 3)],
    exports: &reader::EXPORTS,
};

pub fn build(workspace: &Path, out_dir: &Path, module: &Module) -> PathBuf {
    let package = module.package;
    let source = format!("crates/{package}");
    for input in [source.as_str(), "Cargo.lock"].iter().chain(module.inputs) {
        println!("cargo:rerun-if-changed={}", workspace.join(input).display());
    }
    let target_dir = out_dir.join(format!("{package}-target"));
    let binary = format!("{package}-module");
    let page = 65536;
    let mut flags: Vec<String> = [
        "-Ctarget-feature=+bulk-memory",
        "-Zunstable-options",
        "-Cpanic=immediate-abort",
        "-Clink-arg=--no-entry",
        "-Clink-arg=--import-memory",
    ]
    .iter()
    .map(|flag| flag.to_string())
    .collect();
    flags.push(format!("-Copt-level={}", module.optimize));
    flags.push(format!("-Clink-arg=--initial-memory={}", module.pages.0 * page));
    flags.push(format!("-Clink-arg=--max-memory={}", module.pages.1 * page));
    for (name, _, _) in module.exports {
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
            package,
            "--bin",
            &binary,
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
        .unwrap_or_else(|error| panic!("run cargo for the {package} module: {error}"));
    assert!(
        status.success(),
        "building the {package} module failed: {status}"
    );

    let built = target_dir.join(format!("wasm32-unknown-unknown/release/{binary}.wasm"));
    let bytes =
        std::fs::read(&built).unwrap_or_else(|error| panic!("read {}: {error}", built.display()));
    if let Err(error) = check(&bytes, module) {
        panic!(
            "{}: not a valid {package} module: {error}",
            built.display()
        );
    }
    let embedded = out_dir.join(format!("{binary}32.wasm"));
    std::fs::write(&embedded, &bytes)
        .unwrap_or_else(|error| panic!("write {}: {error}", embedded.display()));
    embedded
}

fn check(bytes: &[u8], module: &Module) -> Result<(), String> {
    let mut types: Vec<FuncType> = Vec::new();
    let mut functions: Vec<u32> = Vec::new();
    let mut exports: Vec<(String, u32)> = Vec::new();
    let mut memory_ok = false;
    let mut missing: Vec<(&str, usize)> = module.functions.to_vec();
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
                        let declared = missing.iter().position(|&(name, params)| {
                            name == import.name
                                && import.module == module.import_module
                                && signature.params() == vec![ValType::I32; params]
                                && signature.results() == [ValType::I32]
                        });
                        let Some(declared) = declared else {
                            return Err(format!(
                                "unexpected function import {}.{}",
                                import.module, import.name
                            ));
                        };
                        missing.remove(declared);
                        // Imported functions come first in the index space.
                        functions.push(ty);
                        continue;
                    }
                    let TypeRef::Memory(memory) = import.ty else {
                        return Err(format!(
                            "import {}.{}: the module may import only its memory and functions",
                            import.module, import.name
                        ));
                    };
                    if import.module != module.import_module
                        || import.name != module.memory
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
                    if memory.initial != module.pages.0
                        || memory.maximum != Some(module.pages.1)
                    {
                        return Err(format!(
                            "memory import limits {}..{:?}, expected {}..{}",
                            memory.initial,
                            memory.maximum,
                            module.pages.0,
                            module.pages.1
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
    if let Some((name, _)) = missing.first() {
        return Err(format!("missing import {name}"));
    }
    let mut expected: Vec<(&str, usize, usize)> = module.exports.to_vec();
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
