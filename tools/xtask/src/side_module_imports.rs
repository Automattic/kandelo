//! The symbols a side module needs from the program that loads it.
//!
//! A Kandelo side module carries no libc: every function it imports from
//! `env`, libc's included, and every address it takes of a symbol it does not
//! define (`GOT.func`, `GOT.mem`), resolves against the exports of the
//! program that `dlopen`s it (host/src/dylink.ts). A static program links only
//! the libc members it references, so a program loads a library only if it
//! was linked with `-Wl,-u,<f> -Wl,--export=<f>` for each such symbol.
//!
//! This module derives that list from the built module, so it is never
//! written by hand and cannot drift from the bytes `dlopen` reads:
//!
//! - `xtask side-module-imports <module> -o <list>` writes it. A library
//!   that ships a side module in `[[side_modules]]` installs it at
//!   `pkg_manifest::side_module_imports_path` (`lib/libfoo.so` ->
//!   `lib/libfoo-imports.txt`), one symbol per line in byte order.
//! - The resolver refuses an installed list that differs from the module
//!   (`build_deps::runtime_side_modules::validate_library`), hands a
//!   package whose dependency closure loads the library the union of the
//!   lists (`WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS`), and fails a program
//!   that can `dlopen` but does not export them (`missing_exports`).
//!
//! Which imports a program provides is the loader's binding rule,
//! `loader_v1::program_binding` (crates/program-abi), which the host's
//! INSPECT reads too: `env` functions except the activation's (`env.fork`
//! and `__wpk_fork_*` of an instrumented module), every `GOT.func`, and
//! every `GOT.mem` except the module's own `__dso_handle`. `env` globals,
//! tables, tags and memory are the loader's own (`__memory_base`,
//! `__stack_pointer`, ...), and a symbol the module exports itself resolves
//! to the module. The SDK's shadow-stack guard imports
//! (`loader_v1::PROGRAM_EXPORTS`) are no binding rows (the loader takes
//! them from the program's exports), but the program must still export
//! them, so they are on the list too. WHY one rule: this list once kept `GOT.mem __dso_handle`,
//! which every C++ side module imports and the loader never binds, so the
//! check would have failed every correct program that loads one.
use std::collections::BTreeSet;
use wasm_posix_shared::program_extensions::loader_v1;
use std::path::Path;
use wasmparser::{Parser, Payload, TypeRef};

/// What a program must export for `bytes` (a side module) to load.
pub(crate) fn program_symbols(bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut needed = BTreeSet::new();
    let mut exported = BTreeSet::new();
    let mut side_module = false;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(|error| error.to_string())? {
            Payload::Version { encoding, .. } if encoding != wasmparser::Encoding::Module => {
                return Err("expected a core WebAssembly module".into());
            }
            Payload::CustomSection(section) if section.name() == "dylink.0" => side_module = true,
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.map_err(|error| error.to_string())?;
                    let function = matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_));
                    let global = matches!(import.ty, TypeRef::Global(_));
                    if loader_v1::program_binding(import.module, import.name, function, global).is_some()
                        || (import.module == "env" && loader_v1::PROGRAM_EXPORTS.contains(&import.name))
                    {
                        needed.insert(import.name.to_string());
                    }
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    exported.insert(export.map_err(|error| error.to_string())?.name.to_string());
                }
            }
            _ => {}
        }
    }
    if !side_module {
        return Err("not a side module (no dylink.0 section)".into());
    }
    Ok(needed.difference(&exported).cloned().collect())
}

/// The list file's text: one symbol per line, in byte order.
pub(crate) fn render(symbols: &[String]) -> String {
    symbols.iter().map(|symbol| format!("{symbol}\n")).collect()
}

/// Parse a list file, refusing anything `render` would not produce.
pub(crate) fn parse(text: &str) -> Result<Vec<String>, String> {
    let symbols: Vec<String> = text.lines().map(str::to_owned).collect();
    if render(&symbols) != text
        || symbols.windows(2).any(|pair| pair[0] >= pair[1])
        || symbols.iter().any(|symbol| {
            symbol.is_empty() || symbol.bytes().any(|byte| byte.is_ascii_whitespace() || byte == b',')
        })
    {
        return Err("not a sorted list of symbols, one per line".into());
    }
    Ok(symbols)
}

