//! The symbols a side module needs from the program that loads it.
//!
//! A Kandelo side module carries no libc: every function it imports from
//! `env`, libc's included, and every address it takes of a symbol it does not
//! define (`GOT.func`, `GOT.mem`), resolves against the exports of the
//! program that `dlopen`s it (host/src/program/dylink.ts). A static program links only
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
//! - `xtask side-module-imports --missing <program> <side-module>...`
//!   prints, one per line in byte order, what the modules need that the
//!   program provides neither as an export nor as an index row. A package
//!   that builds a program with its own plugins (ScummVM) checks them with
//!   it. WHY here and not by comparing Wasm exports in the build script:
//!   under `--kandelo-table-bound-dynsym` the symbols `-rdynamic` and
//!   `--export-all` select are index rows, not exports, so an export
//!   comparison fails every correct program.
//! - The resolver refuses an installed list that differs from the module
//!   (`build_deps::runtime_side_modules::validate_library`), hands a
//!   package whose dependency closure loads the library the union of the
//!   lists (`WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS`), and fails a program
//!   that can `dlopen` but provides them neither as exports nor as rows of
//!   its dynamic symbol index (`missing_exports`).
//!
//! Which imports a program provides is the loader's binding rule,
//! `loader_v3::program_binding` (crates/program-abi), which the host's
//! INSPECT reads too: `env` functions except the activation's (`env.fork`
//! and `__kandelo_fork_*` of an instrumented module), every `GOT.func`, every
//! `GOT.mem` except the module's own `__dso_handle`, and every function
//! from a provided import module such as N-API's `napi`. The list names
//! symbols only; libc checks at `dlopen` that the provider of a `napi`
//! row declares `napi` in its index. `env` globals,
//! tables, tags and memory are the loader's own (`__memory_base`,
//! `__stack_pointer`, ...), and a symbol that the module's own symbol index
//! (or an export) names resolves to the module. The SDK's shadow-stack guard imports
//! (`loader_v3::PROGRAM_EXPORTS`) are no binding rows (the loader takes
//! them from the program's exports), but the program must still export
//! them, so they are on the list too. WHY one rule: this list once kept `GOT.mem __dso_handle`,
//! which every C++ side module imports and the loader never binds, so the
//! check would have failed every correct program that loads one.
//!
//! A weak import is not on the list: the loader leaves it unbound when the
//! program does not have it, and the library tests for that. The GL driver
//! refers to libgbm and libwayland-egl this way, which only programs that
//! open such windows link.
use std::collections::BTreeSet;
use wasm_posix_shared::program_extensions::loader_v3;
use std::path::Path;
use wasmparser::{Dylink0Subsection, KnownCustom, Parser, Payload, SymbolFlags, TypeRef};

/// The section in which a side module lists the symbols it defines (sdk/lld).
/// The linker writes no Wasm exports for them.
const SYMBOL_INDEX: &str = "kandelo.dynsym.v1";

