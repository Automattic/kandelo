//! The ABI-epoch fork-artifact contract: whether a fork-instrumented module
//! carries every descriptor, import and export the host needs to fork it, and
//! whether they agree with each other.
//!
//! WHY the contract is judged as one statement: names alone can look complete
//! while the host and the guest disagree about whether a pointer is `i32` or
//! `i64`, or about which imported global a recipe restores. Admission, the
//! dynamic linker and the package publisher must therefore check the module's
//! memory, descriptors and function types together, before the artifact runs.
//!
//! "ABI 43" in the messages names the contract format: the epoch that
//! introduced activation-state-safe fork artifacts. It is not the running
//! epoch.
//!
//! Types are compared in their canonical binary encoding
//! ([`crate::facts::BinaryValueType`]), so the long spelling of an exact type
//! (`ref null func` for `funcref`) is the same type.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use wasm_posix_program_abi::abi::{self, ProgramArtifactValueType as P};
use wasm_posix_program_abi::program_extensions::{
    continuation_library_v1 as continuation_library, fork_resume_v1 as fork_resume,
    fork_tables_v1 as fork_tables,
};
use wasmparser::ExternalKind;

use crate::facts::{
    ArtifactFacts, BinaryValueType, GlobalImport, TableImport, describe_required_signature,
    read_artifact_facts,
};

/// Prefix of the failure a malformed module produces.
pub const CANNOT_VALIDATE_PREFIX: &str = "cannot validate ABI 43 fork-artifact contract: ";

/// The linked-frame imports every instrumented activation uses. A module that
/// imports any of them must import all of them. The remaining fork-runtime
/// imports serve optional state and may be absent when a module never uses
/// them (for example after wasm-opt removes unused imports).
pub const CORE_FRAME_IMPORT_NAMES: &[&str] = &[
    abi::WPK_FORK_FRAME_IMPORT_RESERVE,
    abi::WPK_FORK_FRAME_IMPORT_COMMIT,
    abi::WPK_FORK_FRAME_IMPORT_NEXT,
];

const ANYREF: u8 = 0x6e;
const FUNCREF: u8 = 0x70;
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;

/// Judge `bytes` against the fork-artifact contract.
pub fn describe_fork_artifact_contract_failures(bytes: &[u8]) -> Vec<String> {
    match read_artifact_facts(bytes) {
        Ok(facts) => describe_facts_fork_contract_failures(&facts),
        Err(error) => alloc::vec![format!("{CANNOT_VALIDATE_PREFIX}{}", error.0)],
    }
}

/// Whether `bytes` is fork-instrumented and satisfies the whole contract.
pub fn has_complete_fork_instrumentation(bytes: &[u8]) -> bool {
    let Ok(facts) = read_artifact_facts(bytes) else {
        return false;
    };
    let has_fork_surface = abi::WPK_FORK_REQUIRED_EXPORTS
        .iter()
        .any(|export| facts.function_exports.contains_key(export.name))
        || !facts.linked_frame_descriptors.is_empty()
        || !facts.exception_codec_descriptors.is_empty()
        || !facts.imported_globals_descriptors.is_empty()
        || !facts.imported_tables_descriptors.is_empty();
    has_fork_surface && describe_facts_fork_contract_failures(&facts).is_empty()
}

