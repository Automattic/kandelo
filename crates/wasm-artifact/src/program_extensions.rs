//! Admission for interfaces explicitly required by versioned Wasm imports.
use crate::facts::{ArtifactFacts, DescriptorKind, ValueType};
use alloc::{format, string::String, vec::Vec};
use wasmparser::{Parser, Payload, TypeRef};
use wasm_posix_program_abi::program_extensions::{
    clock_v1 as clock, extension_import, is_extension_import_name, kgpu_v2 as kgpu2, klog_v1 as klog,
    stack_v1 as stack, stack_v2 as stack2,
    memory_group_growth_v1 as growth, stat_cache_v1 as stat_cache,
    loader_v1 as loader, loader_v2 as loader2, loader_v3 as loader3, psync_v1 as psync, stack_fault_v1 as stack_fault,
    fork_tables_v1 as fork_tables, memgroup_v1 as memgroup, syscall_submit_v1 as syscall_submit,
    syscall_submit_v2 as syscall_submit2,
    fork_resume_v1 as fork_resume, continuation_resume_v1 as continuation_resume,
    continuation_resume_v2 as continuation_resume2, continuation_resume_v3 as continuation_resume3,
    continuation_library_v1 as continuation_library, fork_functions_v1 as fork_functions,
    resume_map_v1 as resume_map, signal_poll_v1 as signal_poll,
    ABI56_LOADER_IMPORTS,
    RESERVED_MODULE_PREFIX,
};

pub fn uses_abi56_loader(facts: &ArtifactFacts) -> bool {
    facts.function_import_entries.iter().any(|entry| {
        entry.module == "env" && ABI56_LOADER_IMPORTS.contains(&entry.name.as_str())
    })
}

pub const IMPLEMENTED: &[&str] = &[
    stack::MODULE,
    stack2::MODULE,
    klog::MODULE,
    kgpu2::MODULE,
    loader::MODULE,
    loader2::MODULE,
    loader3::MODULE,
    psync::MODULE,
    stat_cache::MODULE,
    stack_fault::MODULE,
    clock::MODULE,
    fork_tables::MODULE,
    fork_resume::MODULE,
    continuation_resume::MODULE,
    continuation_resume2::MODULE,
    continuation_resume3::MODULE,
    continuation_library::MODULE,
    resume_map::MODULE,
    fork_functions::MODULE,
    signal_poll::MODULE,
    memgroup::MODULE,
    syscall_submit::MODULE,
    syscall_submit2::MODULE,
];

/// The ABI-56 `env` table and resume import that `kandelo.fork-tables.v1`
/// replaces. A module uses one form or the other, never both.
const ABI56_FORK_TABLE_IMPORTS: &[&str] = &[
    wasm_posix_program_abi::abi::WPK_FORK_RESUME_IMPORT_TABLE,
    wasm_posix_program_abi::abi::WPK_FORK_RESUME_IMPORT_PEEK,
    wasm_posix_program_abi::abi::WPK_FORK_REFERENCE_IMPORT_GC_TRANSIT,
];

/// Whether an artifact owns its fork resume table through
/// `kandelo.fork-tables.v1` instead of importing the ABI-56 `env` table.
pub fn declares_fork_tables(facts: &ArtifactFacts) -> bool {
    facts
        .import_descriptors
        .iter()
        .any(|import| import.module == fork_tables::MODULE)
}

fn describe_fork_tables_failures(facts: &ArtifactFacts, failures: &mut Vec<String>) {
    if facts.import_descriptors.iter().any(|import| {
        import.module == wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_MODULE
            && ABI56_FORK_TABLE_IMPORTS.contains(&import.name.as_str())
    }) {
        failures.push(format!(
            "artifact mixes ABI-56 fork table imports with {}",
            fork_tables::MODULE
        ));
    }
    let peeks = facts
        .function_import_entries
        .iter()
        .filter(|entry| entry.module == fork_tables::MODULE && entry.name == fork_tables::RESUME_PEEK)
        .count();
    if peeks == 0 {
        return;
    }
    let exported = facts
        .exports
        .get(fork_tables::RESUME_TABLE_EXPORT)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let valid = match exported {
        [entry] if entry.kind == wasmparser::ExternalKind::Table => facts
            .tables
            .get(entry.index as usize)
            .is_some_and(|table| {
                table.element == ValueType::FuncRef
                    && !table.table64
                    && table.maximum.is_none()
            }),
        _ => false,
    };
    if !valid {
        failures.push(format!(
            "{}.{} requires one exported 32-bit funcref table {} without a maximum",
            fork_tables::MODULE,
            fork_tables::RESUME_PEEK,
            fork_tables::RESUME_TABLE_EXPORT
        ));
    }
}

/// Whether an artifact's saved fork frames are resumed by generated code
/// (`kandelo.fork-resume.v1`) rather than by replay code in the program.
pub fn declares_fork_resume(facts: &ArtifactFacts) -> bool {
    facts
        .import_descriptors
        .iter()
        .any(|import| import.module == fork_resume::MODULE)
}

/// Whether any fork capability section claims on-demand resume.
fn claims_on_demand_resume(facts: &ArtifactFacts) -> bool {
    facts.fork_capabilities.iter().any(|section| {
        section.get(1).is_some_and(|flags| {
            flags & wasm_posix_program_abi::abi::WPK_FORK_CAP_ON_DEMAND_RESUME != 0
        })
    })
}

/// The replay imports an on-demand program does not import: the `env`
/// frame imports, whose frames the program reads back itself, and the
/// fork-tables resume peek, which selects replay's resume thunks.
const REPLAY_FRAME_IMPORTS: &[(&str, &str)] = &[
    (
        "env",
        wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_RESERVE,
    ),
    (
        "env",
        wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_COMMIT,
    ),
    (
        "env",
        wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_NEXT,
    ),
    (
        "env",
        wasm_posix_program_abi::abi::WPK_FORK_FRAME_IMPORT_PEEK,
    ),
    (fork_tables::MODULE, fork_tables::RESUME_PEEK),
];

