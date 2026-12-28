//! The `env` imports a program may carry.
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

/// What to say, after its name, of a program that imports from `env` what no
/// host supplies, whether it would use it or not: an engine links all or
/// nothing. A shared library gets its imports from the program and other
/// libraries, and a WASI program has an interface of its own: neither is asked.
pub fn needs(facts: &ArtifactFacts) -> Option<String> {
    const NAMED: usize = 3;
    if facts.is_relocatable || facts.is_relocatable_object
        || facts.import_descriptors.iter().any(|import| import.module == WASI_MODULE)
    {
        return None;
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