/// Judge a module whose facts have already been read.
pub fn describe_facts_fork_contract_failures(facts: &ArtifactFacts) -> Vec<String> {
    let mut failures = fork_tables_export_failures(facts);
    if facts.native_start_count != 0 {
        // WHY: staged dlopen may instantiate this module while a loader import
        // is active. The transform must defer the source start function to the
        // explicit bootstrap so guest Wasm cannot reenter that import.
        let count = facts.native_start_count;
        failures.push(format!(
            "ABI 43 fork artifact retains {count} native Wasm start section{}; rebuild and \
             reinstrument it so initialization is owned by wpk_fork_module_bootstrap",
            if count == 1 { "" } else { "s" },
        ));
    }
    if facts.function_imports.contains_key("env.__wasm_dlopen") {
        // WHY: this host import can synchronously enter side-module Wasm before
        // returning. Instrumentation lowers every valid occurrence to the
        // staged prepare/next/commit protocol, so retaining it proves that the
        // activation-state capability was copied or emitted by an incomplete
        // transform.
        failures.push(String::from(
            "ABI 43 fork artifact retains reentrant env.__wasm_dlopen; rebuild and \
             reinstrument it with the staged loader lowering",
        ));
    }
    failures.extend(capability_failure(facts));
    failures.extend(crate::loading::boundaries(facts).err());
    failures.extend(crate::loading::contract(facts).err());
    failures.extend(exception_codec_failures(&facts.exception_codec_descriptors));
    failures.extend(imported_globals_failures(facts));
    failures.extend(imported_tables_failures(facts));
    failures.extend(activation_import_failures(facts));
    failures.extend(table_import_failures(facts));
    failures.extend(static_root_catalog_failures(facts));

    for requirement in abi::WPK_FORK_REQUIRED_EXPORTS {
        if facts
            .function_exports
            .get(requirement.name)
            .is_some_and(|signatures| signatures.len() != 1)
        {
            failures.push(format!(
                "duplicate ABI 43 wasm-fork-instrument export {}",
                requirement.name
            ));
        }
    }
    let missing_exports: Vec<&str> = abi::WPK_FORK_REQUIRED_EXPORTS
        .iter()
        .filter(|export| !facts.function_exports.contains_key(export.name))
        .map(|export| export.name)
        .collect();
    if !missing_exports.is_empty() {
        failures.push(format!(
            "incomplete wasm-fork-instrument exports; missing {}",
            missing_exports.join(", ")
        ));
    }

    if facts.imports_kernel_fork {
        let fork = abi::WPK_FORK_PROCESS_IMPORT;
        let identity = format!("{}.{}", fork.module, fork.name);
        let signatures = function_import_types(facts, fork.module, fork.name);
        if signatures.len() != 1 {
            failures.push(format!("duplicate ABI 43 process-fork import {identity}"));
        } else if !types_match(
            signatures[0].0,
            signatures[0].1,
            fork.params,
            fork.results,
            4,
        ) {
            failures.push(format!(
                "ABI 43 process-fork import {identity} has the wrong signature; expected {}",
                describe_required_signature(fork.params, fork.results, 4)
            ));
        }
    }

    let mut pointer_width = None;
    match facts.linked_frame_descriptors.as_slice() {
        [] => failures.push(format!(
            "missing required {} descriptor",
            abi::WPK_FORK_LINKED_FRAME_FORMAT_SECTION
        )),
        [descriptor] => match linked_frame_pointer_width(descriptor) {
            Ok(width) => pointer_width = Some(width),
            Err(failure) => failures.push(failure),
        },
        descriptors => failures.push(format!(
            "has {} {} descriptors, expected exactly one",
            descriptors.len(),
            abi::WPK_FORK_LINKED_FRAME_FORMAT_SECTION
        )),
    }
    failures.extend(module_state_failures(
        &facts.module_state_descriptors,
        pointer_width,
    ));

    let has_function_import = |module: &str, name: &str| {
        facts
            .function_imports
            .contains_key(&format!("{module}.{name}"))
    };
    let any_frame_import = abi::WPK_FORK_REQUIRED_IMPORTS
        .iter()
        .any(|import| has_function_import(import.module, import.name));
    let unwind_tag = format!(
        "{}.{}",
        abi::WPK_FORK_UNWIND_TAG_IMPORT_MODULE,
        abi::WPK_FORK_UNWIND_TAG_IMPORT_NAME
    );
    let requires_frame_imports = facts.imports_kernel_fork || any_frame_import;
    let requires_unwind_transport = requires_frame_imports
        || facts.tag_imports.contains_key(&unwind_tag)
        || !facts.unwind_transport_descriptors.is_empty();
    if requires_unwind_transport {
        // An on-demand program takes its frame storage from
        // `kandelo.fork-resume.v1` instead of the `env` core.
        let has_frames = declares_fork_resume(facts)
            || CORE_FRAME_IMPORT_NAMES
                .iter()
                .any(|name| has_function_import(abi::WPK_FORK_FRAME_IMPORT_MODULE, name));
        failures.extend(unwind_transport_failures(facts, has_frames));
    }
    if requires_frame_imports {
        // Every instrumented activation uses the linked-frame core (reserve,
        // commit, next), so it is all-or-nothing. The other runtime imports
        // serve optional state (table mutation, GC and exception codecs): a
        // module that has no such state never calls them, and tools such as
        // wasm-opt remove unused imports after instrumentation. A module that
        // imports fork but has no instrumented frames of its own has no core
        // imports at all; that is consistent. One that has some but not all of
        // them was instrumented incompletely.
        let missing: Vec<String> = CORE_FRAME_IMPORT_NAMES
            .iter()
            .filter(|name| !has_function_import(abi::WPK_FORK_FRAME_IMPORT_MODULE, name))
            .map(|name| format!("{}.{name}", abi::WPK_FORK_FRAME_IMPORT_MODULE))
            .collect();
        if !missing.is_empty() && missing.len() < CORE_FRAME_IMPORT_NAMES.len() {
            failures.push(format!(
                "incomplete fork linked-frame imports; missing {}",
                missing.join(", ")
            ));
        }
        for requirement in abi::WPK_FORK_REQUIRED_IMPORTS {
            let identity = format!("{}.{}", requirement.module, requirement.name);
            if facts
                .function_imports
                .get(&identity)
                .is_some_and(|signatures| signatures.len() != 1)
            {
                failures.push(format!("duplicate ABI 43 fork-runtime import {identity}"));
            }
        }
    }

    if let Some(pointer_width) = pointer_width {
        match facts.memory_pointer_widths.as_slice() {
            [memory] if *memory != pointer_width => {
                let article = if pointer_width == 8 { "an" } else { "a" };
                failures.push(format!(
                    "ABI 43 linked-frame descriptor declares {article} {pointer_width}-byte \
                     pointer but the module memory uses {memory}-byte addresses"
                ));
            }
            [_] => {}
            memories => failures.push(format!(
                "ABI 43 fork instrumentation requires exactly one module memory, found {}",
                memories.len()
            )),
        }
        for requirement in abi::WPK_FORK_REQUIRED_EXPORTS {
            if let Some([signature]) = facts
                .function_export_types
                .get(requirement.name)
                .map(Vec::as_slice)
                && !types_match(
                    &signature.params,
                    &signature.results,
                    requirement.params,
                    requirement.results,
                    pointer_width,
                )
            {
                failures.push(format!(
                    "ABI 43 wasm-fork-instrument export {} has the wrong signature; expected {}",
                    requirement.name,
                    describe_required_signature(
                        requirement.params,
                        requirement.results,
                        pointer_width
                    )
                ));
            }
        }
        if requires_frame_imports {
            for requirement in abi::WPK_FORK_REQUIRED_IMPORTS {
                if let [(params, results)] =
                    function_import_types(facts, requirement.module, requirement.name).as_slice()
                    && !types_match(
                        params,
                        results,
                        requirement.params,
                        requirement.results,
                        pointer_width,
                    )
                {
                    failures.push(format!(
                        "ABI 43 fork-runtime import {}.{} has the wrong signature; expected {}",
                        requirement.module,
                        requirement.name,
                        describe_required_signature(
                            requirement.params,
                            requirement.results,
                            pointer_width
                        )
                    ));
                }
            }
        }
    }

    failures
}

