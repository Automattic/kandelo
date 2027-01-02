//! The single authority for reading a WebAssembly artifact and judging it
//! against the ABI epoch.
//!
//! # Why this crate exists
//!
//! *May this artifact run under this kernel?* is asked by the kernel before
//! `exec` (`crates/runtime-core/src/exec_target.rs`), by the image builder
//! (`crates/runtime-core/src/image_policy.rs`), by the package tools
//! (`crates/artifact-resolver`, `cargo xtask artifact-policy`), and by a
//! JavaScript host for a program that it has as bytes and for each shared
//! library that a program loads ([`library`]). Several readers of one
//! format drift: an artifact can then pass the gate that ran and fail the one
//! that did not. So this crate is `no_std + alloc`, and answers all of them.
//! JavaScript reaches it as a Wasm module that the kernel carries
//! (`crates/wasm-reader`, [`host_facts`]).
//!
//! One reader is left beside it: `crates/fork-instrument/src/contract_inventory.rs`
//! reads the ABI marker by its exact instructions, and the imports that a link
//! should have resolved, for the build tools.
//!
//! # The fork-artifact contract
//!
//! [`fork_contract`] judges the `kandelo_fork` descriptor formats and their
//! cross-module invariants, and [`fork_support`] whether a file needs them.

#![cfg_attr(any(target_arch = "wasm32", target_arch = "wasm64"), no_std)]

extern crate alloc;

mod abi_contract;
mod explicit_start;
pub mod condense;
pub use abi_contract::stamp as stamp_abi_contract;
pub use explicit_start::with_explicit_start;

pub mod facts;
pub mod fork_contract;
pub mod fork_support;
#[cfg(feature = "grouped-memory")]
pub mod grouped_memory;
pub mod host_facts;
pub mod host_imports;
pub mod launch_facts;
pub mod library;
pub mod loading;
pub mod original_program;
pub mod policy;
pub mod policy_surface;
pub mod program_extensions;

pub use facts::{
    detect_pointer_width, is_wasm_module, read_artifact_facts, read_custom_section, read_heap_base,
    read_i32_const_export, ArtifactFacts, FactsError, Signature, ValueType,
};
pub use policy::{describe_artifact_policy_failures, ArtifactPolicy, ForkContractCheck};

/// The custom section carrying the 32-byte ABI-contract digest.
///
/// The digest binds `ABI_VERSION` plus the program surface of
/// `abi/snapshot.json`, so a guest built against a different program surface
/// is caught even when the ABI *number* matches, and a kernel-host-only change
/// does not invalidate it.
pub const ABI_CONTRACT_SECTION: &str = "kandelo.abi.contract";

/// The custom section carrying the 32-byte content-addressed build key a
/// locally-built artifact was produced under.
///
/// Sibling of [`ABI_CONTRACT_SECTION`]: the local-build engine appends both at
/// cache-store time (`tools/xtask/src/build_stamp.rs`), and
/// `cargo xtask verify-fresh` compares this one against the key the current
/// source tree resolves to, so a stale mirror fails loud independently of the
/// ABI version.
///
/// It is declared here, beside its sibling, so a Rust reader of artifacts can
/// take the name from one place instead of spelling it again; a section name
/// spelled separately by each reader is the drift this crate exists to stop.
/// (`tools/xtask/src/build_stamp.rs` still declares its own copy.) An artifact
/// that carries NEITHER stamp was staged by hand rather than built by the
/// engine -- a different fact from being stale, and one a reader has to be
/// told apart from it.
pub const BUILD_KEY_SECTION: &str = "kandelo.build.key";

/// Read an artifact's declared ABI epoch, or `None` when it predates the
/// `__abi_version` marker rollout.
pub fn read_abi_version(bytes: &[u8]) -> Option<i32> {
    facts::read_i32_const_export(bytes, "__abi_version")
}

/// Read an artifact's declared pthread slot count, or `None` when it predates
/// the declaration and should take the host default.
pub fn read_thread_slot_declaration(bytes: &[u8]) -> Option<i32> {
    facts::read_i32_const_export(
        bytes,
        wasm_posix_program_abi::abi::THREAD_SLOT_DECL_EXPORT,
    )
}