fn describe_fork_resume_failures(facts: &ArtifactFacts, failures: &mut Vec<String>) {
    use wasm_posix_program_abi::abi;
    if let Some((module, name)) = REPLAY_FRAME_IMPORTS.iter().find(|(module, name)| {
        facts
            .import_descriptors
            .iter()
            .any(|import| import.module == *module && import.name == *name)
    }) {
        failures.push(format!(
            "artifact mixes the replay import {module}.{name} with {}",
            fork_resume::MODULE
        ));
    }
    if !claims_on_demand_resume(facts) {
        failures.push(format!(
            "{} requires the {} capability bit 0x{:02x}",
            fork_resume::MODULE,
            abi::WPK_FORK_CAPABILITIES_SECTION,
            abi::WPK_FORK_CAP_ON_DEMAND_RESUME
        ));
    }
    describe_resume_map_failures(facts, fork_resume::MODULE, failures);
    // The host keeps room for an in-place resume in every on-demand capture,
    // so every on-demand program must handle one: import the function and
    // export the table whose slot 0 receives the entry.
    if !facts
        .import_descriptors
        .iter()
        .any(|import| import.module == fork_resume::MODULE && import.name == fork_resume::RESUME_IN_PLACE)
    {
        failures.push(format!(
            "{} requires the import {}",
            fork_resume::MODULE,
            fork_resume::RESUME_IN_PLACE
        ));
    }
    if !exports_funcref_table(facts, fork_resume::IN_PLACE_TABLE, 1) {
        failures.push(format!(
            "{} requires one exported 32-bit funcref table {} of at least one slot",
            fork_resume::MODULE,
            fork_resume::IN_PLACE_TABLE
        ));
    }
    // A program with guest-local continuations names the table their resume
    // code goes in.
    if facts.import_descriptors.iter().any(|import| {
        import.module == fork_resume::MODULE && import.name == fork_resume::CONTINUATION_SITES
    }) && !exports_funcref_table(facts, fork_resume::CONTINUATION_SITES_TABLE, 1)
    {
        failures.push(format!(
            "{} requires one exported 32-bit funcref table {} of at least one slot",
            fork_resume::CONTINUATION_SITES,
            fork_resume::CONTINUATION_SITES_TABLE
        ));
    }
}

fn exports_funcref_table(facts: &ArtifactFacts, name: &str, minimum: u64) -> bool {
    let exported = facts
        .exports
        .get(name)
        .map(Vec::as_slice)
        .unwrap_or_default();
    match exported {
        [entry] if entry.kind == wasmparser::ExternalKind::Table => {
            facts.tables.get(entry.index as usize).is_some_and(|table| {
                table.element == ValueType::FuncRef && !table.table64 && table.minimum >= minimum
            })
        }
        _ => false,
    }
}

fn declares_fork_functions(facts: &ArtifactFacts) -> bool {
    facts.import_descriptors.iter().any(|import| import.module == fork_functions::MODULE)
}

/// The host gets the functions of a module that declares it from its export.
fn describe_fork_functions_failures(facts: &ArtifactFacts, failures: &mut Vec<String>) {
    let exported = facts.function_export_types.get(fork_functions::LOOKUP);
    let lookup = exported.is_some_and(|types| {
        matches!(types.as_slice(), [ty] if matches!(ty.params.as_slice(), [index] if index.code == 0x7f)
            && matches!(ty.results.as_slice(), [found] if found.code == 0x70 && found.heap_type.is_none()))
    });
    if !lookup {
        failures.push(format!(
            "{} requires the function export {} (i32) -> funcref",
            fork_functions::MODULE,
            fork_functions::LOOKUP
        ));
    }
}

/// What generated resume code needs of a program that declares `module`.
fn describe_resume_map_failures(facts: &ArtifactFacts, module: &str, failures: &mut Vec<String>) {
    use wasm_posix_program_abi::abi;
    for section in [
        abi::WPK_FORK_RESUME_HEADER_SECTION,
        abi::WPK_FORK_RESUME_MAP_SECTION,
    ] {
        let found = facts
            .custom_section_names
            .iter()
            .filter(|name| *name == section)
            .count();
        if found != 1 {
            failures.push(format!(
                "{module} requires exactly one {section} section, found {found}"
            ));
        }
    }
    if !declares_fork_functions(facts)
        && !exports_funcref_table(facts, abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT, 0)
    {
        failures.push(format!(
            "{module} requires one exported 32-bit funcref table {}",
            abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT
        ));
    }
    if !matches!(facts.memory_pointer_widths.as_slice(), [4] | [8]) {
        failures.push(format!(
            "{module} requires one 32- or 64-bit process memory"
        ));
    }
}

fn describe_continuation_resume_failures(
    facts: &ArtifactFacts,
    supported: &[&str],
    failures: &mut Vec<String>,
) {
    let declares = |module: &str| {
        supported.contains(&module)
            && facts
                .import_descriptors
                .iter()
                .any(|import| import.module == module)
    };
    let whole_stack = declares(continuation_resume::MODULE);
    let by_function: Vec<&str> = [continuation_resume2::MODULE, continuation_resume3::MODULE]
        .into_iter()
        .filter(|module| declares(module))
        .collect();
    // One resume map describes one way of resuming, so a program declares one.
    let conflict = |module: &str, other: &str| format!("artifact mixes {module} with {other}");
    if whole_stack && declares_fork_resume(facts) {
        failures.push(conflict(continuation_resume::MODULE, fork_resume::MODULE));
    }
    if let [first, second] = by_function[..] {
        failures.push(conflict(first, second));
    }
    let by_fork_resume = facts.import_descriptors.iter().any(|import| {
        import.module == fork_resume::MODULE && import.name == fork_resume::CONTINUATION_SITES
    });
    for module in by_function {
        if whole_stack {
            failures.push(conflict(continuation_resume::MODULE, module));
        }
        if by_fork_resume {
            failures.push(conflict(module, fork_resume::CONTINUATION_SITES));
        }
    }
    for (module, table) in [
        (continuation_resume::MODULE, continuation_resume::SITES_TABLE),
        (continuation_resume2::MODULE, continuation_resume2::SITES_TABLE),
        (continuation_resume3::MODULE, continuation_resume3::SITES_TABLE),
    ] {
        if !declares(module) {
            continue;
        }
        describe_resume_map_failures(facts, module, failures);
        if !exports_funcref_table(facts, table, 1) {
            failures.push(format!(
                "{module} requires one exported 32-bit funcref table {table} of at least one slot"
            ));
        }
    }
}