/// The binary code a requirement-table value type must have.
fn expected_code(value: P, pointer_width: u8) -> u8 {
    match value {
        P::Pointer if pointer_width == 8 => I64,
        P::Pointer | P::I32 => I32,
        P::I64 => I64,
        P::AnyRef => ANYREF,
        P::ExnRef => 0x69,
        P::ExternRef => 0x6f,
        P::FuncRef => FUNCREF,
    }
}

fn types_match(
    params: &[BinaryValueType],
    results: &[BinaryValueType],
    want_params: &[P],
    want_results: &[P],
    pointer_width: u8,
) -> bool {
    let same = |have: &[BinaryValueType], want: &[P]| {
        have.len() == want.len()
            && have
                .iter()
                .zip(want)
                .all(|(have, want)| have.code == expected_code(*want, pointer_width))
    };
    same(params, want_params) && same(results, want_results)
}

/// The binary signature of every function import named `module.name`, in
/// import order.
fn function_import_types<'a>(
    facts: &'a ArtifactFacts,
    module: &str,
    name: &str,
) -> Vec<(&'a [BinaryValueType], &'a [BinaryValueType])> {
    facts
        .function_import_entries
        .iter()
        .filter(|entry| entry.module == module && entry.name == name)
        .map(|entry| (entry.params.as_slice(), entry.results.as_slice()))
        .collect()
}

/// Export names in the order the export section first names them.
fn export_names_in_order(facts: &ArtifactFacts) -> Vec<&str> {
    let mut seen = BTreeSet::new();
    facts
        .export_descriptors
        .iter()
        .map(|export| export.name.as_str())
        .filter(|name| seen.insert(*name))
        .collect()
}

/// The entries of an identity-keyed map, grouped by identity in the order the
/// import section first names each identity.
fn in_import_order<T>(groups: &BTreeMap<String, Vec<T>>, ordinal: impl Fn(&T) -> u32) -> Vec<&T> {
    let mut ordered: Vec<&Vec<T>> = groups.values().filter(|group| !group.is_empty()).collect();
    ordered.sort_by_key(|group| ordinal(&group[0]));
    ordered.into_iter().flatten().collect()
}

/// The table indices exported under `name`.
fn table_exports(facts: &ArtifactFacts, name: &str) -> Vec<u32> {
    facts
        .exports
        .get(name)
        .into_iter()
        .flatten()
        .filter(|entry| entry.kind == ExternalKind::Table)
        .map(|entry| entry.index)
        .collect()
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// A module importing the `kandelo.fork-tables.v1` resume peek dispatches
/// through its own exported table, which the host grows and fills. Without it
/// the first replay would trap; refuse the artifact before it runs instead.
fn fork_tables_export_failures(facts: &ArtifactFacts) -> Vec<String> {
    let peek = format!("{}.{}", fork_tables::MODULE, fork_tables::RESUME_PEEK);
    if !facts.function_imports.contains_key(&peek) {
        return Vec::new();
    }
    let indices = table_exports(facts, fork_tables::RESUME_TABLE_EXPORT);
    let table = match indices.as_slice() {
        [index] => facts.tables.get(*index as usize),
        _ => None,
    };
    let one_export = facts
        .exports
        .get(fork_tables::RESUME_TABLE_EXPORT)
        .is_some_and(|entries| entries.len() == 1);
    let acceptable = one_export
        && table.is_some_and(|table| {
            table.element_type.code == FUNCREF && !table.table64 && table.maximum.is_none()
        });
    if acceptable {
        return Vec::new();
    }
    alloc::vec![format!(
        "{peek} requires one exported 32-bit funcref table {} without a maximum",
        fork_tables::RESUME_TABLE_EXPORT
    )]
}

/// Validate the linked-frame descriptor and return its pointer width.
fn linked_frame_pointer_width(descriptor: &[u8]) -> Result<u8, String> {
    let size = abi::WPK_FORK_LINKED_FRAME_DESCRIPTOR_SIZE;
    if descriptor.len() != usize::from(size) {
        return Err(format!(
            "linked-frame descriptor has {} bytes, expected {size}",
            descriptor.len()
        ));
    }
    if descriptor[..4] != abi::WPK_FORK_LINKED_FRAME_FORMAT_MAGIC {
        return Err(String::from("linked-frame descriptor has invalid magic"));
    }
    let version = u16_at(descriptor, 4);
    if version != abi::WPK_FORK_LINKED_FRAME_FORMAT_VERSION {
        return Err(format!(
            "linked-frame descriptor version {version} is unsupported"
        ));
    }
    let declared_size = u16_at(descriptor, 6);
    if declared_size != size {
        return Err(format!(
            "linked-frame descriptor declares size {declared_size}, expected {size}"
        ));
    }
    let pointer_width = descriptor[8];
    if !abi::WPK_FORK_LINKED_FRAME_POINTER_WIDTHS.contains(&pointer_width) {
        return Err(format!(
            "linked-frame descriptor pointer width {pointer_width} is unsupported"
        ));
    }
    if descriptor[9] != abi::WPK_FORK_LINKED_FRAME_RECORD_ALIGNMENT {
        return Err(format!(
            "linked-frame descriptor alignment {} is unsupported",
            descriptor[9]
        ));
    }
    let flags = u16_at(descriptor, 10);
    if flags != abi::WPK_FORK_LINKED_FRAME_REQUIRED_FLAGS {
        return Err(format!(
            "linked-frame descriptor flags 0x{flags:x} do not equal required flags 0x{:x}",
            abi::WPK_FORK_LINKED_FRAME_REQUIRED_FLAGS
        ));
    }
    if Some(u32_at(descriptor, 12)) != abi::wpk_fork_linked_chunk_header_size(pointer_width)
        || Some(u32_at(descriptor, 16)) != abi::wpk_fork_linked_node_header_size(pointer_width)
    {
        return Err(format!(
            "linked-frame descriptor header sizes do not match its {pointer_width}-byte pointer width"
        ));
    }
    Ok(pointer_width)
}

/// Whether the module takes its frame storage and resume code from the host
/// (on-demand resume) instead of carrying them.
fn declares_fork_resume(facts: &ArtifactFacts) -> bool {
    facts
        .function_import_entries
        .iter()
        .any(|import| import.module == fork_resume::MODULE)
}

/// What is wrong with a module's claim of fork capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WrongClaim {
    Sections(usize),
    Bytes(usize),
    Version(u8),
    UnknownFlags(u8),
    /// It declares on-demand resume and does not claim it.
    NoOnDemandResume,
}

