//! Whether a WebAssembly file may be served under the name it was asked for.

use wasm_artifact::ForkContractCheck;
use wasm_artifact::policy::{ArtifactPolicy, describe_artifact_policy_failures};
use wasm_posix_shared::ABI_VERSION;
use wasm_posix_shared::abi::HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS;

use crate::index::ForkInstrumentation;

const PROGRAM_EXPORTS: &[&str] = &["__abi_version", "_start"];

const LEGACY_KERNEL_EXEC_EXPORTS: &[&str] = &[
    "kernel_exec_prepare",
    "kernel_exec_setup",
    "kernel_exec_setup_for_thread",
    "kernel_execve",
    "kernel_execveat",
];

/// Whether the policy reads the file at all.
///
/// It judges every `.wasm` file except a library's declared side modules. A
/// side module has no `_start`, and its grouped variant requires extensions
/// only a grouped Worker supplies; the loader that maps it judges it. A
/// program's own run-time file named `.wasm` is a helper executable and stays
/// judged.
pub(crate) fn applies(rel_path: &str, side_module: bool) -> bool {
    rel_path.ends_with(".wasm") && !side_module
}

/// Why `bytes` may not be served as `rel_path`, or nothing.
///
/// An image's declared kernel ABI is not judged here: the kernel refuses a
/// mismatched image when it loads it.
pub(crate) fn failures(bytes: &[u8], rel_path: &str, fork: Option<ForkInstrumentation>) -> Vec<String> {
    // Vite's build input names the local build's own tree.
    let name = rel_path.strip_prefix(crate::SOURCE_ONLY_TREE)
        .and_then(|name| name.strip_prefix('/')).unwrap_or(rel_path);
    let kernel = name == "kernel.wasm";
    let fork_disabled = fork == Some(ForkInstrumentation::Disabled);
    let policy = ArtifactPolicy {
        expected_abi: Some(ABI_VERSION),
        required_exports: if kernel {
            HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS
        } else if name.starts_with("programs/") {
            PROGRAM_EXPORTS
        } else {
            &[]
        },
        forbidden_exports: if kernel { LEGACY_KERNEL_EXEC_EXPORTS } else { &[] },
        // Beside the kernel lie modules that hosts run themselves, each once in a
        // memory of its own. Programs and test programs lie in directories.
        allows_start_section: !name.contains('/'),
        forbid_fork_instrumentation: fork_disabled,
        fork_contract: if fork_disabled {
            ForkContractCheck::Skip
        } else {
            ForkContractCheck::UnlessRelocatableObject
        },
        ..ArtifactPolicy::default()
    };
    describe_artifact_policy_failures(bytes, &policy).failures
}
