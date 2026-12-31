//! The artifact policy: whether a given WebAssembly artifact may run under a
//! given kernel.
//!
//! This is the question asked on **every `exec`**, on every process launch, and
//! at every point the resolver picks a binary. It is deliberately a *report*
//! rather than a boolean: a refusal that cannot say what was wrong turns a
//! rebuildable staleness into an unexplained failure, and the platform contract
//! asks for truthful failure over convenient illusion.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::facts::{read_artifact_facts, ArtifactFacts};

/// What an artifact is being judged against.
///
/// Every field is optional in the sense that a `None`/empty value means "do not
/// ask this question". A caller that knows less — a resolver that has no live
/// kernel to name an epoch, say — asks fewer questions rather than a weaker
/// version of the same one.
/// What to say of a program whose ABI contract is not the kernel's, after its
/// name.
pub const OTHER_CONTRACT: &str = "was built for another version of Kandelo (its program ABI has the \
    same number but not the same contents). Build it again, or install a current copy.";
/// What to say of a file without an ABI contract, after its name.
pub const NO_CONTRACT: &str = "has no digest of the program ABI it was built for (section \
    kandelo.abi.contract). Was it stripped? Build it again with Kandelo's SDK, and keep that section.";

/// Why the ABI contract of `module` is not `expected`, to say after its name.
///
/// WHY a file without one is refused: the ABI's number alone can stay the same
/// while its contents change, and a name that a program declares and the kernel
/// does not look for would be passed over in silence.
pub fn contract_failure(module: &[u8], expected: &[u8]) -> Option<&'static str> {
    match crate::facts::read_custom_section(module, crate::ABI_CONTRACT_SECTION) {
        None => Some(NO_CONTRACT),
        Some(actual) => (!digests_equal(actual, expected)).then_some(OTHER_CONTRACT),
    }
}

/// Why `module`, which names the ABI version `built_for`, does not belong to
/// this version of Kandelo, to say after its name.
pub fn version_failure(module: &[u8], built_for: Option<i32>, contract: Option<&[u8]>) -> Option<String> {
    let abi = wasm_posix_program_abi::ABI_VERSION;
    match built_for {
        Some(built_for) if i64::from(built_for) != i64::from(abi) => Some(format!(
            "was built for another version of Kandelo (program ABI {built_for}, this one has {abi}). \
             Build it again, or install a current copy."
        )),
        _ => contract.and_then(|contract| contract_failure(module, contract)).map(String::from),
    }
}

#[derive(Debug, Default, Clone)]
pub struct ArtifactPolicy<'a> {
    /// The ABI epoch the artifact must declare, when the caller knows it.
    pub expected_abi: Option<u32>,
    /// The 32-byte program digest (`ABI_VERSION` plus the snapshot's program
    /// surface; see `xtask` `local_abi_identity`).
    ///
    /// WHY this exists beside `expected_abi`: the ABI *number* can be identical
    /// across a structural change that regenerated the snapshot, so the number
    /// alone cannot catch a guest built against a different contract.
    pub expected_abi_contract_digest: Option<&'a [u8]>,
    pub required_exports: &'a [&'a str],
    pub forbidden_exports: &'a [&'a str],
    /// Whether the file may have a start section, which no program of Kandelo has
    /// ([`crate::fork_contract::start_failure`]). Kandelo's kernel has one: its
    /// instances share one memory from the start, and wasm-ld's guard lets the
    /// first one fill it.
    pub allows_start_section: bool,
    /// Whether *any* fork-instrumentation surface is itself a failure, used for
    /// artifacts that must be free of the transform.
    pub forbid_fork_instrumentation: bool,
    /// Whether to judge the full fork-artifact contract
    /// ([`crate::fork_contract`]).
    pub fork_contract: ForkContractCheck,
}

/// When the full fork-artifact contract is judged.
///
/// The contract applies to a module that carries fork surface or imports
/// `kernel.kernel_fork`; this chooses whether the policy asks at all.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ForkContractCheck {
    /// Do not judge it.
    #[default]
    Skip,
    /// Judge it unless the module is an unlinked relocatable object, which
    /// has not been instrumented yet.
    UnlessRelocatableObject,
    /// Judge it.
    Always,
}