/// The fork capability flags that the module claims, or `None` without the
/// section.
///
/// WHY on-demand resume is outside `WPK_FORK_CAP_KNOWN_MASK`: that mask is
/// part of the program digest. The bit is a property of the extension, so a
/// program claims it only beside the declaration.
pub(crate) fn claimed_capabilities(facts: &ArtifactFacts) -> Result<Option<u8>, WrongClaim> {
    let capability = match &facts.fork_capabilities[..] {
        [] => return Ok(None),
        [capability] => capability,
        several => return Err(WrongClaim::Sections(several.len())),
    };
    let [version, flags] = capability[..] else {
        return Err(WrongClaim::Bytes(capability.len()));
    };
    if version != abi::WPK_FORK_CAPABILITIES_VERSION {
        return Err(WrongClaim::Version(version));
    }
    let on_demand = abi::WPK_FORK_CAP_ON_DEMAND_RESUME;
    let declares = declares_fork_resume(facts);
    let known = abi::WPK_FORK_CAP_KNOWN_MASK | if declares { on_demand } else { 0 };
    if flags & !known != 0 {
        return Err(WrongClaim::UnknownFlags(flags));
    }
    if declares && flags & on_demand == 0 {
        return Err(WrongClaim::NoOnDemandResume);
    }
    Ok(Some(flags))
}

fn capability_failure(facts: &ArtifactFacts) -> Option<String> {
    let section = abi::WPK_FORK_CAPABILITIES_SECTION;
    let required = abi::WPK_FORK_CAP_REQUIRED_FLAGS;
    Some(match claimed_capabilities(facts) {
        Ok(Some(flags)) if flags & required == required => return None,
        Ok(Some(flags)) => format!(
            "{section} flags 0x{flags:x} omit required activation-state safety flags 0x{required:x}"
        ),
        Ok(None) => format!("missing required {section} capability"),
        Err(WrongClaim::Sections(count)) => format!("has {count} {section} sections, expected exactly one"),
        Err(WrongClaim::Bytes(count)) => format!("{section} has {count} bytes, expected 2"),
        Err(WrongClaim::Version(version)) => format!("{section} version {version} is unsupported"),
        Err(WrongClaim::UnknownFlags(flags)) => format!("{section} has unknown flags 0x{flags:x}"),
        Err(WrongClaim::NoOnDemandResume) => format!(
            "{} requires the on-demand resume capability bit 0x{:x}",
            fork_resume::MODULE, abi::WPK_FORK_CAP_ON_DEMAND_RESUME
        ),
    })
}

fn unwind_transport_failures(facts: &ArtifactFacts, has_frames: bool) -> Vec<String> {
    let mut failures = Vec::new();
    let identity = format!(
        "{}.{}",
        abi::WPK_FORK_UNWIND_TAG_IMPORT_MODULE,
        abi::WPK_FORK_UNWIND_TAG_IMPORT_NAME
    );
    // Every instrumented frame catches the unwind tag, so a module with the
    // linked-frame imports must import it. Without frames, no code throws or
    // catches it and wasm-opt removes the import.
    match facts.tag_imports.get(&identity).map(Vec::as_slice) {
        None => {
            if has_frames {
                failures.push(format!(
                    "missing required private fork-unwind tag import {identity}"
                ));
            }
        }
        Some([tag]) => {
            if !tag.params.is_empty() || !tag.results.is_empty() {
                failures.push(format!(
                    "private fork-unwind tag {identity} must have an empty payload"
                ));
            }
        }
        Some(_) => failures.push(format!(
            "duplicate private fork-unwind tag import {identity}"
        )),
    }

    let section = abi::WPK_FORK_UNWIND_TRANSPORT_SECTION;
    let version = abi::WPK_FORK_UNWIND_TRANSPORT_VERSION;
    let arity = abi::WPK_FORK_UNWIND_TRANSPORT_PAYLOAD_ARITY;
    match facts.unwind_transport_descriptors.as_slice() {
        [] => failures.push(format!("missing required {section} descriptor")),
        [descriptor] => {
            if descriptor.as_slice() != [version, arity] {
                failures.push(format!("{section} must be [{version}, {arity}]"));
            }
        }
        descriptors => failures.push(format!(
            "has {} {section} descriptors, expected exactly one",
            descriptors.len()
        )),
    }
    failures
}

