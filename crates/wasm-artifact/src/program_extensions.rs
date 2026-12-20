//! Admission for interfaces explicitly required by versioned Wasm imports.
use crate::facts::{ArtifactFacts, DescriptorKind, ValueType};
use alloc::{format, string::String, vec::Vec};
use wasmparser::{Parser, Payload, TypeRef};
use wasm_posix_program_abi::program_extensions::{
    clock_v1 as clock, extension_import, is_extension_import_name, kgpu_v2 as kgpu2, klog_v1 as klog,
    stack_v1 as stack, stack_v2 as stack2,
    memory_group_growth_v1 as growth, stat_cache_v1 as stat_cache,
    loader_v1 as loader, loader_v2 as loader2, psync_v1 as psync, stack_fault_v1 as stack_fault,
    fork_tables_v1 as fork_tables, memgroup_v1 as memgroup, syscall_submit_v1 as syscall_submit,
    syscall_submit_v2 as syscall_submit2,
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
    psync::MODULE,
    stat_cache::MODULE,
    stack_fault::MODULE,
    clock::MODULE,
    fork_tables::MODULE,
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

/// Read the psync declaration from an executable that already passed
/// artifact policy. Only the import section is needed at exec commit.
pub fn declares_psync(bytes: &[u8]) -> bool {
    for payload in Parser::new(0).parse_all(bytes) {
        match payload {
            Ok(Payload::Version { .. } | Payload::TypeSection(_) | Payload::CustomSection(_)) => {}
            Ok(Payload::ImportSection(reader)) => {
                return reader.into_iter().flatten().flatten().flatten().any(|(_, import)| {
                    import.module == psync::MODULE && import.name == psync::IMPORT
                        && matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_))
                });
            }
            _ => break,
        }
    }
    false
}

pub fn describe_failures(facts: &ArtifactFacts, supported: &[&str]) -> Vec<String> {
    let mut failures = Vec::new();
    let imports_module = |module: &str| {
        facts.function_import_entries.iter().any(|entry| entry.module == module)
    };
    let process_loader = imports_module(loader::MODULE) || imports_module(loader2::MODULE);
    if uses_abi56_loader(facts) && process_loader {
        failures.push("artifact mixes the ABI-56 loader with the process-owned loader".into());
    }
    // One loader version decides how the host binds every side module the
    // program maps (by export name in v1, by table slot in v2), so a
    // program declaring both has no single meaning.
    if imports_module(loader::MODULE) && imports_module(loader2::MODULE) {
        failures.push(format!(
            "artifact mixes {} with {}",
            loader::MODULE,
            loader2::MODULE
        ));
    }

    if declares_fork_tables(facts) && supported.contains(&fork_tables::MODULE) {
        describe_fork_tables_failures(facts, &mut failures);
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
        if import.module == fork_tables::MODULE && supported.contains(&fork_tables::MODULE) {
            let identity = format!("{}.{}", import.module, import.name);
            let Some((params, results)) = fork_tables::function(&import.name)
                .filter(|_| import.kind == DescriptorKind::Function)
            else {
                failures.push(format!("unsupported import in program extension {identity}"));
                continue;
            };
            let matches: Vec<_> = facts.function_import_entries.iter()
                .filter(|entry| entry.module == import.module && entry.name == import.name)
                .collect();
            let exact = |actual: &[crate::facts::BinaryValueType], expected: &[u8]| {
                actual.len() == expected.len()
                    && actual.iter().zip(expected).all(|(actual, expected)| {
                        actual.code == *expected && actual.heap_type.is_none() && !actual.shared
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
        for accepted in [&[(loader::MODULE, loader::IMPORT)][..], &[(loader2::MODULE, loader2::IMPORT)]] {
            assert!(module(accepted).is_empty(), "{accepted:?}");
        }
        let mixed = module(&[(loader::MODULE, loader::IMPORT), (loader2::MODULE, loader2::IMPORT)]);
        assert_eq!(mixed, [format!("artifact mixes {} with {}", loader::MODULE, loader2::MODULE)]);
        for process in [(loader::MODULE, loader::IMPORT), (loader2::MODULE, loader2::IMPORT)] {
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
}