/// The verdict, separating hard failures from rollout warnings.
///
/// Warnings are returned rather than printed because whether a missing marker
/// is worth a console line is a host decision, and because a decision made
/// inside a `no_std` library cannot be un-made by its caller.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ArtifactPolicyReport {
    pub failures: Vec<String>,
    pub warnings: Vec<String>,
    /// The policy named an ABI epoch and the artifact declares none.
    pub abi_marker_missing: bool,
    /// The ABI epoch the artifact declares.
    pub declared_abi: Option<i32>,
}

impl ArtifactPolicyReport {
    pub fn is_acceptable(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Judge an artifact's bytes against a policy.
///
/// Walks the container once and answers every question from that one fact set.
pub fn describe_artifact_policy_failures(
    bytes: &[u8],
    policy: &ArtifactPolicy<'_>,
) -> ArtifactPolicyReport {
    let facts = match read_artifact_facts(bytes) {
        Ok(facts) => facts,
        Err(error) => {
            return ArtifactPolicyReport {
                failures: alloc::vec![error.0],
                ..ArtifactPolicyReport::default()
            };
        }
    };
    describe_facts_policy_failures(bytes, &facts, policy)
}

/// Judge an artifact whose facts have already been read.
///
/// Separated so a caller that needs both the facts and the verdict — the
/// instrumenter, or a resolver reporting details — walks the container once.
pub fn describe_facts_policy_failures(
    bytes: &[u8],
    facts: &ArtifactFacts,
    policy: &ArtifactPolicy<'_>,
) -> ArtifactPolicyReport {
    describe_facts_policy_failures_with_extensions(
        bytes, facts, policy, crate::program_extensions::IMPLEMENTED,
    )
}

/// A selected backend names its implemented required interfaces. Default
/// artifact, resolver and image policy continue to use IMPLEMENTED above.
/// This grants no process membership or launch authority.
pub fn describe_facts_policy_failures_with_extensions(
    bytes: &[u8],
    facts: &ArtifactFacts,
    policy: &ArtifactPolicy<'_>,
    supported: &[&str],
) -> ArtifactPolicyReport {
    let mut report = ArtifactPolicyReport::default();

    if facts.contains_legacy_asyncify {
        report.failures.push(String::from("contains asyncify_"));
    }

    let declared_abi = crate::read_abi_version(bytes);
    if let Some(expected) = policy.expected_abi {
        match declared_abi {
            None => report.warnings.push(String::from(
                "artifact lacks an __abi_version export — legacy binary predates the ABI \
                 marker rollout. Rebuild against the current glue (channel_syscall.c) to \
                 pick up the check. See docs/abi-versioning.md.",
            )),
            Some(declared) if declared as i64 != i64::from(expected) => report
                .failures
                .push(format!("ABI {declared}, expected {expected}")),
            Some(_) => {}
        }
    }

    // A program for WASI names no ABI version, and has no contract either.
    if let (Some(expected), Some(_)) = (policy.expected_abi_contract_digest, declared_abi) {
        let failure = contract_failure(bytes, expected);
        report.failures.extend(failure.map(|failure| format!("the program {failure}")));
    }

    let missing: Vec<&str> = policy
        .required_exports
        .iter()
        .copied()
        .filter(|name| !facts.exports.contains_key(*name))
        .collect();
    if !missing.is_empty() {
        report
            .failures
            .push(format!("missing required exports: {}", missing.join(", ")));
    }
    let forbidden: Vec<&str> = policy
        .forbidden_exports
        .iter()
        .copied()
        .filter(|name| facts.exports.contains_key(*name))
        .collect();
    if !forbidden.is_empty() {
        report.failures.push(format!(
            "forbidden exports present: {}",
            forbidden.join(", ")
        ));
    }

    report
        .failures
        .extend(crate::program_extensions::describe_failures(facts, supported));

    let has_fork_surface = facts.has_fork_artifact_surface();
    report.abi_marker_missing = policy.expected_abi.is_some() && declared_abi.is_none();
    report.declared_abi = declared_abi;

    // The fork capability bits name an ABI-epoch contract. Without the marker,
    // copied capability metadata could make a previous epoch's transform look
    // safe to this one.
    if let Some(expected) = policy.expected_abi {
        if has_fork_surface && declared_abi.is_none() {
            report.failures.push(format!(
                "ABI {expected} fork artifact is missing __abi_version; the \
                 activation-state capability epoch cannot be verified"
            ));
        }
    }

    if policy.forbid_fork_instrumentation && has_fork_surface {
        // The epoch is read from the policy rather than written as a literal so
        // this names the epoch whose fork contract the artifact was measured
        // against. A hardcoded number silently keeps naming the old one after a
        // bump, telling whoever reads the failure that a stale artifact belongs
        // to an epoch nobody is running.
        // ALWAYS this build's epoch, never the caller's `expected_abi`.
        //
        // The surface being recognized here is defined by the requirement
        // tables compiled into THIS binary (`KANDELO_FORK_REQUIRED_*`). A caller
        // asking "is this artifact ABI 12?" does not change which contract's
        // metadata was found, so naming 12 would assert something false: that
        // the reader recognized ABI 12 fork surface, which it has no tables to
        // recognize.
        let epoch = wasm_posix_program_abi::ABI_VERSION.to_string();
        report.failures.push(format!(
            "contains ABI {epoch} wasm-fork-instrument metadata, imports, or exports"
        ));
    }

    // A WASI program has no threads and no fork, and other toolchains make it.
    if !has_fork_surface && !policy.allows_start_section && !facts.is_relocatable_object && !crate::host_imports::is_wasi(facts) {
        report.failures.extend(crate::fork_contract::start_failure(facts).map(|why| format!("the program cannot run: {why}")));
    }

    let judge_contract = match policy.fork_contract {
        ForkContractCheck::Skip => false,
        ForkContractCheck::UnlessRelocatableObject => !facts.is_relocatable_object,
        ForkContractCheck::Always => true,
    };
    if judge_contract && (has_fork_surface || facts.imports_kernel_fork) {
        let contract = crate::fork_contract::describe_facts_fork_contract_failures(facts);
        if !contract.is_empty() {
            report.failures.extend(contract);
            report.failures.push(String::from(
                "Fork instrumentation is versioned but not stable across Kandelo releases. \
                 Rebuild user-built forking programs with the current Kandelo SDK, or install \
                 a compatible package update. Automatic re-instrumentation is unavailable.",
            ));
        }
    }

    report
}

/// Fixed-shape comparison of two ABI-contract digests.
fn digests_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut differing = 0u8;
    for (x, y) in a.iter().zip(b) {
        differing |= x ^ y;
    }
    differing == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_module() -> Vec<u8> {
        alloc::vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]
    }