fn module_state_failures(descriptors: &[Vec<u8>], frame_pointer_width: Option<u8>) -> Vec<String> {
    let section = abi::WPK_FORK_MODULE_STATE_FORMAT_SECTION;
    let bytes = match descriptors {
        [] => return alloc::vec![format!("missing required {section} descriptor")],
        [bytes] => bytes,
        _ => {
            return alloc::vec![format!(
                "has {} {section} descriptors, expected exactly one",
                descriptors.len()
            )];
        }
    };
    let size = abi::WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE;
    if bytes.len() != usize::from(size) {
        return alloc::vec![format!(
            "{section} has {} bytes, expected {size}",
            bytes.len()
        )];
    }
    if bytes[..4] != abi::WPK_FORK_MODULE_STATE_FORMAT_MAGIC {
        return alloc::vec![format!("{section} has invalid magic")];
    }
    let version = u16_at(bytes, 4);
    let declared_size = u16_at(bytes, 6);
    let pointer_width = bytes[8];
    let alignment = bytes[9];
    let flags = u16_at(bytes, 10);
    let arena_version = u16_at(bytes, 12);
    let record_version = u16_at(bytes, 14);
    let root_word = u32_at(bytes, 16);
    let reserved = u32_at(bytes, 20);

    let mut failures = Vec::new();
    if version != abi::WPK_FORK_MODULE_STATE_FORMAT_VERSION {
        failures.push(format!("{section} version {version} is unsupported"));
    }
    if declared_size != size {
        failures.push(format!("{section} declares size {declared_size}"));
    }
    if !abi::WPK_FORK_MODULE_STATE_POINTER_WIDTHS.contains(&pointer_width) {
        failures.push(format!(
            "{section} pointer width {pointer_width} is unsupported"
        ));
    } else if let Some(expected) = frame_pointer_width.filter(|width| *width != pointer_width) {
        failures.push(format!(
            "{section} pointer width {pointer_width} does not match linked frames {expected}"
        ));
    }
    if alignment != abi::WPK_FORK_MODULE_STATE_RECORD_ALIGNMENT {
        failures.push(format!("{section} alignment {alignment} is unsupported"));
    }
    if flags != abi::WPK_FORK_MODULE_STATE_REQUIRED_FLAGS {
        failures.push(format!(
            "{section} flags 0x{flags:x} do not equal required flags 0x{:x}",
            abi::WPK_FORK_MODULE_STATE_REQUIRED_FLAGS
        ));
    }
    if arena_version != abi::WPK_FORK_MODULE_STATE_ARENA_VERSION {
        failures.push(format!(
            "{section} arena version {arena_version} is unsupported"
        ));
    }
    if record_version != abi::WPK_FORK_MODULE_STATE_RECORD_VERSION {
        failures.push(format!(
            "{section} record version {record_version} is unsupported"
        ));
    }
    if root_word != abi::WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET {
        failures.push(format!("{section} root word {root_word} is unsupported"));
    }
    if reserved != 0 {
        failures.push(format!("{section} reserved field is nonzero"));
    }
    failures
}

fn exception_codec_failures(descriptors: &[Vec<u8>]) -> Vec<String> {
    let section = abi::WPK_FORK_EXCEPTION_CODEC_SECTION;
    let bytes = match descriptors {
        [] => return alloc::vec![format!("missing required {section} descriptor")],
        [bytes] => bytes,
        _ => {
            return alloc::vec![format!(
                "has {} {section} descriptors, expected exactly one",
                descriptors.len()
            )];
        }
    };
    let header = usize::from(abi::WPK_FORK_EXCEPTION_CODEC_HEADER_SIZE);
    let record = usize::from(abi::WPK_FORK_EXCEPTION_CODEC_TAG_RECORD_SIZE);
    if bytes.len() < header {
        return alloc::vec![format!("{section} descriptor is truncated")];
    }
    let mut failures = Vec::new();
    if bytes[0] != abi::WPK_FORK_EXCEPTION_CODEC_VERSION {
        failures.push(format!("{section} version {} is unsupported", bytes[0]));
    }
    if bytes[1] != 0 || u16_at(bytes, 2) != 0 {
        failures.push(format!("{section} reserved fields are nonzero"));
    }
    let count = u32_at(bytes, 4);
    let expected_size = header as u64 + u64::from(count) * record as u64;
    if bytes.len() as u64 != expected_size {
        failures.push(format!(
            "{section} has {} bytes, expected {expected_size}",
            bytes.len()
        ));
        return failures;
    }

    let mut layouts = BTreeSet::new();
    for index in 0..count as usize {
        let offset = header + index * record;
        let ordinal = u32_at(bytes, offset);
        let layout_id = u32_at(bytes, offset + 4);
        if ordinal as usize != index {
            failures.push(format!(
                "{section} tag ordinal {ordinal} is noncanonical at {index}"
            ));
        }
        if layout_id > 0x7fff_ffff || layouts.contains(&layout_id) {
            failures.push(format!(
                "{section} layout id {layout_id} is invalid or duplicated"
            ));
        }
        layouts.insert(layout_id);
        // The remaining u32 fields are deliberately shape-neutral byte and
        // reference counts. Any tag payload is legal when the instrumenter can
        // emit its recursive reference recipe; the guard validates format, not
        // user shape.
    }
    failures
}

/// One record of an imported-globals or imported-tables descriptor.
struct ImportRecord {
    owner: u32,
    type_code: u8,
    flags: u8,
    module: String,
    name: String,
}