/// The symbols of `needed` that a program (`program`, a linked executable)
/// does not export, in byte order.
pub(crate) fn missing_exports(program: &[u8], needed: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let mut exported = BTreeSet::new();
    for payload in Parser::new(0).parse_all(program) {
        if let Payload::ExportSection(section) = payload.map_err(|error| error.to_string())? {
            for export in section {
                exported.insert(export.map_err(|error| error.to_string())?.name.to_string());
            }
        }
    }
    Ok(needed.difference(&exported).cloned().collect())
}

/// Whether `program` can load side modules: it imports the dynamic loader
/// the SDK links into a program that calls `dlopen` (libc/glue/dlopen.c).
/// Current SDK links import the process-owned loader's mapping transport
/// (`kandelo.loader.v1`); an ABI 56 program built before it imports the
/// host loader's `env.__wasm_dlopen*` functions. WHY both: the check must
/// not go quiet when the loader's import changes. It did once: written
/// against `env.__wasm_dlopen` alone, it passed every program after the
/// process-owned loader replaced that import (slice 7 round 8).
pub(crate) fn loads_side_modules(program: &[u8]) -> Result<bool, String> {
    use wasm_posix_shared::program_extensions::{loader_v1, ABI56_LOADER_IMPORTS};
    for payload in Parser::new(0).parse_all(program) {
        if let Payload::ImportSection(section) = payload.map_err(|error| error.to_string())? {
            for import in section.into_imports() {
                let import = import.map_err(|error| error.to_string())?;
                if (import.module == loader_v1::MODULE && import.name == loader_v1::IMPORT)
                    || (import.module == "env" && ABI56_LOADER_IMPORTS.contains(&import.name))
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// `xtask side-module-imports <module> -o <list>`
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [module, flag, output] = args else {
        return Err("usage: xtask side-module-imports <side-module> -o <list>".into());
    };
    if flag != "-o" {
        return Err("usage: xtask side-module-imports <side-module> -o <list>".into());
    }
    let bytes = std::fs::read(module).map_err(|error| format!("read {module}: {error}"))?;
    let symbols = program_symbols(&bytes).map_err(|error| format!("{module}: {error}"))?;
    std::fs::write(Path::new(output), render(&symbols))
        .map_err(|error| format!("write {output}: {error}"))?;
    println!("side-module-imports: {} symbols from {module}", symbols.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE_MODULE: &str = r#"(module
        (@custom "dylink.0" "")
        (import "env" "memory" (memory 1))
        (import "env" "__memory_base" (global i32))
        (import "env" "calloc" (func $calloc (param i32 i32) (result i32)))
        (import "env" "fork" (func (result i32)))
        (import "env" "__wpk_fork_frame_commit" (func))
        (import "env" "udev_new" (func))
        (import "GOT.mem" "stderr" (global (mut i32)))
        (import "GOT.mem" "__dso_handle" (global (mut i32)))
        (import "GOT.func" "free" (global (mut i32)))
        (func (export "udev_new_impl"))
        (export "udev_new" (func 3)))"#;

    #[test]
    fn a_side_module_needs_its_env_functions_and_got_symbols_but_not_the_loaders() {
        let bytes = wat::parse_str(SIDE_MODULE).unwrap();
        assert_eq!(program_symbols(&bytes).unwrap(), ["calloc", "free", "stderr"]);
        let program = wat::parse_str("(module)").unwrap();
        assert!(program_symbols(&program).unwrap_err().contains("not a side module"));
    }

    /// A C++ side module imports its own DSO handle (`GOT.mem
    /// __dso_handle`, named by `__cxa_atexit`), which the loader supplies.
    /// A program that loads it must pass the export check without
    /// exporting `__dso_handle`.
    #[test]
    fn a_cpp_side_modules_dso_handle_is_not_a_program_export() {
        let side_module = wat::parse_str(
            r#"(module
                (@custom "dylink.0" "")
                (import "env" "memory" (memory 1))
                (import "env" "__cxa_atexit" (func (param i32 i32 i32) (result i32)))
                (import "GOT.mem" "__dso_handle" (global (mut i32))))"#,
        )
        .unwrap();
        let needed: BTreeSet<String> = program_symbols(&side_module).unwrap().into_iter().collect();
        assert_eq!(needed, BTreeSet::from(["__cxa_atexit".to_string()]));
        let program = wat::parse_str(
            r#"(module (import "kandelo.loader.v1" "__kandelo_map_module_v1" (func))
                (func $f) (export "__cxa_atexit" (func $f)))"#,
        )
        .unwrap();
        assert!(loads_side_modules(&program).unwrap());
        assert!(missing_exports(&program, &needed).unwrap().is_empty());
    }

    /// The rule is the loader's: `fork` and `__wpk_fork_*` come from the
    /// activation, any other `env` function (a future `__wpk_` name
    /// included) from the program.
    #[test]
    fn the_binding_rule_is_the_loaders() {
        use loader_v1::{program_binding, BIND_DATA, BIND_DIRECT, BIND_FUNCTION_POINTER};
        assert_eq!(program_binding("env", "fork", true, false), None);
        assert_eq!(program_binding("env", "__wpk_fork_frame_commit", true, false), None);
        assert_eq!(program_binding("env", "__wpk_other", true, false), Some(BIND_DIRECT));
        assert_eq!(program_binding("env", "__memory_base", false, true), None);
        assert_eq!(program_binding("GOT.func", "free", false, true), Some(BIND_FUNCTION_POINTER));
        assert_eq!(program_binding("GOT.mem", "stderr", false, true), Some(BIND_DATA));
        assert_eq!(program_binding("GOT.mem", "__dso_handle", false, true), None);
        assert_eq!(program_binding("other", "f", true, false), None);
        assert_eq!(program_binding("env", "__kandelo_stack_overflow", true, false), None);
    }

    /// The SDK's shadow-stack guard adds exactly `PROGRAM_EXPORTS` to a
    /// side module that adjusts its stack, and a program must export each:
    /// the loader takes them from its exports, since its dynamic symbol
    /// index leaves `__kandelo_` names out. Before, the guard's trampoline
    /// was a binding row that never resolved, and every guarded side
    /// module failed to load ("unresolved side module binding:
    /// __kandelo_stack_overflow").
    #[test]
    fn a_guarded_side_module_needs_the_stack_guard_from_the_program() {
        let side_module = wat::parse_str(
            r#"(module
                (@custom "dylink.0" "")
                (import "env" "memory" (memory 1))
                (import "env" "__stack_pointer" (global (mut i32)))
                (import "env" "puts" (func $puts (param i32) (result i32)))
                (func (export "f") (local i32)
                    global.get 0
                    i32.const 16
                    i32.sub
                    global.set 0))"#,
        )
        .unwrap();
        let guarded = stack_check::guard_stack_pointer(&side_module, true).unwrap().unwrap();
        let mut added = Vec::new();
        for payload in Parser::new(0).parse_all(&guarded) {
            if let Payload::ImportSection(section) = payload.unwrap() {
                for import in section.into_imports() {
                    let import = import.unwrap();
                    if import.module == "env"
                        && !["memory", "__stack_pointer", "puts"].contains(&import.name)
                    {
                        added.push(import.name.to_string());
                    }
                }
            }
        }
        added.sort();
        assert_eq!(added, loader_v1::PROGRAM_EXPORTS);
        let mut expected: Vec<String> =
            loader_v1::PROGRAM_EXPORTS.iter().map(|name| name.to_string()).collect();
        expected.push("puts".into());
        expected.sort();
        assert_eq!(program_symbols(&guarded).unwrap(), expected);
    }

    #[test]
    fn the_list_round_trips_and_refuses_hand_edits() {
        let symbols = vec!["calloc".to_string(), "free".to_string()];
        assert_eq!(parse(&render(&symbols)).unwrap(), symbols);
        for bad in ["free\ncalloc\n", "calloc\ncalloc\n", "calloc", "calloc\n\n", "a b\n"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn a_program_is_checked_against_its_exports_only_when_it_can_load() {
        let program = wat::parse_str(
            r#"(module (import "env" "__wasm_dlopen" (func)) (func $f) (export "calloc" (func $f)))"#,
        )
        .unwrap();
        assert!(loads_side_modules(&program).unwrap());
        let needed: BTreeSet<String> = ["calloc", "free"].map(str::to_owned).into();
        assert_eq!(missing_exports(&program, &needed).unwrap(), ["free"]);
        assert!(!loads_side_modules(&wat::parse_str("(module)").unwrap()).unwrap());
    }

    #[test]
    fn a_program_with_the_process_owned_loader_can_load() {
        let program = wat::parse_str(
            r#"(module (import "kandelo.loader.v1" "__kandelo_map_module_v1" (func)))"#,
        )
        .unwrap();
        assert!(loads_side_modules(&program).unwrap());
        let other = wat::parse_str(r#"(module (import "kandelo.loader.v1" "other" (func)))"#).unwrap();
        assert!(!loads_side_modules(&other).unwrap());
    }
}