/// Whether the executable keeps its process-shared objects in the kernel.
pub fn declares_psync(bytes: &[u8]) -> bool {
    declares(bytes, psync::MODULE, psync::IMPORT)
}

/// Whether the executable polls for signals while it computes.
pub fn declares_signal_polls(bytes: &[u8]) -> bool {
    declares(bytes, signal_poll::MODULE, signal_poll::DECLARATION)
}

/// Read a declaration from an executable that already passed artifact policy.
/// Only the import section is needed at exec commit.
fn declares(bytes: &[u8], module: &str, name: &str) -> bool {
    for payload in Parser::new(0).parse_all(bytes) {
        match payload {
            Ok(Payload::Version { .. } | Payload::TypeSection(_) | Payload::CustomSection(_)) => {}
            Ok(Payload::ImportSection(reader)) => {
                return reader.into_iter().flatten().flatten().flatten().any(|(_, import)| {
                    import.module == module && import.name == name
                        && matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_))
                });
            }
            _ => break,
        }
    }
    false
}

/// The version of the process-owned loader (`kandelo.loader.v<N>`) that the
/// program imports. Admission refuses one that imports two.
pub fn loader_version(facts: &ArtifactFacts) -> Option<u8> {
    let imports = |module: &str, name: &str| {
        facts.function_import_entries.iter().any(|entry| entry.module == module && entry.name == name)
    };
    if imports(loader3::MODULE, loader3::IMPORT) {
        Some(3)
    } else if imports(loader2::MODULE, loader2::IMPORT) {
        Some(2)
    } else if imports(loader::MODULE, loader::IMPORT) {
        Some(1)
    } else {
        None
    }
}

/// Whether the host generates the code that resumes the program's guest-local
/// continuations, and the program has no part in a fork.
pub fn resumes_continuations_alone(facts: &ArtifactFacts) -> bool {
    let imports = |module: &str| facts.import_descriptors.iter().any(|entry| entry.module == module);
    imports(continuation_resume::MODULE)
        || ((imports(continuation_resume2::MODULE) || imports(continuation_resume3::MODULE))
            && !imports(fork_resume::MODULE))
}

/// Whether a program that loads libraries suspends guest-local continuations
/// (the SDK's fibers), with or without a fork path.
///
/// A program built with `--resume replay` says so only by the capture kind it
/// exports, and one built before `kandelo.continuation-library.v1` not at all.
pub fn suspends_continuations(facts: &ArtifactFacts) -> bool {
    facts.import_descriptors.iter().any(|entry| {
        [continuation_resume::MODULE, continuation_resume2::MODULE, continuation_resume3::MODULE]
            .contains(&entry.module.as_str())
            || (entry.module == fork_resume::MODULE && entry.name == fork_resume::CONTINUATION_SITES)
    }) || facts.exports.contains_key(continuation_library::KIND)
}

