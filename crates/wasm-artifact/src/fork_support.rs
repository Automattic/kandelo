//! What a file has of the support for `fork`.
//!
//! Each tool that builds, installs or caches a file asks this one question:
//! `cargo xtask build-deps` as a library, and the shell scripts through
//! `wasm-fork-instrument --fork-support` (`scripts/wasm-artifact-guards.sh`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_program_abi::abi;

use crate::facts::ArtifactFacts;
use crate::fork_contract::{claimed_capabilities, describe_facts_fork_contract_failures};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForkSupport {
    /// An object that is not linked. It is instrumented after the link.
    Object,
    /// It has nothing of it and does not need it.
    None,
    /// It needs it and has nothing of it.
    Missing,
    /// It has some of it, but not what this version of Kandelo needs.
    Incomplete,
    Complete,
}

impl ForkSupport {
    /// The first line that `wasm-fork-instrument --fork-support` prints.
    pub fn word(self) -> &'static str {
        match self {
            ForkSupport::Object => "object",
            ForkSupport::None => "none",
            ForkSupport::Missing => "missing",
            ForkSupport::Incomplete => "incomplete",
            ForkSupport::Complete => "complete",
        }
    }
}

/// What the file has, and why that is not enough if it is
/// [`ForkSupport::Missing`] or [`ForkSupport::Incomplete`].
pub fn fork_support(facts: &ArtifactFacts) -> (ForkSupport, Vec<String>) {
    let mut failures = Vec::new();
    let support = if facts.has_fork_artifact_surface() {
        failures = describe_facts_fork_contract_failures(facts);
        // A wrong claim is a failure of the contract, which names it.
        let flags = claimed_capabilities(facts).ok().flatten();
        if facts.is_relocatable && flags.is_some_and(|flags| flags & abi::KANDELO_FORK_CAP_SIDE_ENTRY == 0) {
            failures.push(format!(
                "{} omits the side-entry capability: a program that forks could not enter this \
                 side module",
                abi::KANDELO_FORK_CAPABILITIES_SECTION
            ));
        }
        ForkSupport::Incomplete
    } else if facts.is_relocatable_object {
        return (ForkSupport::Object, failures);
    } else {
        let why = if facts.imports_kernel_fork {
            "imports kernel.kernel_fork"
        } else if facts.function_imports.contains_key("env.fork") {
            "imports env.fork"
        } else if facts.is_relocatable {
            // Any program may load it, so also one that forks.
            "is a side module"
        } else {
            return (ForkSupport::None, failures);
        };
        failures.push(format!("{why} and was not prepared with wasm-fork-instrument"));
        ForkSupport::Missing
    };
    if facts.misplaced_dylink {
        failures.push("its dylink.0 section must be the first section and the only one of that name".into());
    }
    if failures.is_empty() { (ForkSupport::Complete, failures) } else { (support, failures) }
}