/// The shape shared by the imported-globals and imported-tables descriptors.
struct ImportRecipeFormat {
    section: &'static str,
    magic: [u8; 4],
    version: u16,
    header_size: u16,
    record_header_size: u16,
    known_flags: u8,
    known_type_codes: &'static [u8],
    /// "value" for globals, "element" for tables.
    type_noun: &'static str,
}

/// Decode the header and records, pushing format failures. Returns `None`
/// when the descriptor is too damaged to cross-check.
fn read_import_records(
    descriptors: &[Vec<u8>],
    format: &ImportRecipeFormat,
    failures: &mut Vec<String>,
) -> Option<Vec<ImportRecord>> {
    let section = format.section;
    let bytes = match descriptors {
        [] => {
            failures.push(format!("missing required {section} descriptor"));
            return None;
        }
        [bytes] => bytes,
        _ => {
            failures.push(format!(
                "has {} {section} descriptors, expected exactly one",
                descriptors.len()
            ));
            return None;
        }
    };
    let header = usize::from(format.header_size);
    if bytes.len() < header {
        failures.push(format!("{section} descriptor is truncated"));
        return None;
    }
    if bytes[..4] != format.magic {
        failures.push(format!("{section} has invalid magic"));
    }
    let version = u16_at(bytes, 4);
    if version != format.version {
        failures.push(format!("{section} version {version} is unsupported"));
    }
    if u16_at(bytes, 6) != format.header_size {
        failures.push(format!("{section} declares an invalid header size"));
    }
    let count = u32_at(bytes, 8);
    if u32_at(bytes, 12) != 0 {
        failures.push(format!("{section} reserved field is nonzero"));
    }

    let record_header = usize::from(format.record_header_size);
    let mut owners = BTreeSet::new();
    let mut records = Vec::new();
    let mut offset = header;
    for index in 0..count {
        if offset + record_header > bytes.len() {
            failures.push(format!("{section} record {index} header is truncated"));
            return None;
        }
        let record_size = u32_at(bytes, offset);
        let owner = u32_at(bytes, offset + 4);
        let type_code = bytes[offset + 8];
        let flags = bytes[offset + 9];
        let module_length = u32_at(bytes, offset + 12);
        let name_length = u32_at(bytes, offset + 16);
        let reserved_import_word = u32_at(bytes, offset + 20);
        let expected_size =
            record_header as u64 + u64::from(module_length) + u64::from(name_length);
        if u64::from(record_size) != expected_size
            || (record_size as usize) < record_header
            || offset as u64 + u64::from(record_size) > bytes.len() as u64
        {
            failures.push(format!("{section} record {index} has invalid bounds"));
            return None;
        }
        if owner == 0 || owners.contains(&owner) {
            failures.push(format!(
                "{section} record {index} has invalid or duplicated owner {owner}"
            ));
        }
        owners.insert(owner);
        if !format.known_type_codes.contains(&type_code) {
            failures.push(format!(
                "{section} record {index} has unknown {} type {type_code}",
                format.type_noun
            ));
        }
        if flags & !format.known_flags != 0 {
            failures.push(format!(
                "{section} record {index} has unknown flags 0x{flags:x}"
            ));
        }
        if u16_at(bytes, offset + 10) != 0 {
            failures.push(format!(
                "{section} record {index} reserved fields are nonzero"
            ));
        }
        // Format 2 reserves this word (zero): the import is identified by its
        // kind, module and name, which survive tools that drop or reorder
        // imports after instrumentation.
        if reserved_import_word != 0 {
            failures.push(format!(
                "{section} record {index} reserved import word is nonzero"
            ));
        }
        let names = offset + record_header;
        let module_end = names + module_length as usize;
        let name_end = module_end + name_length as usize;
        match (
            core::str::from_utf8(&bytes[names..module_end]),
            core::str::from_utf8(&bytes[module_end..name_end]),
        ) {
            (Ok(module), Ok(name)) => records.push(ImportRecord {
                owner,
                type_code,
                flags,
                module: module.to_string(),
                name: name.to_string(),
            }),
            _ => failures.push(format!("{section} record {index} contains invalid UTF-8")),
        }
        offset += record_size as usize;
    }
    if offset != bytes.len() {
        failures.push(format!("{section} has trailing bytes"));
    }
    Some(records)
}

/// Whether a reserved catalog export name is `<prefix><owner>` with a
/// canonical decimal owner that fits in 32 bits, exported once as `kind`.
fn malformed_catalog_exports(
    facts: &ArtifactFacts,
    prefix: &str,
    kind: ExternalKind,
) -> Vec<String> {
    let mut failures = Vec::new();
    for name in export_names_in_order(facts) {
        let Some(suffix) = name.strip_prefix(prefix) else {
            continue;
        };
        let canonical = !suffix.is_empty()
            && !suffix.starts_with('0')
            && suffix.bytes().all(|b| b.is_ascii_digit())
            && suffix
                .parse::<u64>()
                .is_ok_and(|owner| owner <= 0xffff_ffff);
        let entries = &facts.exports[name];
        if !canonical || entries.len() != 1 || entries[0].kind != kind {
            failures.push(format!(
                "{}{name}",
                match kind {
                    ExternalKind::Global => "malformed reserved fork global catalog export ",
                    _ => "malformed reserved fork table catalog export ",
                }
            ));
        }
    }
    failures
}

