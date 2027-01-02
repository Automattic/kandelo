//! Engine-agnostic POSIX runtime for Kandelo.
//!
//! This crate holds every POSIX subsystem module and the `HostIO` capability
//! trait (re-exported as `HostCapabilities`). `crates/kernel` is the thin Wasm
//! FFI shell that depends on this crate; `crates/host-wasmtime` (a later phase)
//! will depend on it directly.
#![cfg_attr(any(target_arch = "wasm32", target_arch = "wasm64"), no_std)]
#![cfg_attr(target_arch = "wasm64", feature(simd_wasm64))]
#![feature(allocator_ext)]
// Rust 1.102 stabilized `#[optimize]`, which older compilers gate. Naming the
// feature lets both build the kernel, such as the Rust release in Homebrew.
#![feature(optimize_attribute)]
#![allow(stable_features)]
#![cfg_attr(
    all(any(target_arch = "wasm32", target_arch = "wasm64"), target_feature = "atomics"),
    feature(stdarch_wasm_atomic_wait)
)]

extern crate alloc;
extern crate kandelo_shared;
// Test support files are shared with the tests outside this crate.
#[cfg(test)]
extern crate self as runtime_core;

pub mod audio;
pub mod block_source;
pub mod blocked_call;
pub mod blocked_retry;
pub mod channel_record_decode;
pub mod channel_result;
pub mod channel_scratch;
pub mod clipboard;
pub mod console_device;
pub mod cpu_time;
pub mod credentials;
mod crc32c;
pub mod descriptor_backing;
pub mod exchange;
pub mod devfs;
mod metadata_budget;
mod inline_list;
mod io_buffer;
pub mod page_cache;
pub use inline_list::InlineList;
pub use io_buffer::{IoBuffer, IoDeque};
mod io_owner;
pub use io_owner::IoBox;
mod prepared_map;
pub use prepared_map::PreparedMap;
pub mod dri;
pub mod epoll;
pub mod entropy_read;
pub mod exec_request;
pub mod exec_target;
mod group_layout;
pub mod group_place;
mod group_room;
#[cfg(test)]
mod group_test_host;
pub mod program_control;
pub mod program_start;
pub mod thread_create;
pub mod thread_slots;
pub mod executable_backing;
pub mod fd;
pub mod fifo;
mod filesystem_tree;
pub mod fork;
pub mod fork_start;
pub mod framebuffer;
pub mod file_metadata;
pub mod fs_changes;
mod vfs_events;
pub mod guest_ptr;
pub mod guest_recvmsg;
pub mod guest_request;
pub mod host_process_failure;
pub mod host_request;
pub mod hostdir;
pub mod image_build_determinism;
pub mod image_policy;
pub mod image_reader;
pub mod input;
pub mod ipc;
pub mod ipc_wire;
pub mod kernel_file_mapping;
pub mod kernel_memory;
pub mod private_mapping;
pub mod kifs_v3;
pub mod klogctl;
pub mod kmsg;
pub mod kmsg_device;
pub mod side_module_variant;
pub mod linked_libraries;
pub mod lock;
pub mod host_input;
pub mod host_names;
pub mod computer_report;
pub mod computer_request;
pub mod memory;
pub mod memory_group;
pub mod memgroup;
pub mod grouped_exec;
pub mod group_memory_change;
pub mod mouse;
pub mod mqueue;
pub mod msghdr;
pub mod libraries;
pub mod listeners;
pub mod net_stream;
pub mod netif;
pub mod netlink;
pub mod ofd;
pub mod outside_pipes;
pub mod owned_resource;
pub mod owner_program;
pub mod overlay_activation;
pub mod storage_digest;
pub mod positioned_storage;
pub mod ports;
pub mod path;
pub mod complete_copy;
pub mod computer_start;
pub mod pipe;
pub mod process;
pub mod process_layout;
pub mod process_table;
pub mod group_operation;
pub mod group_completion;
pub mod process_wire;
pub mod device_deadline;
pub mod process_timers;
pub mod device_id;
pub mod device_notice;
pub mod program_preparation;
pub mod procfs;
pub mod procfs_computer;
pub mod psync;
pub mod readiness_request;
pub mod pty;
pub mod resolved;
pub mod rootfs;
pub mod saved_computer;
mod verified_read_cache;
pub mod scratch_alloc;
pub mod sdef;
pub mod seal;
pub mod session;
pub mod signal;
pub mod socket;
pub mod spawn;
pub mod startup;
pub mod syscalls;
pub mod sysfs;
pub mod terminal;
pub mod tmpfs;
#[cfg(test)]
pub(crate) mod test_fixtures;
pub mod unix_socket;
pub mod wait_child;
pub mod wait_epoll;
pub mod wait_park;
pub mod wait_queue;
pub mod wait_retry;
pub mod wait_signal;
pub mod syscall_restart;
pub mod syscall_counts;
pub mod syscall_trace;
pub mod wakeup;
#[cfg(feature = "direct-entry")]
pub mod kernel_sync;
#[cfg(feature = "direct-entry")]
pub mod sleepq;
#[cfg(feature = "direct-entry")]
pub mod direct_sleep;
pub mod xattr;
pub mod worker_left;
pub mod writeback_loss;
pub mod zip;
mod zip_stream;
pub mod zstd;

// The engine-agnostic capability contract. `HostCapabilities` is the forward
// name for the Rust-first design; `HostIO` is kept as the primary name to
// avoid churning 645+ call sites in this phase.
pub use process::HostIO;
pub use process::HostIO as HostCapabilities;

// ---------------------------------------------------------------------------
// Current time helper
// ---------------------------------------------------------------------------

/// Get current real time in seconds (CLOCK_REALTIME).
/// On wasm32, calls the host import. On native (tests), returns 0.
pub fn current_time_secs() -> i64 {
    // An image-build kernel answers the wall clock from the build's epoch
    // (see `image_build_determinism`), like every other realtime read.
    if let Some((sec, _nsec)) = image_build_determinism::realtime_for_current_task() {
        return sec;
    }
    #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
    {
        #[link(wasm_import_module = "env")]
        unsafe extern "C" {
            fn host_clock_gettime(clock_id: u32, sec_ptr: *mut i64, nsec_ptr: *mut i64) -> i32;
        }
        let mut sec: i64 = 0;
        let mut nsec: i64 = 0;
        unsafe {
            host_clock_gettime(0, &mut sec as *mut i64, &mut nsec as *mut i64);
        }
        sec
    }
    #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
    {
        0
    }
}