    #[test]
    fn non_wasm_bytes_are_a_failure_not_a_panic() {
        let report = describe_artifact_policy_failures(b"#!/bin/sh\n", &ArtifactPolicy::default());
        assert!(!report.is_acceptable());
        assert_eq!(report.failures, alloc::vec!["not a WebAssembly module"]);
    }

    #[test]
    fn an_uninstrumented_module_passes_an_empty_policy() {
        let report = describe_artifact_policy_failures(&empty_module(), &ArtifactPolicy::default());
        assert!(report.is_acceptable(), "{:?}", report.failures);
    }

    #[test]
    fn a_missing_abi_marker_warns_rather_than_failing() {
        let policy = ArtifactPolicy {
            expected_abi: Some(44),
            ..ArtifactPolicy::default()
        };
        let report = describe_artifact_policy_failures(&empty_module(), &policy);
        assert!(report.is_acceptable(), "{:?}", report.failures);
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("__abi_version"));
    }

    #[test]
    fn a_start_section_must_be_allowed() {
        // A function without parameters or results, which is the start.
        let module = [&empty_module()[..], &[1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0, 8, 1, 0, 10, 4, 1, 2, 0, 0x0b]].concat();
        for allows_start_section in [false, true] {
            let policy = ArtifactPolicy { allows_start_section, ..ArtifactPolicy::default() };
            let report = describe_artifact_policy_failures(&module, &policy);
            assert_eq!(report.is_acceptable(), allows_start_section, "{:?}", report.failures);
        }
    }

    #[test]
    fn required_exports_are_reported_by_name() {
        let policy = ArtifactPolicy {
            required_exports: &["_start", "memory"],
            ..ArtifactPolicy::default()
        };
        let report = describe_artifact_policy_failures(&empty_module(), &policy);
        assert_eq!(
            report.failures,
            alloc::vec!["missing required exports: _start, memory"]
        );
    }

    #[test]
    fn digest_comparison_rejects_a_different_length() {
        assert!(digests_equal(&[1, 2, 3], &[1, 2, 3]));
        assert!(!digests_equal(&[1, 2, 3], &[1, 2, 4]));
        assert!(!digests_equal(&[1, 2, 3], &[1, 2]));
        assert!(digests_equal(&[], &[]));
    }
}