/// The globals each host Worker supplies to every instance itself: the
/// exception codec's, and the main program's that a side module shares. They
/// are not the module's state and have no imported-global recipe.
fn imported_global_needs_recipe(global: &GlobalImport) -> bool {
    let shared = global.module == continuation_library::MODULE
        && continuation_library::is_global(&global.name);
    let codec = global.module == abi::WPK_FORK_EXCEPTION_CODEC_IMPORT_MODULE
        && (global.name == abi::WPK_FORK_EXCEPTION_IMPORT_ACTIVATION
            || global.name == "__channel_base"
            // This immutable control address is reconstructed by each host
            // Worker from the ABI-defined process channel layout.
            || global.name == "__wpk_fork_module_state_table_generation_addr");
    !shared && !codec
}

const IMPORTED_GLOBAL_TYPE_CODES: &[u8] = &[
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F32,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_V128,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
];

fn imported_globals_failures(facts: &ArtifactFacts) -> Vec<String> {
    let section = abi::WPK_FORK_IMPORTED_GLOBALS_SECTION;
    let format = ImportRecipeFormat {
        section,
        magic: abi::WPK_FORK_IMPORTED_GLOBALS_MAGIC,
        version: abi::WPK_FORK_IMPORTED_GLOBALS_VERSION,
        header_size: abi::WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE,
        record_header_size: abi::WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
        known_flags: abi::WPK_FORK_IMPORTED_GLOBAL_KNOWN_FLAGS,
        known_type_codes: IMPORTED_GLOBAL_TYPE_CODES,
        type_noun: "value",
    };
    let mut failures = Vec::new();
    let Some(records) =
        read_import_records(&facts.imported_globals_descriptors, &format, &mut failures)
    else {
        return failures;
    };

    let imports = in_import_order(&facts.global_imports, |global| global.import_ordinal);
    let by_index: BTreeMap<u32, &GlobalImport> = imports
        .iter()
        .map(|global| (global.index, *global))
        .collect();
    let mut matched = BTreeSet::new();
    for record in &records {
        let owner = record.owner;
        let catalog_name = format!("{}{owner}", abi::WPK_FORK_GLOBAL_CATALOG_EXPORT_PREFIX);
        let catalog = match facts.exports.get(&catalog_name).map(Vec::as_slice) {
            Some([entry]) if entry.kind == ExternalKind::Global => entry,
            _ => {
                failures.push(format!(
                    "{section} owner {owner} lacks exactly one global catalog export {catalog_name}"
                ));
                continue;
            }
        };
        let Some(imported) = by_index
            .get(&catalog.index)
            .copied()
            .filter(|global| imported_global_needs_recipe(global))
        else {
            failures.push(format!(
                "{section} owner {owner} does not identify a reconstructible imported global"
            ));
            continue;
        };
        if imported.module != record.module
            || imported.name != record.name
            || imported.value_type.module_state_global_type_code() != Some(record.type_code)
            || imported.mutable != (record.flags & abi::WPK_FORK_IMPORTED_GLOBAL_FLAG_MUTABLE != 0)
            || imported.shared != (record.flags & abi::WPK_FORK_IMPORTED_GLOBAL_FLAG_SHARED != 0)
        {
            failures.push(format!(
                "{section} owner {owner} does not match its imported global declaration"
            ));
            continue;
        }
        if !matched.insert(imported.index) {
            failures.push(format!(
                "{section} repeats imported global index {}",
                imported.index
            ));
        }
    }
    for imported in &imports {
        if imported_global_needs_recipe(imported) && !matched.contains(&imported.index) {
            failures.push(format!(
                "{section} omits imported global {}.{} at index {}",
                imported.module, imported.name, imported.index
            ));
        }
    }
    failures.extend(malformed_catalog_exports(
        facts,
        abi::WPK_FORK_GLOBAL_CATALOG_EXPORT_PREFIX,
        ExternalKind::Global,
    ));
    failures
}

fn imported_table_needs_recipe(table: &TableImport) -> bool {
    !(table.module == continuation_library::MODULE
        && table.name == continuation_library::SITES_TABLE)
        && !abi::WPK_FORK_REQUIRED_TABLE_IMPORTS
            .iter()
            .any(|required| table.module == required.module && table.name == required.name)
}

const IMPORTED_TABLE_TYPE_CODES: &[u8] = &[
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
    abi::WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
];