/// What a program must export for `bytes` (a side module) to load.
pub(crate) fn program_symbols(bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut needed = BTreeSet::new();
    let mut own = BTreeSet::new();
    let mut weak = BTreeSet::new();
    let mut side_module = false;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(|error| error.to_string())? {
            Payload::Version { encoding, .. } if encoding != wasmparser::Encoding::Module => {
                return Err("expected a core WebAssembly module".into());
            }
            Payload::CustomSection(section) if section.name() == "dylink.0" => {
                side_module = true;
                let KnownCustom::Dylink0(subsections) = section.as_known() else { continue };
                for subsection in subsections {
                    if let Dylink0Subsection::ImportInfo(imports) = subsection.map_err(|error| error.to_string())? {
                        weak.extend(imports.iter().filter(|import| import.flags.contains(SymbolFlags::BINDING_WEAK))
                            .map(|import| import.field.to_string()));
                    }
                }
            }
            Payload::CustomSection(section) if section.name() == SYMBOL_INDEX => {
                let names = dynamic_symbol_index_names(section.data())?;
                own.extend(names.ok_or("its kandelo.dynsym.v1 section is no symbol index")?);
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.map_err(|error| error.to_string())?;
                    let function = matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_));
                    let global = matches!(import.ty, TypeRef::Global(_));
                    if loader_v3::program_binding(import.module, import.name, function, global).is_some()
                        || (import.module == "env" && loader_v3::PROGRAM_EXPORTS.contains(&import.name))
                    {
                        needed.insert(import.name.to_string());
                    }
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    own.insert(export.map_err(|error| error.to_string())?.name.to_string());
                }
            }
            _ => {}
        }
    }
    if !side_module {
        return Err("not a side module (no dylink.0 section)".into());
    }
    Ok(needed.into_iter().filter(|symbol| !own.contains(symbol) && !weak.contains(symbol)).collect())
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
/// provides neither as an export nor as a row of its dynamic symbol index,
/// in byte order. The loader binds a side module's imports from the
/// index's rows (libc/glue/dlopen.c), and a program linked with
/// `--kandelo-table-bound-dynsym` (sdk/lld) has no Wasm export for them.
pub(crate) fn missing_exports(program: &[u8], needed: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let mut provided = BTreeSet::new();
    for payload in Parser::new(0).parse_all(program) {
        match payload.map_err(|error| error.to_string())? {
            Payload::ExportSection(section) => {
                for export in section {
                    provided.insert(export.map_err(|error| error.to_string())?.name.to_string());
                }
            }
            Payload::DataSection(section) => {
                for data in section {
                    let data = data.map_err(|error| error.to_string())?;
                    if let Some(names) = dynamic_symbol_index_names(data.data)? {
                        provided.extend(names);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(needed.difference(&provided).cloned().collect())
}

/// The names in the dynamic symbol index that wasm-ld writes (sdk/lld; read
/// by libc/glue/dynsym.c), or `None` for any other bytes. A program has it as
/// its own `kandelo_dynsym` data segment, a side module as a section. It
/// begins with an index magic (`loader_v3::INDEX_MAGIC_V1` or `_V2`) and a
/// size equal to its length. A `KDS2` index's provided import module list
/// is checked as libc checks it, though the list file names symbols only.
fn dynamic_symbol_index_names(segment: &[u8]) -> Result<Option<Vec<String>>, String> {
    use loader_v3::{
        INDEX_HEADER_BYTES, INDEX_MAGIC_V1, INDEX_MAGIC_V2, INDEX_PROVIDED_MODULES_OFFSET,
        INDEX_ROW_BYTES,
    };
    let word = |at: usize| -> Option<usize> {
        segment.get(at..at + 4).map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()) as usize)
    };
    let magic = word(0).map(|magic| magic as u32);
    if !matches!(magic, Some(INDEX_MAGIC_V1 | INDEX_MAGIC_V2)) || word(4) != Some(segment.len()) {
        return Ok(None);
    }
    let invalid = || "malformed dynamic symbol index".to_string();
    let (header, row) = (INDEX_HEADER_BYTES as usize, INDEX_ROW_BYTES as usize);
    let count = word(8).ok_or_else(invalid)?;
    if segment.len() < header || count > (segment.len() - header) / row {
        return Err(invalid());
    }
    let string_at = |start: usize| -> Result<(String, usize), String> {
        let name = segment.get(start..).ok_or_else(invalid)?;
        let end = name.iter().position(|&byte| byte == 0).ok_or_else(invalid)?;
        let text = String::from_utf8(name[..end].to_vec()).map_err(|_| invalid())?;
        Ok((text, start + end + 1))
    };
    let modules = word(INDEX_PROVIDED_MODULES_OFFSET as usize).ok_or_else(invalid)?;
    if magic == Some(INDEX_MAGIC_V1) {
        if modules != 0 {
            return Err(invalid());
        }
    } else {
        let names_start = header + count * row;
        let module_count = word(modules).filter(|_| modules >= names_start).ok_or_else(invalid)?;
        let mut next = modules + 4;
        for _ in 0..module_count {
            let (module, after) = string_at(next)?;
            if !loader_v3::is_provided_module(&module) {
                return Err(invalid());
            }
            next = after;
        }
    }
    (0..count)
        .map(|index| string_at(word(header + index * row).ok_or_else(invalid)?).map(|(name, _)| name))
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// Whether `program` can load side modules: it imports the dynamic loader
/// the SDK links into a program that calls `dlopen` (libc/glue/dlopen.c).
/// WHY by the ABI crate's name for that import: the check must not go quiet
/// when the loader's import changes. It did once: written against an earlier
/// import, it passed every program after another one replaced it.
pub(crate) fn loads_side_modules(program: &[u8]) -> Result<bool, String> {
    use wasm_posix_shared::program_extensions::is_process_loader_import;
    for payload in Parser::new(0).parse_all(program) {
        if let Payload::ImportSection(section) = payload.map_err(|error| error.to_string())? {
            for import in section.into_imports() {
                let import = import.map_err(|error| error.to_string())?;
                if is_process_loader_import(import.module, import.name) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

const USAGE: &str = "usage: xtask side-module-imports <side-module> -o <list>\n       \
    xtask side-module-imports --missing <program> <side-module>...";

/// What `modules` (side modules) need that `program` does not provide, in
/// byte order: the union of their `program_symbols`, less what
/// `missing_exports` finds among the program's exports and index rows.
pub(crate) fn missing_for_modules(program: &[u8], modules: &[Vec<u8>]) -> Result<Vec<String>, String> {
    let mut needed = BTreeSet::new();
    for module in modules {
        needed.extend(program_symbols(module)?);
    }
    missing_exports(program, &needed)
}

/// `xtask side-module-imports <module> -o <list>` or
/// `xtask side-module-imports --missing <program> <side-module>...`
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if let [flag, program, modules @ ..] = args {
        if flag == "--missing" {
            if modules.is_empty() {
                return Err(USAGE.into());
            }
            let read = |path: &String| std::fs::read(path).map_err(|error| format!("read {path}: {error}"));
            let program_bytes = read(program)?;
            let module_bytes = modules.iter().map(read).collect::<Result<Vec<_>, _>>()?;
            let missing = missing_for_modules(&program_bytes, &module_bytes)
                .map_err(|error| format!("{program}: {error}"))?;
            print!("{}", render(&missing));
            return Ok(());
        }
    }
    let [module, flag, output] = args else {
        return Err(USAGE.into());
    };
    if flag != "-o" {
        return Err(USAGE.into());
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
        (import "env" "__kandelo_fork_ref_scratch_release" (func))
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

    /// A C++ plugin takes the address of its own virtual functions through
    /// `GOT.func`. Only its symbol index says that it defines them.
    #[test]
    fn a_side_module_provides_what_its_symbol_index_names() {
        // The header (magic, size, one row, no modules), the row (where its
        // name is, kind, value, flags) and the name.
        let index: Vec<u8> = [loader_v3::INDEX_MAGIC_V1, 39, 1, 0, 32, 1, 0, 0]
            .iter().flat_map(|word: &u32| word.to_le_bytes()).chain(*b"method\0").collect();
        assert_eq!(index.len(), 39);
        let text: String = index.iter().map(|byte| format!("\\{byte:02x}")).collect();
        let module = |index: &str| wat::parse_str(format!(
            r#"(module
                (@custom "dylink.0" "")
                (import "GOT.func" "method" (global (mut i32)))
                (import "GOT.func" "free" (global (mut i32)))
                (@custom "kandelo.dynsym.v1" "{index}"))"#,
        )).unwrap();
        assert_eq!(program_symbols(&module(&text)).unwrap(), ["free"]);
        assert!(program_symbols(&module("KDS1")).is_err());
    }

    #[test]
    fn a_weak_import_is_not_required() {
        // WASM_DYLINK_IMPORT_INFO (4): `env.gbm_hook` with binding=weak and
        // `env.malloc` with none.
        let bytes = wat::parse_str(
            r#"(module
                (@custom "dylink.0" "\04\1b\02\03env\08gbm_hook\11\03env\06malloc\10")
                (import "env" "gbm_hook" (func))
                (import "GOT.func" "gbm_hook" (global (mut i32)))
                (import "env" "malloc" (func (param i32) (result i32))))"#,
        )
        .unwrap();
        assert_eq!(program_symbols(&bytes).unwrap(), ["malloc"]);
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
            r#"(module (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func))
                (func $f) (export "__cxa_atexit" (func $f)))"#,
        )
        .unwrap();
        assert!(loads_side_modules(&program).unwrap());
        assert!(missing_exports(&program, &needed).unwrap().is_empty());
    }

    /// The rule is the loader's: `fork` and `__kandelo_fork_*` come from the
    /// activation, any other `env` function (a future `__kandelo_fork_` name
    /// included) from the program.
    #[test]
    fn the_binding_rule_is_the_loaders() {
        use loader_v3::{program_binding, BIND_DATA, BIND_DIRECT, BIND_FUNCTION_POINTER};
        assert_eq!(program_binding("env", "fork", true, false), None);
        assert_eq!(program_binding("env", "__kandelo_fork_ref_scratch_release", true, false), None);
        assert_eq!(program_binding("env", "__kandelo_other", true, false), Some(BIND_DIRECT));
        assert_eq!(program_binding("env", "__memory_base", false, true), None);
        assert_eq!(program_binding("GOT.func", "free", false, true), Some(BIND_FUNCTION_POINTER));
        assert_eq!(program_binding("GOT.mem", "stderr", false, true), Some(BIND_DATA));
        assert_eq!(program_binding("GOT.mem", "__dso_handle", false, true), None);
        // A function from a provided import module (N-API's `napi`) binds
        // too; the host's own `kandelo.` extensions never do.
        assert_eq!(program_binding("napi", "napi_create_function", true, false), Some(BIND_DIRECT));
        assert_eq!(program_binding("kandelo.loader.v3", "__kandelo_map_module_v3", true, false), None);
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
        assert_eq!(added, loader_v3::PROGRAM_EXPORTS);
        let mut expected: Vec<String> =
            loader_v3::PROGRAM_EXPORTS.iter().map(|name| name.to_string()).collect();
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
            r#"(module (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func)) (func $f) (export "calloc" (func $f)))"#,
        )
        .unwrap();
        assert!(loads_side_modules(&program).unwrap());
        let needed: BTreeSet<String> = ["calloc", "free"].map(str::to_owned).into();
        assert_eq!(missing_exports(&program, &needed).unwrap(), ["free"]);
        assert!(!loads_side_modules(&wat::parse_str("(module)").unwrap()).unwrap());
    }

    /// A program linked with `--kandelo-table-bound-dynsym` provides its
    /// dynamic symbols through its index rows, not Wasm exports.
    #[test]
    fn a_program_provides_symbols_through_its_index_rows() {
        // KDS1, size 62, two rows: "calloc" (function slot 1) and
        // "stderr" (data address 64).
        let program = wat::parse_str(
            r#"(module (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func))
                (memory 1)
                (data (i32.const 0) "KDS1" "\3e\00\00\00" "\02\00\00\00" "\00\00\00\00"
                    "\30\00\00\00" "\01\00\00\00" "\01\00\00\00\00\00\00\00"
                    "\37\00\00\00" "\02\00\00\00" "\40\00\00\00\00\00\00\00"
                    "calloc\00" "stderr\00"))"#,
        )
        .unwrap();
        let needed: BTreeSet<String> = ["calloc", "free", "stderr"].map(str::to_owned).into();
        assert_eq!(missing_exports(&program, &needed).unwrap(), ["free"]);
    }

    /// `--missing` checks several side modules against one program at
    /// once, counting the program's index rows as provided: what
    /// ScummVM's build checks its engine plugins with.
    #[test]
    fn missing_lists_what_no_export_or_row_provides_for_any_module() {
        // KDS1, size 62, rows "calloc" (function) and "stderr" (data).
        let program = wat::parse_str(
            r#"(module (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func))
                (memory 1)
                (func (export "udev_new"))
                (data (i32.const 0) "KDS1" "\3e\00\00\00" "\02\00\00\00" "\00\00\00\00"
                    "\30\00\00\00" "\01\00\00\00" "\01\00\00\00\00\00\00\00"
                    "\37\00\00\00" "\02\00\00\00" "\40\00\00\00\00\00\00\00"
                    "calloc\00" "stderr\00"))"#,
        )
        .unwrap();
        let other = wat::parse_str(
            r#"(module (@custom "dylink.0" "")
                (import "env" "strncat" (func))
                (import "env" "calloc" (func)))"#,
        )
        .unwrap();
        let modules = [wat::parse_str(SIDE_MODULE).unwrap(), other];
        // SIDE_MODULE needs calloc, free and stderr (udev_new it defines);
        // the other needs strncat and calloc. Rows give calloc and stderr.
        assert_eq!(missing_for_modules(&program, &modules).unwrap(), ["free", "strncat"]);
        assert!(missing_for_modules(&program, &[program.clone()]).is_err());
    }

    /// A program linked with `--kandelo-provide-import-module=napi` writes
    /// a `KDS2` index: the fourth header word locates the provided module
    /// list. Its rows count as provided like a `KDS1` index's.
    #[test]
    fn a_kds2_index_lists_its_provided_import_modules() {
        // A 16-byte header, one row (name at 32, function slot 3), the
        // name padded to 48, then the module list: count 1 and "napi".
        // The index is 57 bytes; `list` is the header's fourth word.
        let index = |magic: &str, list: &str, module: &str| {
            format!(
                r#"(module (import "kandelo.loader.v3" "__kandelo_map_module_v3" (func))
                    (memory 1)
                    (data (i32.const 0) "{magic}" "\39\00\00\00" "\01\00\00\00" "{list}"
                        "\20\00\00\00" "\01\00\00\00" "\03\00\00\00\00\00\00\00"
                        "napi_create_fn\00\00" "\01\00\00\00" "{module}\00"))"#
            )
        };
        let program = wat::parse_str(index("KDS2", r"\30\00\00\00", "napi")).unwrap();
        assert!(loads_side_modules(&program).unwrap());
        let needed: BTreeSet<String> = ["napi_create_fn", "napi_throw_error"].map(str::to_owned).into();
        assert_eq!(missing_exports(&program, &needed).unwrap(), ["napi_throw_error"]);
        for malformed in [
            // KDS1 keeps refusing a nonzero fourth word.
            index("KDS1", r"\30\00\00\00", "napi"),
            // The list must lie after the rows and inside the index.
            index("KDS2", r"\08\00\00\00", "napi"),
            index("KDS2", r"\3c\00\00\00", "napi"),
            // A library cannot declare the modules the loader binds itself.
            index("KDS2", r"\30\00\00\00", r"env\00"),
        ] {
            let program = wat::parse_str(&malformed).unwrap();
            assert!(missing_exports(&program, &needed).is_err(), "{malformed}");
        }
    }

    /// A side module built with Node's stock headers imports N-API from
    /// `napi`; the program (node) must provide those symbols too.
    #[test]
    fn a_side_module_needs_its_provided_module_functions() {
        let side_module = wat::parse_str(
            r#"(module
                (@custom "dylink.0" "")
                (import "env" "memory" (memory 1))
                (import "env" "strlen" (func (param i32) (result i32)))
                (import "napi" "napi_create_function" (func (param i32 i32 i32 i32 i32 i32) (result i32)))
                (import "kandelo.stack.v2" "__kandelo_stack_capture_v2" (func (param i32 i32 i32) (result i32))))"#,
        )
        .unwrap();
        assert_eq!(program_symbols(&side_module).unwrap(), ["napi_create_function", "strlen"]);
    }

    #[test]
    fn a_program_with_the_process_owned_loader_can_load() {
        for (module, name) in [
            ("kandelo.loader.v3", "__kandelo_map_module_v3"),
        ] {
            let program = wat::parse_str(format!(r#"(module (import "{module}" "{name}" (func)))"#)).unwrap();
            assert!(loads_side_modules(&program).unwrap(), "{module}");
            let other = wat::parse_str(format!(r#"(module (import "{module}" "other" (func)))"#)).unwrap();
            assert!(!loads_side_modules(&other).unwrap(), "{module}");
        }
    }
}
