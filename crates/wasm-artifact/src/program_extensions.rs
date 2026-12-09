//! Admission for interfaces explicitly required by versioned Wasm imports.
use crate::facts::{ArtifactFacts, DescriptorKind};
use alloc::{format, string::String, vec::Vec};
use wasmparser::{Parser, Payload, TypeRef};
use wasm_posix_program_abi::program_extensions::{
    extension_import, is_extension_import_name, kgpu_v2 as kgpu2, klog_v1 as klog,
    stack_v1 as stack,
    GROUPED_KERNEL_IMPORTS, stat_cache_v1 as stat_cache,
    loader_v1 as loader, psync_v1 as psync, signal_safepoint_v1 as signal_safepoint, stack_fault_v1 as stack_fault,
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
    klog::MODULE,
    kgpu2::MODULE,
    loader::MODULE,
    psync::MODULE,
    stat_cache::MODULE,
    stack_fault::MODULE,
    signal_safepoint::MODULE,
];

/// Read the psync declaration from an executable that already passed
/// artifact policy. Only the import section is needed at exec commit.
pub fn declares_psync(bytes: &[u8]) -> bool {
    declares_function(bytes, psync::MODULE, psync::IMPORT)
}

/// Read the signal safepoint declaration from an admitted executable.
pub fn declares_signal_safepoint(bytes: &[u8]) -> bool {
    declares_function(bytes, signal_safepoint::MODULE, signal_safepoint::IMPORT)
}

fn declares_function(bytes: &[u8], module: &str, name: &str) -> bool {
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

pub fn describe_failures(facts: &ArtifactFacts, supported: &[&str]) -> Vec<String> {
    let mut failures = Vec::new();
    if uses_abi56_loader(facts)
        && facts
            .function_import_entries
            .iter()
            .any(|entry| entry.module == loader::MODULE)
    {
        failures.push("artifact mixes the ABI-56 loader with the process-owned loader".into());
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
        // Growth and copy-on-write: each module has one (i32) -> i32 function.
        if let Some(&(module, name)) = GROUPED_KERNEL_IMPORTS.iter()
            .find(|(module, _)| import.module == *module && supported.contains(module))
        {
            let matches: Vec<_> = facts.function_import_entries.iter()
                .filter(|entry| entry.module == module && entry.name == name).collect();
            if import.name != name || import.kind != DescriptorKind::Function
                || facts.memory_pointer_widths.as_slice() != [4] || matches.len() != 1
                || matches.iter().any(|entry| entry.params.len() != 1 || entry.results.len() != 1
                    || entry.params[0].code != 0x7f || entry.params[0].heap_type.is_some() || entry.params[0].shared
                    || entry.results[0].code != 0x7f || entry.results[0].heap_type.is_some() || entry.results[0].shared)
            {
                failures.push(format!("incompatible grouped kernel import {}.{}", import.module, import.name));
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
    fn unknown_versions_names_kinds_and_signatures_are_refused() {
        for (module, name, kind) in [
            (
                "kandelo.stack.v2",
                stack::IMPORT,
                "func (param i32 i32 i32) (result i32)",
            ),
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