/// Validate the pre-instantiation table-identity recipe one declaration at a
/// time.
///
/// WHY: the same import-object property may feed several Wasm table imports,
/// and an imported table may be shared by several module activations. Names
/// alone cannot prove which declaration owns which catalog export; the exact
/// table index makes that identity deterministic before any child
/// continuation executes.
fn imported_tables_failures(facts: &ArtifactFacts) -> Vec<String> {
    let section = abi::WPK_FORK_IMPORTED_TABLES_SECTION;
    let format = ImportRecipeFormat {
        section,
        magic: abi::WPK_FORK_IMPORTED_TABLES_MAGIC,
        version: abi::WPK_FORK_IMPORTED_TABLES_VERSION,
        header_size: abi::WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
        record_header_size: abi::WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
        known_flags: abi::WPK_FORK_IMPORTED_TABLE_KNOWN_FLAGS,
        known_type_codes: IMPORTED_TABLE_TYPE_CODES,
        type_noun: "element",
    };
    let mut failures = Vec::new();
    let Some(records) =
        read_import_records(&facts.imported_tables_descriptors, &format, &mut failures)
    else {
        return failures;
    };

    let imports = in_import_order(&facts.table_imports, |table| table.import_ordinal);
    let by_index: BTreeMap<u32, &TableImport> =
        imports.iter().map(|table| (table.index, *table)).collect();
    let mut matched = BTreeSet::new();
    for record in &records {
        let owner = record.owner;
        let catalog_name = format!("{}{owner}", abi::WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX);
        let catalog = match facts.exports.get(&catalog_name).map(Vec::as_slice) {
            Some([entry]) if entry.kind == ExternalKind::Table => entry,
            _ => {
                failures.push(format!(
                    "{section} owner {owner} lacks exactly one table catalog export {catalog_name}"
                ));
                continue;
            }
        };
        let Some(imported) = by_index
            .get(&catalog.index)
            .copied()
            .filter(|table| imported_table_needs_recipe(table))
        else {
            failures.push(format!(
                "{section} owner {owner} does not identify a reconstructible imported table"
            ));
            continue;
        };
        if imported.module != record.module
            || imported.name != record.name
            || imported.table.element.module_state_global_type_code() != Some(record.type_code)
            || imported.table.table64
                != (record.flags & abi::WPK_FORK_IMPORTED_TABLE_FLAG_TABLE64 != 0)
        {
            failures.push(format!(
                "{section} owner {owner} does not match its imported table declaration"
            ));
            continue;
        }
        if !matched.insert(imported.index) {
            failures.push(format!(
                "{section} repeats imported table index {}",
                imported.index
            ));
        }
    }
    for imported in &imports {
        if imported_table_needs_recipe(imported) && !matched.contains(&imported.index) {
            failures.push(format!(
                "{section} omits imported table {}.{} at index {}",
                imported.module, imported.name, imported.index
            ));
        }
    }
    failures.extend(malformed_catalog_exports(
        facts,
        abi::WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX,
        ExternalKind::Table,
    ));
    failures
}

fn activation_import_failures(facts: &ArtifactFacts) -> Vec<String> {
    let identity = format!(
        "{}.{}",
        abi::WPK_FORK_EXCEPTION_CODEC_IMPORT_MODULE,
        abi::WPK_FORK_EXCEPTION_IMPORT_ACTIVATION
    );
    // Optional when absent: only the exception codec reads it, and wasm-opt
    // removes it from modules whose codec code is unused.
    match facts.global_imports.get(&identity).map(Vec::as_slice) {
        None | Some([]) => Vec::new(),
        Some([global]) => {
            if global.value_type != crate::facts::ValueType::I32 || global.mutable {
                alloc::vec![format!(
                    "exception-codec activation import {identity} must be immutable i32"
                )]
            } else {
                Vec::new()
            }
        }
        Some(_) => alloc::vec![format!(
            "duplicate exception-codec activation import {identity}"
        )],
    }
}

fn table_import_failures(facts: &ArtifactFacts) -> Vec<String> {
    let mut failures = Vec::new();
    for requirement in abi::WPK_FORK_REQUIRED_TABLE_IMPORTS {
        let identity = format!("{}.{}", requirement.module, requirement.name);
        // Optional when absent (wasm-opt removes unused imports); exact when
        // present.
        match facts.table_imports.get(&identity).map(Vec::as_slice) {
            None | Some([]) => {}
            Some([actual]) => {
                let table = &actual.table;
                if table.element_type.code != expected_code(requirement.element, 4)
                    || table.table64 != requirement.table64
                    || table.minimum != requirement.minimum
                    || table.maximum != requirement.maximum
                {
                    failures.push(format!(
                        "ABI 43 fork-runtime table import {identity} has the wrong type or limits"
                    ));
                }
            }
            Some(_) => failures.push(format!(
                "duplicate ABI 43 fork-runtime table import {identity}"
            )),
        }
    }
    failures
}

fn static_root_catalog_failures(facts: &ArtifactFacts) -> Vec<String> {
    let section = abi::WPK_FORK_STATIC_ROOT_CATALOG_SECTION;
    let size = abi::WPK_FORK_STATIC_ROOT_CATALOG_HEADER_SIZE;
    let descriptor = match facts.static_root_descriptors.as_slice() {
        [] => return alloc::vec![format!("missing required {section} descriptor")],
        [descriptor] => descriptor,
        descriptors => {
            return alloc::vec![format!(
                "has {} {section} descriptors, expected exactly one",
                descriptors.len()
            )];
        }
    };
    if descriptor.len() != usize::from(size) {
        return alloc::vec![format!(
            "{section} has {} bytes, expected {size}",
            descriptor.len()
        )];
    }
    let mut failures = Vec::new();
    if descriptor[..4] != abi::WPK_FORK_STATIC_ROOT_CATALOG_MAGIC {
        failures.push(format!("{section} has invalid magic"));
    }
    let version = u16_at(descriptor, 4);
    if version != abi::WPK_FORK_STATIC_ROOT_CATALOG_VERSION {
        failures.push(format!("{section} version {version} is unsupported"));
    }
    if u16_at(descriptor, 6) != size {
        failures.push(format!("{section} declares an invalid header size"));
    }
    let count = u32_at(descriptor, 8);
    let export = abi::WPK_FORK_STATIC_ROOT_CATALOG_EXPORT;
    let table_index = match table_exports(facts, export).as_slice() {
        [index] => *index,
        _ => {
            failures.push(format!("missing exactly one table export {export}"));
            return failures;
        }
    };
    let table = facts.tables.get(table_index as usize);
    let Some(table) = table.filter(|_| table_index >= facts.imported_table_count) else {
        failures.push(format!("{export} must export a module-local table"));
        return failures;
    };
    if table.element_type.code != ANYREF
        || table.table64
        || table.minimum != u64::from(count)
        || table.maximum != Some(u64::from(count))
    {
        failures.push(format!(
            "{export} must be a fixed table32 anyref catalog of length {count}"
        ));
    }
    failures
}
