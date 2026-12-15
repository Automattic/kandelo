//! The kernel's lock and wake-word module, compiled standalone so loom can
//! model-check it. The source of truth is runtime-core.
#[path = "../../../../crates/runtime-core/src/kernel_sync/mod.rs"]
pub mod kernel_sync;
