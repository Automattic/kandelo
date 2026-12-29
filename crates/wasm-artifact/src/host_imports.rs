//! What a program may ask of its host: the `env` imports, and its memory.
//!
//! WHY: before ABI 47 the SDK linked with `--allow-undefined`, and the host
//! filled every unknown `env` function with one that failed when it was
//! called. A program that needed a function Kandelo lacks therefore started
//! and crashed later. Executables now link against the allowance generated
//! from the same list (`HOST_ENV_IMPORTS`), and one that imports anything else
//! is refused before it runs.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_program_abi::abi::{self, HostEnvImportKind};
use wasm_posix_program_abi::program_extensions::memory_group_v3 as memory_group;

use crate::facts::{ArtifactFacts, DescriptorKind};

const WASI_MODULE: &str = "wasi_snapshot_preview1";

/// What every host supplies to a program from `env`, by name and kind: the
/// declared list, and what fork instrumentation adds after linking.
pub fn provided() -> impl Iterator<Item = (&'static str, DescriptorKind)> {
    let env = |module: &str| module == "env";
    abi::HOST_ENV_IMPORTS
        .iter()
        .map(|import| (import.name, match import.kind {
            HostEnvImportKind::Function => DescriptorKind::Function,
            HostEnvImportKind::Memory => DescriptorKind::Memory,
            HostEnvImportKind::Global => DescriptorKind::Global,
            HostEnvImportKind::Table => DescriptorKind::Table,
            HostEnvImportKind::Tag => DescriptorKind::Tag,
        }))
        .chain(abi::WPK_FORK_REQUIRED_IMPORTS.iter()
            .filter(move |import| env(import.module))
            .map(|import| (import.name, DescriptorKind::Function)))
        .chain(abi::WPK_FORK_REQUIRED_TABLE_IMPORTS.iter()
            .filter(move |import| env(import.module))
            .map(|import| (import.name, DescriptorKind::Table)))
        .chain(abi::WPK_FORK_GLOBAL_IMPORTS.iter()
            .filter(move |import| env(import.module))
            .map(|import| (import.name, DescriptorKind::Global)))
        .chain((abi::WPK_FORK_UNWIND_TAG_IMPORT_MODULE == "env")
            .then_some((abi::WPK_FORK_UNWIND_TAG_IMPORT_NAME, DescriptorKind::Tag)))
        // Only a module with boundary functions (fork sinks) imports it, so it
        // is not among the required imports.
        .chain([(abi::WPK_FORK_BOUNDARY_IMPORT, DescriptorKind::Function)])
}

/// What to say, after its name, of a program that no host can run although it is
/// whole: it imports from `env` what none supplies, whether it would use it or
/// not (an engine links all or nothing), or it is a WASI program whose memory
/// the kernel cannot reach. A shared library gets its imports from the program
/// and other libraries, and a WASI program has an interface of its own: neither
/// is asked for its imports.
pub fn refusal(facts: &ArtifactFacts) -> Option<String> {
    const NAMED: usize = 3;
    if facts.is_relocatable || facts.is_relocatable_object {
        return None;
    }
    let imports = |module: &str| facts.import_descriptors.iter().any(|import| import.module == module);
    if imports(WASI_MODULE) {
        let imported = facts.import_descriptors.iter().filter(|import| import.kind == DescriptorKind::Memory);
        return if imports(memory_group::MODULE) {
            Some("is a WASI program, which cannot be in a memory group.".into())
        } else if facts.memory_pointer_widths.len() > imported.count() {
            Some("is a WASI program with a memory of its own, which the kernel cannot reach. Build it \
                  again with --import-memory.".into())
        } else {
            None
        };
    }
    let missing: Vec<String> = facts.import_descriptors.iter()
        .filter(|import| import.module == "env"
            && !provided().any(|(name, kind)| name == import.name && kind == import.kind))
        .map(|import| match import.kind {
            DescriptorKind::Function => format!("env.{}", import.name),
            kind => format!("env.{} (a {})", import.name, kind.name()),
        })
        .collect();
    let more = match missing.len() {
        0 => return None,
        count if count > NAMED => format!(" and {} more", count - NAMED),
        _ => String::new(),
    };
    Some(format!(
        "needs {}{more}, which this version of Kandelo does not provide. Build it again, or \
         install a current copy.",
        missing[..missing.len().min(NAMED)].join(", "),
    ))
}