pub fn describe_failures(facts: &ArtifactFacts, supported: &[&str]) -> Vec<String> {
    let mut failures = Vec::new();
    let imports_module = |module: &str| {
        facts.function_import_entries.iter().any(|entry| entry.module == module)
    };
    let loaders: Vec<&str> = [loader::MODULE, loader2::MODULE, loader3::MODULE]
        .into_iter()
        .filter(|module| imports_module(module))
        .collect();
    let process_loader = !loaders.is_empty();
    if uses_abi56_loader(facts) && process_loader {
        failures.push("artifact mixes the ABI-56 loader with the process-owned loader".into());
    }
    // One loader version decides how the host binds every side module the
    // program maps (by export name in v1, by table slot since v2), so a
    // program declaring two has no single meaning.
    if loaders.len() > 1 {
        failures.push(format!("artifact mixes {}", loaders.join(" with ")));
    }

    if declares_fork_tables(facts) && supported.contains(&fork_tables::MODULE) {
        describe_fork_tables_failures(facts, &mut failures);
    }
    if declares_fork_resume(facts) {
        if supported.contains(&fork_resume::MODULE) {
            describe_fork_resume_failures(facts, &mut failures);
        }
    } else if claims_on_demand_resume(facts) {
        failures.push(format!(
            "on-demand fork resume capability requires importing {}",
            fork_resume::MODULE
        ));
    }
    describe_continuation_resume_failures(facts, supported, &mut failures);
    if supported.contains(&signal_poll::MODULE)
        && facts.import_descriptors.iter().any(|import| import.module == signal_poll::MODULE)
        && !facts.function_export_types.get(signal_poll::POLL).is_some_and(|types| {
            matches!(types.as_slice(), [ty] if ty.params.is_empty() && ty.results.is_empty())
        })
    {
        failures.push(format!("{} requires the function export {} ()", signal_poll::MODULE, signal_poll::POLL));
    }
    if supported.contains(&fork_functions::MODULE) && declares_fork_functions(facts) {
        describe_fork_functions_failures(facts, &mut failures);
    }

    for import in &facts.import_descriptors {
        if !import.module.starts_with(RESERVED_MODULE_PREFIX)
            && !is_extension_import_name(&import.name)
        {
            continue;
        }
        let group = wasm_posix_program_abi::program_extensions::memory_group_v3::MODULE;
        if import.module == group && supported.contains(&group) {
            if import.name != wasm_posix_program_abi::program_extensions::memory_group_v3::IMPORT
                || import.kind != DescriptorKind::Memory
                || facts.memory_pointer_widths.as_slice() != [4]
            {
                failures.push(format!(
                    "incompatible grouped memory import {}.{}", import.module, import.name
                ));
            }
            continue;
        }
        if import.module == growth::MODULE && supported.contains(&growth::MODULE) {
            let matches: Vec<_> = facts.function_import_entries.iter()
                .filter(|entry| entry.module == growth::MODULE && entry.name == growth::IMPORT).collect();
            if import.name != growth::IMPORT || import.kind != DescriptorKind::Function
                || facts.memory_pointer_widths.as_slice() != [4] || matches.len() != 1
                || matches.iter().any(|entry| entry.params.len() != 1 || entry.results.len() != 1
                    || entry.params[0].code != 0x7f || entry.params[0].heap_type.is_some() || entry.params[0].shared
                    || entry.results[0].code != 0x7f || entry.results[0].heap_type.is_some() || entry.results[0].shared)
            {
                failures.push(format!("incompatible grouped growth import {}.{}", import.module, import.name));
            }
            continue;
        }
        type Signature = fn(&str) -> Option<(&'static [u8], &'static [u8])>;
        let typed: Option<Signature> = if import.module == fork_tables::MODULE {
            Some(fork_tables::function)
        } else if import.module == fork_resume::MODULE {
            Some(fork_resume::function)
        } else if import.module == continuation_resume::MODULE {
            Some(continuation_resume::function)
        } else if import.module == continuation_resume2::MODULE {
            Some(continuation_resume2::function)
        } else if import.module == continuation_resume3::MODULE {
            Some(continuation_resume3::function)
        } else if import.module == continuation_library::MODULE {
            Some(continuation_library::function)
        } else if import.module == resume_map::MODULE {
            Some(resume_map::function)
        } else if import.module == fork_functions::MODULE {
            Some(fork_functions::function)
        } else if import.module == signal_poll::MODULE {
            Some(signal_poll::function)
        } else {
            None
        };
        // The engine checks the types of these when it links the module.
        if import.module == continuation_library::MODULE
            && supported.contains(&continuation_library::MODULE)
            && match import.kind {
                DescriptorKind::Global => continuation_library::is_global(&import.name),
                DescriptorKind::Table => import.name == continuation_library::SITES_TABLE,
                _ => false,
            }
        {
            continue;
        }
        if let Some(function) = typed.filter(|_| supported.contains(&import.module.as_str())) {
            let identity = format!("{}.{}", import.module, import.name);
            let Some((params, results)) = function(&import.name)
                .filter(|_| import.kind == DescriptorKind::Function)
            else {
                failures.push(format!("unsupported import in program extension {identity}"));
                continue;
            };
            let matches: Vec<_> = facts.function_import_entries.iter()
                .filter(|entry| entry.module == import.module && entry.name == import.name)
                .collect();
            // Resume interface pointers take the process memory's pointer
            // type; a module with no single memory has none.
            let pointer = match facts.memory_pointer_widths.as_slice() {
                [width] => fork_resume::pointer_type(u32::from(*width)),
                _ => None,
            };
            let exact = |actual: &[crate::facts::BinaryValueType], expected: &[u8]| {
                actual.len() == expected.len()
                    && actual.iter().zip(expected).all(|(actual, expected)| {
                        let expected = if *expected == fork_resume::POINTER {
                            pointer
                        } else {
                            Some(*expected)
                        };
                        Some(actual.code) == expected && actual.heap_type.is_none() && !actual.shared
                    })
            };
            if matches.len() != 1
                || !exact(&matches[0].params, params)
                || !exact(&matches[0].results, results)
            {
                failures.push(format!("{identity} has an incompatible function signature"));
            }
            continue;
        }
        let identity = format!("{}.{}", import.module, import.name);
        let Some(expected_name) = extension_import(&import.module)
            .filter(|_| supported.contains(&import.module.as_str()))
        else {
            failures.push(format!("unsupported required program extension {identity}"));
            continue;
        };
        if import.name != expected_name || import.kind != DescriptorKind::Function {
            failures.push(format!(
                "unsupported import in program extension {identity}"
            ));
            continue;
        }
        let width = facts.memory_pointer_widths.first().copied().unwrap_or(0);
        if facts.memory_pointer_widths.len() != 1 || ![4, 8].contains(&width) {
            failures.push(format!("{identity} requires one process memory"));
            continue;
        }
        let expected = [if width == 8 { 0x7e } else { 0x7f }, 0x7f, 0x7f];
        let matching: Vec<_> = facts
            .function_import_entries
            .iter()
            .filter(|entry| entry.module == import.module && entry.name == import.name)
            .collect();
        if matching.is_empty()
            || matching.iter().any(|entry| {
                entry.params.len() != expected.len()
                    || entry.params.iter().zip(expected).any(|(actual, expected)| {
                        actual.code != expected || actual.heap_type.is_some() || actual.shared
                    })
                    || entry.results.len() != 1
                    || entry.results[0].code != 0x7f
            })
        {
            failures.push(format!("{identity} has an incompatible function signature"));
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_artifact_facts;
    #[test]
    fn extensions_are_explicit_and_do_not_change_base_admission() {
        let plain = read_artifact_facts(&wat::parse_str("(module)").unwrap()).unwrap();
        assert!(describe_failures(&plain, &[]).is_empty());
        for ((module, name), wide) in wasm_posix_program_abi::program_extensions::EXTENSIONS
            .iter().copied()
            .flat_map(|extension| [(extension, false), (extension, true)])
        {
            let (pointer, memory) = if wide { ("i64", "i64") } else { ("i32", "") };
            let bytes = wat::parse_str(format!(r#"(module (import "{module}" "{name}" (func (param {pointer} i32 i32) (result i32))) (memory {memory} 1))"#)).unwrap();
            let facts = read_artifact_facts(&bytes).unwrap();
            assert!(describe_failures(&facts, IMPLEMENTED).is_empty());
            assert!(!describe_failures(&facts, &[]).is_empty());
        }
    }
    #[test]
    fn signal_polls_are_declared_with_the_function_they_call() {
        let import = format!(r#"(import "{}" "{}" (func))"#, signal_poll::MODULE, signal_poll::DECLARATION);
        let poll = |ty: &str| format!(r#"(func (export "{}") {ty} unreachable)"#, signal_poll::POLL);
        let module = |body: &str| wat::parse_str(format!("(module {body} (memory 1))")).unwrap();
        let failures = |body: &str| describe_failures(&read_artifact_facts(&module(body)).unwrap(), IMPLEMENTED);
        let accepted = format!("{import} {}", poll(""));
        assert_eq!(failures(&accepted), [""; 0]);
        assert!(declares_signal_polls(&module(&accepted)));
        assert!(!declares_signal_polls(&module(&poll(""))));
        for refused in [import.clone(), format!("{import} {}", poll("(result i32)"))] {
            assert_eq!(failures(&refused).len(), 1, "{refused}");
        }
    }

    fn fork_tables_module(body: &str) -> Vec<String> {
        let bytes = wat::parse_str(format!("(module {body} (memory 1))")).unwrap();
        describe_failures(&read_artifact_facts(&bytes).unwrap(), IMPLEMENTED)
    }

    #[test]
    fn fork_tables_extension_owns_its_resume_table() {
        let module = fork_tables::MODULE;
        let imports = format!(
            r#"(import "{module}" "{}" (func (param i32) (result i32)))
               (import "{module}" "{}" (func (param i32) (result anyref)))
               (import "{module}" "{}" (func (param i32 anyref)))"#,
            fork_tables::RESUME_PEEK, fork_tables::GC_TRANSIT_GET, fork_tables::GC_TRANSIT_SET,
        );
        let table = format!(r#"(table (export "{}") 1 funcref)"#, fork_tables::RESUME_TABLE_EXPORT);
        let accepted = format!("{imports} (table 4 funcref) {table}");
        assert!(fork_tables_module(&accepted).is_empty(), "{:?}", fork_tables_module(&accepted));
        let bytes = wat::parse_str(format!("(module {accepted} (memory 1))")).unwrap();
        let facts = read_artifact_facts(&bytes).unwrap();
        assert!(declares_fork_tables(&facts));
        // A host without the extension refuses the new form.
        assert!(!describe_failures(&facts, &[]).is_empty());
        // The program's own function table stays at index 0.
        assert_eq!(facts.imported_table_count, 0);

        // The ABI-56 env form needs no extension support.
        let old = r#"(import "env" "__wpk_fork_resume_table" (table 1 funcref))
                     (import "env" "__wpk_fork_ref_gc_transit" (table 1 anyref))
                     (import "env" "__wpk_fork_resume_peek" (func (param i32) (result i32)))"#;
        let bytes = wat::parse_str(format!("(module {old} (memory 1))")).unwrap();
        let facts = read_artifact_facts(&bytes).unwrap();
        assert!(describe_failures(&facts, &[]).is_empty());
        assert!(!declares_fork_tables(&facts));

        for refused in [
            // Peek without the exported table, or a table the host cannot grow.
            format!("{imports}"),
            format!(r#"{imports} (table (export "{}") 1 8 funcref)"#, fork_tables::RESUME_TABLE_EXPORT),
            format!(r#"{imports} (table (export "{}") 1 externref)"#, fork_tables::RESUME_TABLE_EXPORT),
            // Mixed forms.
            format!(r#"{imports} (import "env" "__wpk_fork_resume_table" (table 1 funcref)) {table}"#),
            format!(r#"{imports} (import "env" "__wpk_fork_resume_peek" (func (param i32) (result i32))) {table}"#),
            // Unknown names, kinds and signatures.
            format!(r#"(import "{module}" "__kandelo_fork_unknown_v1" (func))"#),
            format!(r#"(import "{module}" "{}" (table 1 funcref)) {table}"#, fork_tables::RESUME_PEEK),
            format!(r#"(import "{module}" "{}" (func (param i64) (result i32))) {table}"#, fork_tables::RESUME_PEEK),
            format!(r#"(import "{module}" "{}" (func (param i32) (result externref)))"#, fork_tables::GC_TRANSIT_GET),
            format!(r#"(import "{module}" "{}" (func (param i32 eqref)))"#, fork_tables::GC_TRANSIT_SET),
            format!(r#"(import "kandelo.fork-tables.v2" "{}" (func (param i32) (result i32)))"#, fork_tables::RESUME_PEEK),
            format!(r#"(import "env" "{}" (func (param i32) (result i32)))"#, fork_tables::RESUME_PEEK),
        ] {
            assert!(!fork_tables_module(&refused).is_empty(), "{refused}");
        }
    }

    /// A program imports one loader version, as it imports one loader.
    #[test]
    fn loader_versions_and_the_abi56_loader_are_never_mixed() {
        let signature = "(func (param i32 i32 i32) (result i32))";
        let module = |imports: &[(&str, &str)]| {
            let imports: String = imports
                .iter()
                .map(|(module, name)| format!(r#"(import "{module}" "{name}" {signature})"#))
                .collect();
            let bytes = wat::parse_str(format!("(module {imports} (memory 1))")).unwrap();
            describe_failures(&read_artifact_facts(&bytes).unwrap(), IMPLEMENTED)
        };
        for accepted in [&[(loader::MODULE, loader::IMPORT)][..], &[(loader2::MODULE, loader2::IMPORT)], &[(loader3::MODULE, loader3::IMPORT)]] {
            assert!(module(accepted).is_empty(), "{accepted:?}");
        }
        let mixed = module(&[(loader::MODULE, loader::IMPORT), (loader2::MODULE, loader2::IMPORT)]);
        assert_eq!(mixed, [format!("artifact mixes {} with {}", loader::MODULE, loader2::MODULE)]);
        let mixed = module(&[(loader2::MODULE, loader2::IMPORT), (loader3::MODULE, loader3::IMPORT)]);
        assert_eq!(mixed, [format!("artifact mixes {} with {}", loader2::MODULE, loader3::MODULE)]);
        for process in [
            (loader::MODULE, loader::IMPORT),
            (loader2::MODULE, loader2::IMPORT),
            (loader3::MODULE, loader3::IMPORT),
        ] {
            let failures = module(&[process, ("env", "__wasm_dlopen")]);
            assert!(
                failures.iter().any(|failure| failure.contains("mixes the ABI-56 loader")),
                "{process:?}: {failures:?}"
            );
        }
        // Each version supplies only its own import.
        assert!(!module(&[(loader2::MODULE, loader::IMPORT)]).is_empty());
        assert!(!module(&[(loader::MODULE, loader2::IMPORT)]).is_empty());
    }

    #[test]
    fn unknown_versions_names_kinds_and_signatures_are_refused() {
        for (module, name, kind) in [
            (
                "kandelo.stack.v3",
                stack2::IMPORT,
                "func (param i32 i32 i32) (result i32)",
            ),
            // Each version supplies only its own import.
            (stack2::MODULE, stack::IMPORT, "func (param i32 i32 i32) (result i32)"),
            (stack::MODULE, stack2::IMPORT, "func (param i32 i32 i32) (result i32)"),
            ("env", stack2::IMPORT, "func (param i32 i32 i32) (result i32)"),
            (stack2::MODULE, stack2::IMPORT, "func (param i64 i32 i32) (result i32)"),
            (
                "env",
                stack::IMPORT,
                "func (param i32 i32 i32) (result i32)",
            ),
            (stack::MODULE, "unknown", "func"),
            (
                klog::MODULE,
                stack::IMPORT,
                "func (param i32 i32 i32) (result i32)",
            ),
            (
                "kandelo.klog.v2",
                klog::IMPORT,
                "func (param i32 i32 i32) (result i32)",
            ),
            // Retired; `kandelo.kgpu.v2` replaced it.
            ("kandelo.kgpu.v1", "__kandelo_kgpu_v1", "func (param i32 i32 i32) (result i32)"),
            ("kandelo.psync.v2", psync::IMPORT, "func (param i32 i32 i32) (result i32)"),
            ("env", psync::IMPORT, "func (param i32 i32 i32) (result i32)"),
            (psync::MODULE, psync::IMPORT, "func (param i32 i32) (result i32)"),
            (stack::MODULE, stack::IMPORT, "global i32"),
            (
                stack::MODULE,
                stack::IMPORT,
                "func (param i64 i32 i32) (result i32)",
            ),
            (
                stack::MODULE,
                stack::IMPORT,
                "func (param i32 i32) (result i32)",
            ),
        ] {
            let bytes = wat::parse_str(format!(
                r#"(module (import "{module}" "{name}" ({kind})) (memory 1))"#
            ))
            .unwrap();
            assert!(
                !describe_failures(&read_artifact_facts(&bytes).unwrap(), IMPLEMENTED).is_empty(),
                "{module}.{name}"
            );
        }
    }

    #[test]
    fn continuation_resume_extensions_need_no_fork_surface() {
        use wasm_posix_program_abi::abi;
        for (module, name) in [
            (continuation_resume::MODULE, continuation_resume::SITES),
            (continuation_resume2::MODULE, continuation_resume2::SITES),
        ] {
            let import = format!(
                r#"(import "{module}" "{name}" (func (param i32 i32) (result i32)))"#
            );
            let header = format!(r#"(@custom "{}" "\00")"#, abi::WPK_FORK_RESUME_HEADER_SECTION);
            let map = format!(r#"(@custom "{}" "\00")"#, abi::WPK_FORK_RESUME_MAP_SECTION);
            let table = |name: &str| format!(r#"(table (export "{name}") 1 funcref)"#);
            let functions = table(abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT);
            let sites = table(continuation_resume::SITES_TABLE);
            let failures = |body: &str, supported: &[&str]| {
                let bytes = wat::parse_str(format!("(module {body} (memory 1))")).unwrap();
                let facts = read_artifact_facts(&bytes).unwrap();
                assert!(!declares_fork_resume(&facts) || body.contains(fork_resume::MODULE));
                describe_failures(&facts, supported)
            };
            let accepted = format!("{import} {functions} {sites} {header} {map}");
            assert_eq!(failures(&accepted, IMPLEMENTED), Vec::<String>::new());
            // A host without the extension refuses the program before it runs.
            assert!(!failures(&accepted, &[]).is_empty());
            for refused in [
                format!("{import} {functions} {sites} {map}"),
                format!("{import} {functions} {sites} {header}"),
                format!("{import} {functions} {sites} {header} {map} {map}"),
                format!("{import} {sites} {header} {map}"),
                format!("{import} {functions} {header} {map}"),
                // One program resumes its continuations one way.
                format!(
                    r#"(import "{}" "{}" (func (param i32 i32) (result i32))) {accepted}"#,
                    fork_resume::MODULE,
                    fork_resume::CONTINUATION_SITES
                ),
                format!(
                    r#"(import "{}" "{}" (func (param i32 i32) (result i32)))
                       (import "{}" "{}" (func (param i32 i32) (result i32)))
                       {functions} {sites} {header} {map}"#,
                    continuation_resume::MODULE,
                    continuation_resume::SITES,
                    continuation_resume2::MODULE,
                    continuation_resume2::SITES
                ),
                // Unknown names and signatures.
                format!(r#"(import "{module}" "__kandelo_unknown_v1" (func)) {accepted}"#),
                format!(
                    r#"(import "{module}" "{name}" (func (param i32) (result i32)))
                       {functions} {sites} {header} {map}"#
                ),
            ] {
                assert!(!failures(&refused, IMPLEMENTED).is_empty(), "{refused}");
            }
        }
    }

    #[test]
    fn fork_resume_extension_declares_on_demand_programs() {
        use wasm_posix_program_abi::abi;
        let module = fork_resume::MODULE;
        let imports = format!(
            r#"(import "{module}" "{}" (func (param i32) (result i32)))
               (import "{module}" "{}" (func (param i32)))
               (import "{module}" "{}" (func))"#,
            fork_resume::FRAME_RESERVE,
            fork_resume::FRAME_COMMIT,
            fork_resume::RESUME_IN_PLACE,
        );
        let capability = |flags: u8| {
            format!(
                r#"(@custom "{}" "\{:02x}\{flags:02x}")"#,
                abi::WPK_FORK_CAPABILITIES_SECTION,
                abi::WPK_FORK_CAPABILITIES_VERSION,
            )
        };
        let on_demand = abi::WPK_FORK_CAP_REQUIRED_FLAGS | abi::WPK_FORK_CAP_ON_DEMAND_RESUME;
        let resume_header = format!(
            r#"(@custom "{}" "\00")"#,
            abi::WPK_FORK_RESUME_HEADER_SECTION
        );
        let map_only = format!(
            r#"(@custom "{}" "\02\00")"#,
            abi::WPK_FORK_RESUME_MAP_SECTION
        );
        // Admission counts the sections; the generator reads them.
        let map = format!("{resume_header} {map_only}");
        let functions = format!(
            r#"(table (export "{}") 1 funcref) (table (export "{}") 1 funcref)"#,
            abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT,
            fork_resume::IN_PLACE_TABLE
        );
        let resume_functions_only = format!(
            r#"(table (export "{}") 1 funcref)"#,
            abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT
        );
        let without_in_place = format!(
            r#"(import "{module}" "{}" (func (param i32) (result i32)))
               (import "{module}" "{}" (func (param i32)))"#,
            fork_resume::FRAME_RESERVE,
            fork_resume::FRAME_COMMIT,
        );
        let accepted = format!("{imports} {functions} {} {map}", capability(on_demand));
        assert!(
            fork_tables_module(&accepted).is_empty(),
            "{:?}",
            fork_tables_module(&accepted)
        );
        let bytes = wat::parse_str(format!("(module {accepted} (memory 1))")).unwrap();
        let facts = read_artifact_facts(&bytes).unwrap();
        assert!(declares_fork_resume(&facts));
        // A host without the extension refuses the program before it runs.
        assert!(!describe_failures(&facts, &[]).is_empty());

        // The same for the layout of its map, for which it declares one name.
        let declared = |name: &str, params: &str| {
            let import = format!(r#"(import "{}" "{name}" (func {params}))"#, resume_map::MODULE);
            let bytes = wat::parse_str(format!("(module {import} {accepted} (memory 1))")).unwrap();
            read_artifact_facts(&bytes).unwrap()
        };
        let facts = declared(resume_map::DECLARATION, "");
        assert!(describe_failures(&facts, IMPLEMENTED).is_empty());
        assert!(!describe_failures(&facts, &[module]).is_empty());
        for refused in [
            declared(resume_map::DECLARATION, "(param i32)"),
            declared("__kandelo_resume_map_v2", ""),
        ] {
            assert!(!describe_failures(&refused, IMPLEMENTED).is_empty());
        }

        // A function that returns the program's functions replaces the table.
        let in_place = format!(r#"(table (export "{}") 1 funcref)"#, fork_resume::IN_PLACE_TABLE);
        let looked_up = |lookup: &str, supported: &[&str]| {
            let declaration = format!(
                r#"(import "{}" "{}" (func))"#, fork_functions::MODULE, fork_functions::DECLARATION
            );
            let body = format!(
                "(module {declaration} {imports} {in_place} {lookup} {} {map} (memory 1))",
                capability(on_demand)
            );
            let bytes = wat::parse_str(body).unwrap();
            describe_failures(&read_artifact_facts(&bytes).unwrap(), supported)
        };
        let export = |ty: &str| format!(r#"(func (export "{}") {ty} unreachable)"#, fork_functions::LOOKUP);
        let lookup = export("(param i32) (result funcref)");
        assert_eq!(looked_up(&lookup, IMPLEMENTED), Vec::<String>::new());
        assert!(!looked_up(&lookup, &[module]).is_empty());
        for refused in [
            String::new(),
            export("(param i64) (result funcref)"),
            export("(param i32) (result externref)"),
            export("(param i32)"),
        ] {
            assert!(!looked_up(&refused, IMPLEMENTED).is_empty(), "{refused}");
        }

        let replay = format!(
            r#"(import "env" "{}" (func (param i32) (result i32)))"#,
            abi::WPK_FORK_FRAME_IMPORT_NEXT
        );
        let peek = format!(
            r#"(import "{}" "{}" (func (param i32) (result i32)))"#,
            fork_tables::MODULE,
            fork_tables::RESUME_PEEK
        );
        for refused in [
            // The capability bit without the declaration, and the reverse.
            format!("{functions} {} {map}", capability(on_demand)),
            format!(
                "{imports} {functions} {} {map}",
                capability(abi::WPK_FORK_CAP_REQUIRED_FLAGS)
            ),
            // No resume map or header, two of either, or no function table.
            format!("{imports} {functions} {}", capability(on_demand)),
            format!("{imports} {functions} {} {map_only}", capability(on_demand)),
            format!("{imports} {functions} {} {resume_header}", capability(on_demand)),
            format!(
                "{imports} {functions} {} {map} {map_only}",
                capability(on_demand)
            ),
            format!(
                "{imports} {functions} {} {map} {resume_header}",
                capability(on_demand)
            ),
            format!("{imports} {} {map}", capability(on_demand)),
            // No in-place resume import, or no table for its entry.
            format!("{without_in_place} {functions} {} {map}", capability(on_demand)),
            format!("{imports} {resume_functions_only} {} {map}", capability(on_demand)),
            // Mixed with replay.
            format!(
                "{imports} {replay} {functions} {} {map}",
                capability(on_demand)
            ),
            format!(
                "{imports} {peek} {functions} {} {map}",
                capability(on_demand)
            ),
            // Unknown names and signatures.
            format!(
                r#"(import "{module}" "__kandelo_fork_unknown_v1" (func)) {functions} {} {map}"#,
                capability(on_demand)
            ),
            format!(
                r#"(import "{module}" "{}" (func (param i64) (result i64))) {functions} {} {map}"#,
                fork_resume::FRAME_RESERVE,
                capability(on_demand)
            ),
        ] {
            assert!(!fork_tables_module(&refused).is_empty(), "{refused}");
        }
        // Pointers take the process memory's type: i64 with 64-bit memory,
        // where the 32-bit signatures are refused.
        let wide_imports = format!(
            r#"(import "{module}" "{}" (func (param i64) (result i64)))
               (import "{module}" "{}" (func (param i64)))
               (import "{module}" "{}" (func))"#,
            fork_resume::FRAME_RESERVE,
            fork_resume::FRAME_COMMIT,
            fork_resume::RESUME_IN_PLACE,
        );
        let wide = |imports: &str| {
            let bytes = wat::parse_str(format!(
                "(module {imports} {functions} {} {map} (memory i64 1))",
                capability(on_demand)
            ))
            .unwrap();
            describe_failures(&read_artifact_facts(&bytes).unwrap(), IMPLEMENTED)
        };
        assert!(wide(&wide_imports).is_empty(), "{:?}", wide(&wide_imports));
        assert!(!wide(&imports).is_empty());
    }

    /// What declares each interface, without the sections and tables that it
    /// needs too: only the failures of the imports are looked at.
    #[test]
    fn a_program_resumes_its_continuations_one_way() {
        let import = |module: &str, name: &str, types: &str| format!(r#"(import "{module}" "{name}" (func {types}))"#);
        let failures = |imports: &[&String], memory: &str, supported: &[&str]| {
            let imports: String = imports.iter().map(|import| import.as_str()).collect();
            let bytes = wat::parse_str(format!("(module {imports} (memory {memory} 1))")).unwrap();
            describe_failures(&read_artifact_facts(&bytes).unwrap(), supported).join("\n")
        };
        let sites = "(param i32 i32) (result i32)";
        let fork = import(fork_resume::MODULE, fork_resume::FRAME_COMMIT, "(param i32)");
        let in_fork = import(fork_resume::MODULE, fork_resume::CONTINUATION_SITES, sites);
        let first = import(continuation_resume::MODULE, continuation_resume::SITES, sites);
        let second = import(continuation_resume2::MODULE, continuation_resume2::SITES, sites);
        let third = import(continuation_resume3::MODULE, continuation_resume3::SITES, "(param i32 i32 i32) (result i32)");
        for beside in [[&fork, &second], [&fork, &third], [&fork, &in_fork]] {
            assert!(!failures(&beside, "", IMPLEMENTED).contains("mixes"), "{beside:?}");
        }
        for mixed in [[&fork, &first], [&in_fork, &second], [&in_fork, &third], [&first, &second], [&first, &third], [&second, &third]] {
            assert!(failures(&mixed, "", IMPLEMENTED).contains("mixes"), "{mixed:?}");
        }

        let wide = import(continuation_resume3::MODULE, continuation_resume3::SITES, "(param i32 i64 i32) (result i32)");
        let signature = "incompatible function signature";
        assert!(!failures(&[&third], "", IMPLEMENTED).contains(signature));
        assert!(failures(&[&third], "i64", IMPLEMENTED).contains(signature));
        assert!(!failures(&[&wide], "i64", IMPLEMENTED).contains(signature));
        assert!(failures(&[&wide], "", IMPLEMENTED).contains(signature));
        assert!(failures(&[&third], "", &[]).contains("unsupported required program extension"));
    }

    #[test]
    fn a_library_declares_what_its_continuations_need() {
        let library = continuation_library::MODULE;
        let failures = |body: &str, supported: &[&str]| {
            let bytes = wat::parse_str(format!("(module {body} (memory 1))")).unwrap();
            describe_failures(&read_artifact_facts(&bytes).unwrap(), supported).join("\n")
        };
        let commit = format!(r#"(import "{library}" "{}" (func (param i32)))"#, continuation_library::COMMIT);
        let accepted = format!(
            r#"{commit} (import "{library}" "{}" (global i32)) (import "{library}" "{}" (table 1 funcref))"#,
            continuation_library::ACTIVATION, continuation_library::SITES_TABLE,
        );
        assert_eq!(failures(&accepted, IMPLEMENTED), "");
        assert!(failures(&accepted, &[]).contains("unsupported required program extension"));
        assert!(failures(&commit.replace("(param i32)", ""), IMPLEMENTED).contains("incompatible function signature"));
        // The name of a global.
        assert!(failures(&commit.replace(continuation_library::COMMIT, continuation_library::KIND), IMPLEMENTED)
            .contains("unsupported import in program extension"));
    }
}
