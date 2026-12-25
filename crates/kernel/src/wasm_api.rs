//! Wasm export layer -- FFI boundary that the TypeScript host calls.
//!
//! A single kernel instance manages all processes via `kernel_handle_channel`.
//! Process state lives in `PROCESS_TABLE`. User programs use channel IPC
//! (`channel_syscall.c`) instead of direct kernel imports. Fixed-size and
//! ownership-explicit `kernel_*` exports remain for host adapters and tests,
//! but variable-sized scalar/vector I/O is private to bounded channel or
//! tokenized transfer dispatch. All adapters resolve process state through
//! `PROCESS_TABLE`.
//!
//! This module declares:
//! 1. Host function imports (functions the host must provide).
//! 2. A `WasmHostIO` struct implementing the `HostIO` trait via those imports.
//! 3. Process-table backed kernel state.
//! 4. Export functions for syscall dispatch and process lifecycle.
//!
//! Decisions about blocked calls, parks, and stops live in `runtime-core`.
//! An export encodes the answer it was given. It does not choose one.

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem::size_of;
use core::slice;
use sha2::{Digest, Sha256};

use wasm_posix_shared::{
    abi,
    abi::extended_syscalls as syscall_numbers,
    channel_scalar::{self, ChannelResultKind},
    process_snapshot_wire, Errno, WasmDirent, WasmStat,
    WasmStatfs, WasmTimespec,
};


use crate::channel_result::{checked_mmap_byte_offset, ChannelDispatchOutcome};
use crate::channel_scratch::{
    checked_cstr_len, validate_channel_scratch_arguments, ChannelScratchRegion,
};
use crate::ofd::FileType;
use crate::process::{
    normalize_posix_timer_signo, HostAppendOutcome, HostComponentWalk, HostIO, Process, ProcessState, StdioConfig,
    StdioKind,
};
use crate::process_snapshot_wire::{
    process_snapshot_record_bytes, write_process_snapshot_record, ProcessSnapshotHeader,
};
use crate::signal::{
    deliver_pending_signals_for_tid_with_locks, deliver_pending_signals_with_locks,
};
use crate::syscalls;
use crate::lifecycle::{
    self, Completion as LifecycleCompletion, Request as LifecycleRequest,
};

// ---------------------------------------------------------------------------
// 1. Host function imports
// ---------------------------------------------------------------------------

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    // The handle-only filesystem contract. Every one of these resolves exactly
    // one path component relative to a directory handle the host previously
    // issued; the kernel owns namespace resolution, mount routing, `..`, and
    // symlink chains. See `crates/runtime-core/src/hostdir.rs`.
    fn host_openat(
        dir: i64,
        name_ptr: *const u8,
        name_len: u32,
        flags: u32,
        mode: u32,
    ) -> i64;
    fn host_close(handle: i64) -> i32;
    fn host_read(handle: i64, buf_ptr: *mut u8, buf_len: u32) -> i32;
    fn host_write(handle: i64, buf_ptr: *const u8, buf_len: u32) -> i32;
    fn host_append(
        handle: i64,
        buf_ptr: *const u8,
        buf_len: u32,
        limit_lo: u32,
        limit_hi: i32,
    ) -> i32;
    fn host_append_position(handle: i64, written: u32) -> i64;
    fn host_pread(
        handle: i64,
        buf_ptr: *mut u8,
        buf_len: u32,
        offset_lo: u32,
        offset_hi: i32,
    ) -> i32;
    // Positioned read of a DEFERRED resource: something the `/` image does not
    // carry, which the host fetches from its own transport and serves bytes of,
    // reporting `-EAGAIN` while the fetch is in flight.
    //
    // The resource is named by the URI its image recorded — bytes in THIS
    // module's memory, passed through unread. It used to be named by a `kind`
    // discriminator plus an id from one of two namespaces, which the host could
    // only resolve by keeping its own table mapping ids back to addresses. That
    // table was a second author for where a file's bytes live, and the image
    // was the first. A URI is a complete address by construction, so the table
    // has nothing to hold and the discriminator has nothing to discriminate:
    // a base file's blob and a lazy archive's raw bytes are the same request.
    //
    // The kernel does not parse the URI, and carrying it authorises nothing —
    // whoever fetches decides whether that address may be fetched at all.
    //
    // An image-backed file is NOT deferred and never reaches here: the kernel
    // reads its bytes out of the image through its own KIFS reader.
    //
    // Resolve a deferred resource into bytes, by whatever means the host
    // has (network, cache, a local or bundled file): the kernel names the
    // reference its image recorded, the most bytes it may have (`size`, split
    // into 32-bit words) and whether an earlier result was refused
    // (`reload`, nonzero: bypass caches). Returns 0 once started or a negated
    // errno. The host then hands every byte to `kernel_resolve_data`, in
    // order, and reports the outcome through `kernel_resolve_end`; storage,
    // checking and readiness are the kernel's (`runtime_core::resolved`).
    // Resolving bytes and checking them are separate: checking runs in the
    // kernel's own background steps (see `host_kernel_wake`).
    fn host_resolve_resource(
        request: u32,
        uri_ptr: *const u8,
        uri_len: u32,
        size_lo: u32,
        size_hi: u32,
        reload: u32,
    ) -> i32;
    // Stop delivering a resolution the kernel no longer wants.
    fn host_resolve_cancel(request: u32);
    // Resolved bytes failed their check; the host reports it to the
    // operator. The failed read still returns EIO.
    fn host_resolution_rejected(uri_ptr: *const u8, uri_len: u32);
    // The scratch store resolved bytes are kept in: plain positioned storage
    // the host provides and discards with its transport. The kernel decides
    // its layout. Returns the bytes transferred or a negated errno.
    fn host_resolved_store_read(offset_lo: u32, offset_hi: u32, buf_ptr: *mut u8, buf_len: u32) -> i32;
    fn host_resolved_store_write(offset_lo: u32, offset_hi: u32, buf_ptr: *const u8, buf_len: u32) -> i32;
    // The kernel needs the host's attention. Bit 1: background work is
    // pending, so the host runs `kernel_background_step` on its task queue,
    // yielding between steps, until a step no longer reports bit 1. Bit 2:
    // something a parked reader waits on settled, so readers should retry.
    // The host only records the events here and must not call into the
    // kernel before this import returns.
    fn host_kernel_wake(events: u32);
    fn host_resolve_export_lazy_url(
        uri_ptr: *const u8, uri_len: u32, out_ptr: *mut u8, out_len: u32,
    ) -> i32;
    // Bytes of a Kandelo exchange input at `offset`, from the host side that
    // offered its source. -EAGAIN while the host fetches them; the host wakes
    // the blocked syscall when they arrive. `source` and `offset` are 64-bit
    // values split into 32-bit words.
    fn host_exchange_source_read(
        source_lo: u32,
        source_hi: u32,
        offset_lo: u32,
        offset_hi: u32,
        buf_ptr: *mut u8,
        buf_len: u32,
    ) -> i32;
    fn host_group_memory_create(resource: u64, initial: u32, maximum: u32) -> i32;
    fn host_group_memory_drop(resource: u64) -> i32;
    fn host_group_memory_pages(resource: u64) -> i32;
    fn host_group_memory_grow(resource: u64, additional: u32) -> i32;
    fn host_group_memory_read(resource: u64, address: u32, output: *mut u8, length: u32) -> i32;
    fn host_group_memory_write(resource: u64, address: u32, input: *const u8, length: u32) -> i32;
    fn host_group_memory_fill(resource: u64, address: u32, length: u32, byte: u32) -> i32;
    fn host_group_memory_copy(resource: u64, destination: u32, source: u32, length: u32) -> i32;
    fn host_group_memory_atomic_load(resource: u64, address: u32) -> i64;
    fn host_group_memory_next_nonzero(resource: u64, address: u32, words: u32) -> i64;
    fn host_group_memory_atomic_store(resource: u64, address: u32, value: u32) -> i32;
    fn host_group_memory_atomic_compare_exchange(resource: u64, address: u32, expected: u32, replacement: u32) -> i64;
    fn host_group_memory_atomic_notify(resource: u64, address: u32, count: u32) -> i32;
    // Positioned read of the VFS image's own container bytes, so the kernel can
    // parse the image it booted from instead of consuming a tree the host
    // walked for it (`rootfs::load_image`). There is exactly one image per
    // kernel, so no id is carried; only `offset` splits into 32-bit words for
    // the JS boundary. Every host supplies this import; a host with no image
    // source installed answers `-ENOSYS`, which is what keeps the image path
    // dormant until it is wired.
    fn host_image_read(buf_ptr: *mut u8, buf_len: u32, offset_lo: u32, offset_hi: u32) -> i32;
    fn host_overlay_len() -> i64;
    fn host_overlay_read(offset: i64, ptr: *mut u8, len: u32) -> i32;
    fn host_overlay_write(offset: i64, ptr: *const u8, len: u32) -> i32;
    fn host_overlay_flush() -> i32;
    fn host_overlay_truncate(len: i64) -> i32;
    fn host_overlay_target_len() -> i64;
    fn host_overlay_target_read(offset: i64, ptr: *mut u8, len: u32) -> i32;
    fn host_overlay_target_write(offset: i64, ptr: *const u8, len: u32) -> i32;
    fn host_overlay_target_flush() -> i32;
    fn host_overlay_target_truncate(len: i64) -> i32;
    fn host_overlay_compaction_len() -> i64;
    fn host_overlay_compaction_read(offset: i64, ptr: *mut u8, len: u32) -> i32;
    fn host_overlay_compaction_write(offset: i64, ptr: *const u8, len: u32) -> i32;
    fn host_overlay_compaction_flush() -> i32;
    fn host_overlay_compaction_truncate(len: i64) -> i32;
    fn host_pwrite(
        handle: i64,
        buf_ptr: *const u8,
        buf_len: u32,
        offset_lo: u32,
        offset_hi: i32,
    ) -> i32;
    fn host_seek(handle: i64, offset_lo: u32, offset_hi: i32, whence: u32) -> i64;
    fn host_fstat(handle: i64, stat_ptr: *mut u8) -> i32;
    fn host_fstatat(
        dir: i64,
        name_ptr: *const u8,
        name_len: u32,
        flags: u32,
        stat_ptr: *mut u8,
    ) -> i32;
    // One call for a run of the per-name lookups above:
    // `host_fstatat(..., AT_SYMLINK_NOFOLLOW)` of each `/`-joined name in the
    // directory the name before it named, stopping after a non-directory.
    // Writes as many stats as fit in `stats_len` bytes and a 16-byte outcome (a new handle for
    // the directory holding the last name looked up, or -1 when that is
    // `dir`; the errno that stopped the walk, or 0; 4 reserved bytes) and
    // returns the number of stats written or -errno.
    fn host_lstat_components(
        dir: i64,
        names_ptr: *const u8,
        names_len: u32,
        stats_ptr: *mut u8,
        stats_len: u32,
        outcome_ptr: *mut u8,
    ) -> i32;
    fn host_mkdirat(dir: i64, name_ptr: *const u8, name_len: u32, mode: u32) -> i32;
    fn host_unlinkat(dir: i64, name_ptr: *const u8, name_len: u32, flags: u32) -> i32;
    fn host_renameat(
        old_dir: i64,
        old_ptr: *const u8,
        old_len: u32,
        new_dir: i64,
        new_ptr: *const u8,
        new_len: u32,
    ) -> i32;
    fn host_linkat(
        old_dir: i64,
        old_ptr: *const u8,
        old_len: u32,
        new_dir: i64,
        new_ptr: *const u8,
        new_len: u32,
        flags: u32,
    ) -> i32;
    fn host_symlinkat(
        target_ptr: *const u8,
        target_len: u32,
        dir: i64,
        name_ptr: *const u8,
        name_len: u32,
    ) -> i32;
    fn host_readlinkat(
        dir: i64,
        name_ptr: *const u8,
        name_len: u32,
        buf_ptr: *mut u8,
        buf_len: u32,
    ) -> i32;
    fn host_fchmodat(dir: i64, name_ptr: *const u8, name_len: u32, mode: u32) -> i32;
    fn host_fchownat(
        dir: i64,
        name_ptr: *const u8,
        name_len: u32,
        uid: u32,
        gid: u32,
        flags: u32,
    ) -> i32;
    fn host_fstatfs(handle: i64, statfs_ptr: *mut u8) -> i32;
    fn host_fpathconf(handle: i64, name: i32, value_ptr: *mut i64) -> i32;
    fn host_readdir(dir_handle: i64, dirent_ptr: *mut u8, name_ptr: *mut u8, name_len: u32) -> i32;
    fn host_clock_gettime(clock_id: u32, sec_ptr: *mut i64, nsec_ptr: *mut i64) -> i32;
    /// Writes live task (pid, tid)'s (user, system) CPU nanoseconds
    /// (`HostIO::task_cpu_time`). ESRCH when the host has no channel for it.
    fn host_task_cpu_time(pid: u32, tid: u32, user_ns_ptr: *mut u64, system_ns_ptr: *mut u64) -> i32;
    fn host_ftruncate(handle: i64, length: i64) -> i32;
    fn host_fsync(handle: i64) -> i32;
    fn host_fchmod(handle: i64, mode: u32) -> i32;
    fn host_fchown(handle: i64, uid: u32, gid: u32) -> i32;
    fn host_set_alarm(seconds: u32) -> i32;
    fn host_set_posix_timer(
        timer_id: i32,
        signo: i32,
        value_ms_lo: u32,
        value_ms_hi: u32,
        interval_ms_lo: u32,
        interval_ms_hi: u32,
    ) -> i32;
    fn host_getrandom(buf_ptr: *mut u8, buf_len: u32) -> i32;
    fn host_utimensat(
        dir: i64,
        name_ptr: *const u8,
        name_len: u32,
        atime_sec: i64,
        atime_nsec: i64,
        mtime_sec: i64,
        mtime_nsec: i64,
        flags: u32,
    ) -> i32;
    fn host_net_connect(
        handle: i32,
        addr_ptr: *const u8,
        addr_len: u32,
        port: u32,
        pid: u32,
        uid: u32,
        gid: u32,
    ) -> i32;
    fn host_net_connect_from(
        handle: i32,
        addr_ptr: *const u8,
        addr_len: u32,
        port: u32,
        source: u32,
        source_port: u32,
        pid: u32,
        uid: u32,
        gid: u32,
    ) -> i32;
    fn host_net_connect_status(handle: i32) -> i32;
    fn host_net_send(handle: i32, buf_ptr: *const u8, buf_len: u32, flags: u32) -> i32;
    fn host_net_recv(handle: i32, buf_ptr: *mut u8, buf_len: u32, flags: u32) -> i32;
    fn host_net_readiness(handle: i32) -> i32;
    fn host_net_readiness_generation(handle: i32, direction: u32) -> i64;
    fn host_net_local_endpoint(handle: i32) -> i64;
    fn host_net_shutdown(handle: i32, how: u32) -> i32;
    fn host_net_close(handle: i32) -> i32;
    fn host_net_listen(
        fd: i32,
        port: u32,
        addr_a: u32,
        addr_b: u32,
        addr_c: u32,
        addr_d: u32,
    ) -> i32;
    fn host_udp_bind(
        handle: i32,
        addr_a: u32,
        addr_b: u32,
        addr_c: u32,
        addr_d: u32,
        port: u32,
    ) -> i32;
    // Nonnegative packed IPv4 address (network byte order), or negative errno.
    fn host_udp_source_address(a: u32, b: u32, c: u32, d: u32) -> i64;
    fn host_udp_unbind(handle: i32) -> i32;
    fn host_udp_send(
        src_a: u32,
        src_b: u32,
        src_c: u32,
        src_d: u32,
        src_port: u32,
        dst_a: u32,
        dst_b: u32,
        dst_c: u32,
        dst_d: u32,
        dst_port: u32,
        data_ptr: *const u8,
        data_len: u32,
    ) -> i32;
    fn host_getaddrinfo(
        name_ptr: *const u8,
        name_len: u32,
        result_ptr: *mut u8,
        result_len: u32,
    ) -> i32;
    /// Writes the machine's real assigned IPv4 address followed by its
    /// link's netmask (8 bytes, network byte order) to `buf_ptr` and returns
    /// 1, or returns 0 if no address is configured. Backs
    /// `crate::netif::interface_config`'s host-owned, non-loopback case
    /// (Workstream H4: the interface table, MAC, flags, and struct layout
    /// are kernel-owned; the assignment is the one fact only the host knows).
    fn host_network_interface(buf_ptr: *mut u8) -> i32;
    fn host_is_thread_worker() -> i32;
    fn host_bind_framebuffer(
        pid: i32,
        addr: usize,
        len: usize,
        w: u32,
        h: u32,
        stride: u32,
        fmt: u32,
    );
    fn host_unbind_framebuffer(pid: i32);
    fn host_fb_write(pid: i32, offset: usize, src: *const u8, len: usize);
    fn host_kms_set_master(pid: i32, file_id: u64, lease_id: u64);
    fn host_kms_drop_master(pid: i32, file_id: u64, lease_id: u64) -> i32;
    fn host_proc_write_bytes(pid: i32, addr: u64, src_ptr: *const u8, len: u32) -> i32;
    /// Publish a parked request's decided result into the channel at
    /// `channel_addr` of process `pid`: write `ret` and `errno`, store
    /// COMPLETE, and wake the waiting task -- what a host does when it
    /// publishes a drained completion. 0 on success, a negated errno when the
    /// process or channel cannot be reached, or the host declines (a cancel
    /// pending for that channel, or a channel it does not hold as parked);
    /// the kernel then queues the result for the host as usual. See
    /// `publish_transfer_directly`.
    fn host_publish_wait_completion(pid: i32, channel_addr: u64, ret: i64, errno: u32) -> i32;
    fn host_proc_read_bytes(pid: i32, addr: u64, dst_ptr: *mut u8, len: u32) -> i32;
    fn host_proc_validate_range(pid: i32, addr: u64, len: u32, access: u32) -> i32;
    /// Compare a complete process range against a live initialized Rust
    /// snapshot. 0 is equal, 1 differs, and a negative value is an errno.
    /// The host may read but never mutate or retain the snapshot allocation.
    fn host_proc_compare_bytes(pid: i32, addr: u64, snapshot_ptr: *const u8, len: u32) -> i32;
    /// The mutation epoch of process `pid`'s memory if the process is
    /// provably quiescent now, else -1. Quiescent: every thread channel of
    /// the process sits at `CH_PENDING` and no other process (a vfork child)
    /// borrows the memory. The host changes the epoch before any guest code
    /// of the process can run again and at every host write into its memory
    /// (a completion's output bytes, `host_proc_write_bytes`). See
    /// `runtime_core::memory::CleanStamp`.
    fn host_proc_quiescent_epoch(pid: i32) -> i64;
    // The kgpu outbox went from empty to non-empty (`HostIO::kgpu_kick`).
    // Called from inside a kernel entry: the host schedules a later entry
    // that calls `kernel_kgpu_drain` and must not re-enter the kernel here.
    fn host_kgpu_kick();
}

// ---------------------------------------------------------------------------
// 2. WasmHostIO -- bridges HostIO trait to the imported host functions
// ---------------------------------------------------------------------------

struct WasmHostIO;

/// Map a negative i32 return value from the host to an `Errno`.
/// Negative means error; the absolute value is the errno code.
fn i32_to_result(val: i32) -> Result<(), Errno> {
    if val < 0 {
        match Errno::from_u32(val.unsigned_abs()) {
            Some(e) => Err(e),
            None => Err(Errno::EIO),
        }
    } else {
        Ok(())
    }
}

fn checked_host_buffer_len(length: usize) -> Result<u32, Errno> {
    u32::try_from(length).map_err(|_| Errno::EOVERFLOW)
}

fn checked_host_transfer_result(result: i32, capacity: usize) -> Result<usize, Errno> {
    if result < 0 {
        return match Errno::from_u32(result.unsigned_abs()) {
            Some(error) => Err(error),
            None => Err(Errno::EIO),
        };
    }
    let transferred = result as usize;
    if transferred > capacity {
        return Err(Errno::EIO);
    }
    Ok(transferred)
}

/// The kernel's resolution ports: the resolution and scratch-store imports.
struct ImportResolutionPorts;

impl crate::resolved::ResolutionPorts for ImportResolutionPorts {
    fn resolve(&mut self, request: u32, uri: &[u8], size: u64, reload: bool) -> Result<(), Errno> {
        let uri_len = u32::try_from(uri.len()).map_err(|_| Errno::EIO)?;
        let result = unsafe {
            host_resolve_resource(request, uri.as_ptr(), uri_len, size as u32, (size >> 32) as u32, u32::from(reload))
        };
        checked_host_transfer_result(result, 0).map(|_| ())
    }

    fn cancel(&mut self, request: u32) {
        unsafe { host_resolve_cancel(request) };
    }

    fn rejected(&mut self, uri: &[u8]) {
        if let Ok(len) = u32::try_from(uri.len()) {
            unsafe { host_resolution_rejected(uri.as_ptr(), len) };
        }
    }

    fn store_read(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(dst.len())?;
        let result = unsafe { host_resolved_store_read(offset as u32, (offset >> 32) as u32, dst.as_mut_ptr(), capacity) };
        checked_host_transfer_result(result, dst.len())
    }

    fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(src.len())?;
        let result = unsafe { host_resolved_store_write(offset as u32, (offset >> 32) as u32, src.as_ptr(), capacity) };
        checked_host_transfer_result(result, src.len())
    }

    fn wake(&mut self, events: i32) {
        unsafe { host_kernel_wake(events as u32) };
    }
}

fn checked_host_i64_result(result: i64) -> Result<i64, Errno> {
    if result >= 0 {
        return Ok(result);
    }
    let raw_errno = u32::try_from(result.unsigned_abs()).map_err(|_| Errno::EIO)?;
    match Errno::from_u32(raw_errno) {
        Some(error) => Err(error),
        None => Err(Errno::EIO),
    }
}

fn checked_group_memory_status(status: i32) -> Result<(), Errno> {
    match checked_host_i64_result(i64::from(status))? { 0 => Ok(()), _ => Err(Errno::EIO) }
}
fn checked_group_memory_word(value: i64) -> Result<u32, Errno> {
    u32::try_from(checked_host_i64_result(value)?).map_err(|_| Errno::EIO)
}

fn split_i64_words(value: i64) -> (u32, i32) {
    (value as u32, (value >> 32) as i32)
}

/// Initialize metadata and mark host-provided block information absent.
fn host_stat_buffer() -> WasmStat {
    WasmStat {
        st_dev: 0,
        st_ino: 0,
        st_mode: 0,
        st_nlink: 0,
        st_uid: 0,
        st_gid: 0,
        st_size: 0,
        st_atime_sec: 0,
        st_atime_nsec: 0,
        st_mtime_sec: 0,
        st_mtime_nsec: 0,
        st_ctime_sec: 0,
        st_ctime_nsec: 0,
        _pad: 0,
        st_rdev: 0,
        st_blksize: wasm_posix_shared::STAT_BLKSIZE_UNKNOWN,
        st_blocks: wasm_posix_shared::STAT_BLOCKS_UNKNOWN,
    }
}

impl HostIO for WasmHostIO {
    fn kgpu_kick(&self) {
        unsafe { host_kgpu_kick() }
    }

    fn host_close(&mut self, handle: i64) -> Result<(), Errno> {
        let result = unsafe { host_close(handle) };
        i32_to_result(result)
    }

    fn host_read(&mut self, handle: i64, buf: &mut [u8]) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        let result = unsafe { host_read(handle, buf.as_mut_ptr(), capacity) };
        checked_host_transfer_result(result, buf.len())
    }

    fn host_write(&mut self, handle: i64, buf: &[u8]) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        let result = unsafe { host_write(handle, buf.as_ptr(), capacity) };
        checked_host_transfer_result(result, buf.len())
    }

    fn host_append(
        &mut self,
        handle: i64,
        buf: &[u8],
        limit: Option<u64>,
    ) -> Result<HostAppendOutcome, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        // A finite u64 ceiling above signed off_t cannot constrain a
        // representable file position, so encode it as the unlimited sentinel.
        let encoded_limit = limit
            .and_then(|value| i64::try_from(value).ok())
            .unwrap_or(-1);
        let (limit_lo, limit_hi) = split_i64_words(encoded_limit);
        let result = unsafe { host_append(handle, buf.as_ptr(), capacity, limit_lo, limit_hi) };
        let written = checked_host_transfer_result(result, buf.len())?;
        let written_u32 = u32::try_from(written).map_err(|_| Errno::EIO)?;
        // WHY: the JavaScript host binds this scalar query to the immediately
        // preceding successful append by handle and count, then consumes it.
        // This avoids an additional host write into kernel Wasm memory.
        let end = unsafe { host_append_position(handle, written_u32) };
        let end = checked_host_i64_result(end)?;
        Ok(HostAppendOutcome {
            written,
            end: u64::try_from(end).map_err(|_| Errno::EIO)?,
        })
    }

    fn host_pread(&mut self, handle: i64, buf: &mut [u8], offset: i64) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        let (offset_lo, offset_hi) = split_i64_words(offset);
        let result =
            unsafe { host_pread(handle, buf.as_mut_ptr(), capacity, offset_lo, offset_hi) };
        checked_host_transfer_result(result, buf.len())
    }

    fn fetch_deferred(&mut self, uri: &[u8], buf: &mut [u8], offset: u64, size: u64) -> Result<usize, Errno> {
        host_storage()?;
        crate::resolved::read(&mut ImportResolutionPorts, uri, size, offset, buf)
    }

    fn discard_deferred(&mut self, uri: &[u8]) {
        if host_storage().is_err() { return; }
        crate::resolved::discard(&mut ImportResolutionPorts, uri);
    }

    fn exchange_source_read(&mut self, source: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        let result = unsafe {
            host_exchange_source_read(
                source as u32,
                (source >> 32) as u32,
                offset as u32,
                (offset >> 32) as u32,
                buf.as_mut_ptr(),
                capacity,
            )
        };
        checked_host_transfer_result(result, buf.len())
    }
    fn group_memory_create(&mut self, resource: u64, initial: u32, maximum: u32) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_status(unsafe { host_group_memory_create(resource, initial, maximum) })
    }
    fn group_memory_drop(&mut self, resource: u64) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_status(unsafe { host_group_memory_drop(resource) })
    }
    fn group_memory_fill(&mut self, resource: u64, address: u32, length: u32, byte: u8) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_status(unsafe { host_group_memory_fill(resource, address, length, u32::from(byte)) })
    }
    fn group_memory_copy(&mut self, resource: u64, destination: u32, source: u32, length: u32) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_status(unsafe { host_group_memory_copy(resource, destination, source, length) })
    }
    fn group_memory_next_nonzero(&self, resource: u64, address: u32, words: u32) -> Result<u64, Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        let result = unsafe { host_group_memory_next_nonzero(resource, address, words) };
        if result < 0 { checked_group_memory_word(result)?; }
        Ok(result as u64)
    }
    fn group_memory_atomic_store(&mut self, resource: u64, address: u32, value: u32) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_status(unsafe { host_group_memory_atomic_store(resource, address, value) })
    }
    fn group_memory_pages(&self, resource: u64) -> Result<u32, Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_word(unsafe { host_group_memory_pages(resource) } as i64)
    }
    fn group_memory_grow(&mut self, resource: u64, additional: u32) -> Result<u32, Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_word(unsafe { host_group_memory_grow(resource, additional) } as i64)
    }
    fn group_memory_atomic_load(&self, resource: u64, address: u32) -> Result<u32, Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_word(unsafe { host_group_memory_atomic_load(resource, address) } as i64)
    }
    fn group_memory_atomic_compare_exchange(&mut self, resource: u64, address: u32, expected: u32, replacement: u32) -> Result<u32, Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_word(unsafe { host_group_memory_atomic_compare_exchange(resource, address, expected, replacement) } as i64)
    }
    fn group_memory_atomic_notify(&mut self, resource: u64, address: u32, count: u32) -> Result<u32, Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        checked_group_memory_word(unsafe { host_group_memory_atomic_notify(resource, address, count) } as i64)
    }
    fn group_memory_read(&self, resource: u64, address: u32, output: &mut [u8]) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        let length = checked_host_buffer_len(output.len())?;
        checked_group_memory_status(unsafe { host_group_memory_read(resource, address, output.as_mut_ptr(), length) })
    }
    fn group_memory_write(&mut self, resource: u64, address: u32, input: &[u8]) -> Result<(), Errno> {
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        direct::refuse_worker_only_import()?;
        let length = checked_host_buffer_len(input.len())?;
        checked_group_memory_status(unsafe { host_group_memory_write(resource, address, input.as_ptr(), length) })
    }
    fn image_read(&mut self, buf: &mut [u8], offset: u64) -> Result<usize, Errno> {
        host_storage()?;
        let capacity = checked_host_buffer_len(buf.len())?;
        let result = unsafe {
            host_image_read(
                buf.as_mut_ptr(),
                capacity,
                offset as u32,
                (offset >> 32) as u32,
            )
        };
        checked_host_transfer_result(result, buf.len())
    }

    fn host_pwrite(&mut self, handle: i64, buf: &[u8], offset: i64) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        let (offset_lo, offset_hi) = split_i64_words(offset);
        let result = unsafe { host_pwrite(handle, buf.as_ptr(), capacity, offset_lo, offset_hi) };
        checked_host_transfer_result(result, buf.len())
    }

    fn host_seek(&mut self, handle: i64, offset: i64, whence: u32) -> Result<i64, Errno> {
        let (offset_lo, offset_hi) = split_i64_words(offset);
        let result = unsafe { host_seek(handle, offset_lo, offset_hi, whence) };
        checked_host_i64_result(result)
    }

    fn host_fstat(&mut self, handle: i64) -> Result<WasmStat, Errno> {
        // An in-thread path call gets here through `/proc/self/exe` when the
        // host launched the program from bytes it holds.
        host_storage()?;
        let mut stat = host_stat_buffer();
        let stat_ptr = &mut stat as *mut WasmStat as *mut u8;
        let result = unsafe { host_fstat(handle, stat_ptr) };
        i32_to_result(result)?;
        Ok(crate::file_metadata::complete_host_stat(stat))
    }

    fn host_openat(
        &mut self,
        dir: i64,
        name: &[u8],
        flags: u32,
        mode: u32,
    ) -> Result<i64, Errno> {
        let result =
            unsafe { host_openat(dir, name.as_ptr(), name.len() as u32, flags, mode) };
        checked_host_i64_result(result)
    }

    fn host_fstatat(&mut self, dir: i64, name: &[u8], flags: u32) -> Result<WasmStat, Errno> {
        let mut stat = host_stat_buffer();
        let stat_ptr = &mut stat as *mut WasmStat as *mut u8;
        let result = unsafe {
            host_fstatat(dir, name.as_ptr(), name.len() as u32, flags, stat_ptr)
        };
        i32_to_result(result)?;
        Ok(crate::file_metadata::complete_host_stat(stat))
    }

    fn host_lstat_components(
        &mut self,
        dir: i64,
        names: &[u8],
        stats: &mut [WasmStat],
    ) -> Result<HostComponentWalk, Errno> {
        for stat in stats.iter_mut() {
            *stat = host_stat_buffer();
        }
        let names_len = checked_host_buffer_len(names.len())?;
        let stats_len = checked_host_buffer_len(core::mem::size_of_val(stats))?;
        let mut outcome = [0u8; 16];
        let result = unsafe {
            host_lstat_components(
                dir,
                names.as_ptr(),
                names_len,
                stats.as_mut_ptr() as *mut u8,
                stats_len,
                outcome.as_mut_ptr(),
            )
        };
        let count = checked_host_transfer_result(result, stats.len())?;
        for stat in &mut stats[..count] {
            *stat = crate::file_metadata::complete_host_stat(*stat);
        }
        let anchor = i64::from_le_bytes(outcome[0..8].try_into().unwrap());
        let stopped = i32::from_le_bytes(outcome[8..12].try_into().unwrap());
        Ok(HostComponentWalk {
            count,
            stopped: match stopped {
                0 => None,
                errno => Some(Errno::from_u32(errno.unsigned_abs()).unwrap_or(Errno::EIO)),
            },
            anchor: (anchor >= 0).then_some(anchor),
        })
    }

    fn host_mkdirat(&mut self, dir: i64, name: &[u8], mode: u32) -> Result<(), Errno> {
        let result = unsafe { host_mkdirat(dir, name.as_ptr(), name.len() as u32, mode) };
        i32_to_result(result)
    }

    fn host_unlinkat(&mut self, dir: i64, name: &[u8], flags: u32) -> Result<(), Errno> {
        let result = unsafe { host_unlinkat(dir, name.as_ptr(), name.len() as u32, flags) };
        i32_to_result(result)
    }

    fn host_renameat(
        &mut self,
        old_dir: i64,
        old_name: &[u8],
        new_dir: i64,
        new_name: &[u8],
    ) -> Result<(), Errno> {
        let result = unsafe {
            host_renameat(
                old_dir,
                old_name.as_ptr(),
                old_name.len() as u32,
                new_dir,
                new_name.as_ptr(),
                new_name.len() as u32,
            )
        };
        i32_to_result(result)
    }

    fn host_linkat(
        &mut self,
        old_dir: i64,
        old_name: &[u8],
        new_dir: i64,
        new_name: &[u8],
        flags: u32,
    ) -> Result<(), Errno> {
        let result = unsafe {
            host_linkat(
                old_dir,
                old_name.as_ptr(),
                old_name.len() as u32,
                new_dir,
                new_name.as_ptr(),
                new_name.len() as u32,
                flags,
            )
        };
        i32_to_result(result)
    }

    fn host_symlinkat(&mut self, target: &[u8], dir: i64, name: &[u8]) -> Result<(), Errno> {
        let result = unsafe {
            host_symlinkat(
                target.as_ptr(),
                target.len() as u32,
                dir,
                name.as_ptr(),
                name.len() as u32,
            )
        };
        i32_to_result(result)
    }

    fn host_readlinkat(
        &mut self,
        dir: i64,
        name: &[u8],
        buf: &mut [u8],
    ) -> Result<usize, Errno> {
        let capacity = checked_host_buffer_len(buf.len())?;
        let result = unsafe {
            host_readlinkat(
                dir,
                name.as_ptr(),
                name.len() as u32,
                buf.as_mut_ptr(),
                capacity,
            )
        };
        checked_host_transfer_result(result, buf.len())
    }

    fn host_fchmodat(&mut self, dir: i64, name: &[u8], mode: u32) -> Result<(), Errno> {
        let result = unsafe { host_fchmodat(dir, name.as_ptr(), name.len() as u32, mode) };
        i32_to_result(result)
    }

    fn host_fchownat(
        &mut self,
        dir: i64,
        name: &[u8],
        uid: u32,
        gid: u32,
        flags: u32,
    ) -> Result<(), Errno> {
        let result = unsafe {
            host_fchownat(dir, name.as_ptr(), name.len() as u32, uid, gid, flags)
        };
        i32_to_result(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn host_utimensat(
        &mut self,
        dir: i64,
        name: &[u8],
        atime_sec: i64,
        atime_nsec: i64,
        mtime_sec: i64,
        mtime_nsec: i64,
        flags: u32,
    ) -> Result<(), Errno> {
        let result = unsafe {
            host_utimensat(
                dir,
                name.as_ptr(),
                name.len() as u32,
                atime_sec,
                atime_nsec,
                mtime_sec,
                mtime_nsec,
                flags,
            )
        };
        i32_to_result(result)
    }


    fn host_fstatfs(&mut self, handle: i64) -> Result<WasmStatfs, Errno> {
        let mut statfs = WasmStatfs {
            f_type: 0,
            f_bsize: 0,
            f_blocks: 0,
            f_bfree: 0,
            f_bavail: 0,
            f_files: 0,
            f_ffree: 0,
            f_fsid: 0,
            f_namelen: 0,
            f_frsize: 0,
            f_flags: 0,
            _pad: 0,
        };
        let statfs_ptr = &mut statfs as *mut WasmStatfs as *mut u8;
        let result = unsafe { host_fstatfs(handle, statfs_ptr) };
        i32_to_result(result)?;
        Ok(statfs)
    }

    fn host_fpathconf(&mut self, handle: i64, name: i32) -> Result<Option<i64>, Errno> {
        let mut value = -1i64;
        let result = unsafe { host_fpathconf(handle, name, &mut value as *mut i64) };
        i32_to_result(result)?;
        Ok((value != -1).then_some(value))
    }

    fn host_readdir(
        &mut self,
        handle: i64,
        name_buf: &mut [u8],
    ) -> Result<Option<(u64, u32, usize)>, Errno> {
        let mut dirent = WasmDirent {
            d_ino: 0,
            d_type: 0,
            d_namlen: 0,
        };
        let dirent_ptr = &mut dirent as *mut WasmDirent as *mut u8;
        let result = unsafe {
            host_readdir(
                handle,
                dirent_ptr,
                name_buf.as_mut_ptr(),
                name_buf.len() as u32,
            )
        };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else if result == 0 {
            Ok(None)
        } else {
            Ok(Some((
                dirent.d_ino,
                dirent.d_type,
                dirent.d_namlen as usize,
            )))
        }
    }

    fn host_clock_gettime(&mut self, clock_id: u32) -> Result<(i64, i64), Errno> {
        // An image-build kernel answers the wall clock from the build's epoch;
        // monotonic and CPU clocks stay real (`image_build_determinism`).
        if crate::image_build_determinism::is_realtime_clock(clock_id) {
            if let Some(reading) = crate::image_build_determinism::realtime_for_current_task() {
                return Ok(reading);
            }
        }
        let mut sec: i64 = 0;
        let mut nsec: i64 = 0;
        let result =
            unsafe { host_clock_gettime(clock_id, &mut sec as *mut i64, &mut nsec as *mut i64) };
        i32_to_result(result)?;
        Ok((sec, nsec))
    }

    fn task_cpu_time(&mut self, pid: u32, tid: u32) -> Result<(u64, u64), Errno> {
        let mut user_ns: u64 = 0;
        let mut system_ns: u64 = 0;
        let result = unsafe {
            host_task_cpu_time(pid, tid, &mut user_ns as *mut u64, &mut system_ns as *mut u64)
        };
        i32_to_result(result)?;
        Ok((user_ns, system_ns))
    }


    fn host_ftruncate(&mut self, handle: i64, length: i64) -> Result<(), Errno> {
        let result = unsafe { host_ftruncate(handle, length) };
        i32_to_result(result)
    }

    fn host_fsync(&mut self, handle: i64) -> Result<(), Errno> {
        let result = unsafe { host_fsync(handle) };
        i32_to_result(result)
    }

    fn host_fchmod(&mut self, handle: i64, mode: u32) -> Result<(), Errno> {
        let result = unsafe { host_fchmod(handle, mode) };
        i32_to_result(result)
    }

    fn host_fchown(&mut self, handle: i64, uid: u32, gid: u32) -> Result<(), Errno> {
        let result = unsafe { host_fchown(handle, uid, gid) };
        i32_to_result(result)
    }

    fn host_set_alarm(&mut self, seconds: u32) -> Result<(), Errno> {
        let result = unsafe { host_set_alarm(seconds) };
        i32_to_result(result)
    }

    fn host_set_posix_timer(
        &mut self,
        timer_id: i32,
        signo: i32,
        value_ms: i64,
        interval_ms: i64,
    ) -> Result<(), Errno> {
        let result = unsafe {
            host_set_posix_timer(
                timer_id,
                signo,
                value_ms as u32,
                (value_ms >> 32) as u32,
                interval_ms as u32,
                (interval_ms >> 32) as u32,
            )
        };
        i32_to_result(result)
    }

    fn host_getrandom(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        // An image-build kernel draws from the build's seeded stream instead
        // of the host's entropy source (`image_build_determinism`).
        if crate::image_build_determinism::fill_random_for_current_task(buf) {
            return Ok(buf.len());
        }
        let result = unsafe { host_getrandom(buf.as_mut_ptr(), buf.len() as u32) };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else {
            Ok(result as usize)
        }
    }

    fn host_net_connect(
        &mut self, handle: i32, addr: &[u8], port: u16, peer: crate::socket::PeerCred,
    ) -> Result<(), Errno> {
        i32_to_result(unsafe {
            host_net_connect(
                handle, addr.as_ptr(), addr.len() as u32, port as u32,
                peer.pid, peer.uid, peer.gid,
            )
        })
    }

    fn host_net_connect_from(
        &mut self,
        handle: i32,
        addr: &[u8],
        port: u16,
        source: [u8; 4],
        source_port: u16,
        peer: crate::socket::PeerCred,
    ) -> Result<(), Errno> {
        i32_to_result(unsafe {
            host_net_connect_from(
                handle,
                addr.as_ptr(),
                addr.len() as u32,
                port as u32,
                u32::from_be_bytes(source),
                source_port as u32,
                peer.pid,
                peer.uid,
                peer.gid,
            )
        })
    }
    fn host_net_connect_status(&mut self, handle: i32) -> Result<(), Errno> {
        let result = unsafe { host_net_connect_status(handle) };
        i32_to_result(result)
    }

    fn host_net_send(&mut self, handle: i32, data: &[u8], flags: u32) -> Result<usize, Errno> {
        let result = unsafe { host_net_send(handle, data.as_ptr(), data.len() as u32, flags) };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else {
            Ok(result as usize)
        }
    }

    fn host_net_recv(
        &mut self,
        handle: i32,
        _len: u32,
        flags: u32,
        buf: &mut [u8],
    ) -> Result<usize, Errno> {
        let result = unsafe { host_net_recv(handle, buf.as_mut_ptr(), buf.len() as u32, flags) };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else {
            Ok(result as usize)
        }
    }

    fn host_net_readiness_generation(&mut self, handle: i32, direction: u32) -> Option<u64> {
        let value = unsafe { host_net_readiness_generation(handle, direction) };
        (value >= 0).then_some(value as u64)
    }

    fn host_net_readiness(&mut self, handle: i32) -> Result<u32, Errno> {
        let result = unsafe { host_net_readiness(handle) };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else {
            Ok(result as u32)
        }
    }

    fn host_net_local_endpoint(&mut self, handle: i32) -> Result<([u8; 4], u16), Errno> {
        let result = unsafe { host_net_local_endpoint(handle) };
        if result < 0 {
            return Err(Errno::from_u32((-result) as u32).unwrap_or(Errno::EIO));
        }
        let value = result as u64;
        Ok((((value >> 16) as u32).to_be_bytes(), value as u16))
    }
    fn host_net_shutdown(&mut self, handle: i32, how: u32) -> Result<(), Errno> {
        i32_to_result(unsafe { host_net_shutdown(handle, how) })
    }
    fn host_net_close(&mut self, handle: i32) -> Result<(), Errno> {
        let result = unsafe { host_net_close(handle) };
        i32_to_result(result)
    }

    fn host_net_listen(&mut self, fd: i32, port: u16, addr: &[u8; 4]) -> Result<(), Errno> {
        let result = unsafe {
            host_net_listen(
                fd,
                port as u32,
                addr[0] as u32,
                addr[1] as u32,
                addr[2] as u32,
                addr[3] as u32,
            )
        };
        i32_to_result(result)
    }

    fn host_udp_source_address(&mut self, dst: &[u8; 4]) -> Result<[u8; 4], Errno> {
        let result = unsafe {
            host_udp_source_address(dst[0] as u32, dst[1] as u32, dst[2] as u32, dst[3] as u32)
        };
        if result < 0 {
            Err(Errno::from_u32((-result) as u32).unwrap_or(Errno::ENETUNREACH))
        } else if result == 0 || result > u32::MAX as i64 {
            Err(Errno::EADDRNOTAVAIL)
        } else {
            Ok((result as u32).to_be_bytes())
        }
    }

    fn host_udp_bind(&mut self, handle: i32, addr: &[u8; 4], port: u16) -> Result<(), Errno> {
        let result = unsafe {
            host_udp_bind(
                handle,
                addr[0] as u32,
                addr[1] as u32,
                addr[2] as u32,
                addr[3] as u32,
                port as u32,
            )
        };
        i32_to_result(result)
    }

    fn host_udp_unbind(&mut self, handle: i32) -> Result<(), Errno> {
        let result = unsafe { host_udp_unbind(handle) };
        i32_to_result(result)
    }

    fn host_udp_send(
        &mut self,
        src_addr: &[u8; 4],
        src_port: u16,
        dst_addr: &[u8; 4],
        dst_port: u16,
        data: &[u8],
    ) -> Result<usize, Errno> {
        let result = unsafe {
            host_udp_send(
                src_addr[0] as u32,
                src_addr[1] as u32,
                src_addr[2] as u32,
                src_addr[3] as u32,
                src_port as u32,
                dst_addr[0] as u32,
                dst_addr[1] as u32,
                dst_addr[2] as u32,
                dst_addr[3] as u32,
                dst_port as u32,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else {
            Ok(result as usize)
        }
    }

    fn host_getaddrinfo(&mut self, name: &[u8], result_buf: &mut [u8]) -> Result<usize, Errno> {
        let result = unsafe {
            host_getaddrinfo(
                name.as_ptr(),
                name.len() as u32,
                result_buf.as_mut_ptr(),
                result_buf.len() as u32,
            )
        };
        if result < 0 {
            match Errno::from_u32((-result) as u32) {
                Some(e) => Err(e),
                None => Err(Errno::EIO),
            }
        } else {
            Ok(result as usize)
        }
    }

    fn host_network_interface(&mut self) -> Option<crate::netif::InterfaceConfig> {
        let mut buf = [0u8; 8];
        if unsafe { host_network_interface(buf.as_mut_ptr()) } == 0 {
            return None;
        }
        crate::netif::InterfaceConfig::validated(
            [buf[0], buf[1], buf[2], buf[3]],
            [buf[4], buf[5], buf[6], buf[7]],
        )
    }

    fn bind_framebuffer(
        &mut self,
        pid: i32,
        addr: usize,
        len: usize,
        w: u32,
        h: u32,
        stride: u32,
        fmt: u32,
    ) {
        unsafe { host_bind_framebuffer(pid, addr, len, w, h, stride, fmt) }
    }

    fn unbind_framebuffer(&mut self, pid: i32) {
        unsafe { host_unbind_framebuffer(pid) }
    }

    fn fb_write(&mut self, pid: i32, offset: usize, bytes: &[u8]) {
        unsafe { host_fb_write(pid, offset, bytes.as_ptr(), bytes.len()) }
    }

    fn begin_host_device_open(&mut self) -> Result<(), Errno> {
        direct::leave_to_kernel_worker()
    }

    fn kms_set_master(&mut self, pid: i32, file_id: u64, lease_id: u64) {
        unsafe { host_kms_set_master(pid, file_id, lease_id) }
    }

    fn kms_drop_master(&mut self, pid: i32, file_id: u64, lease_id: u64) -> i32 {
        unsafe { host_kms_drop_master(pid, file_id, lease_id) }
    }

    fn proc_write_bytes(&mut self, pid: i32, addr: u64, src: &[u8]) -> i32 {
        // Recorded whether or not the import succeeds: a failed write may
        // still have stored bytes, and the record only ever makes a later
        // boundary compare a mapping it could otherwise have skipped.
        crate::memory::note_kernel_process_write(pid as u32, addr, src.len() as u64);
        unsafe { host_proc_write_bytes(pid, addr, src.as_ptr(), src.len() as u32) }
    }

    fn proc_read_bytes(&mut self, pid: i32, addr: u64, dst: &mut [u8]) -> i32 {
        unsafe { host_proc_read_bytes(pid, addr, dst.as_mut_ptr(), dst.len() as u32) }
    }

    fn proc_read_bytes_owned(&mut self, pid: u32, addr: u64, len: usize) -> Result<runtime_core::IoBuffer<u8>, Errno> {
        crate::memory::SharedMappingIo::read_process_owned(&mut WasmSharedMappingIo::new(), pid, addr, len)
    }

    fn proc_validate_range(&mut self, pid: i32, addr: u64, len: usize, access: wasm_posix_shared::ProcessMemoryAccess) -> i32 {
        match u32::try_from(len) {
            Ok(len) => unsafe { host_proc_validate_range(pid, addr, len, access as u32) },
            Err(_) => -(Errno::EFAULT as i32),
        }
    }

    fn kms_cursor_supported(&mut self) -> bool {
        // Only a kgpu display machine has a cursor plane: its GPU worker's
        // presenter composes it from display records (Rust GPU slice 5
        // Task 8a). The Rust GPU switch removed the host cursor transport.
        crate::dri::kgpu::display_attached()
    }
}

// ---------------------------------------------------------------------------
// 2b. WasmSharedMappingIo -- the kernel environment of SharedMappingTable
// ---------------------------------------------------------------------------

/// Production environment for [`crate::memory::SharedMappingTable`].
///
/// The table owns two kinds of shared state here: SysV attachments, whose
/// segments live in [`crate::ipc::IpcTable`], and `MAP_SHARED` mappings of
/// files the kernel owns (rootfs, tmpfs, memfd), whose bytes live in the
/// kernel's own filesystem. Mappings of files on a host-mounted directory and
/// anonymous `MAP_SHARED` regions are kept coherent by the host
/// (`host/src/kernel-worker.ts`) and never reach this table, so a host handle
/// is refused here rather than half-served.
///
/// Each process owns a separate linear memory the kernel cannot address.
/// Read/write byte copies cross to the host, and a read-only comparison can
/// avoid allocating a full copy for an unchanged file-mapping publication.
struct WasmSharedMappingIo {
    /// pid → committed linear-memory length, for the pids an entry point was
    /// handed a length for. See [`Self::process_memory_len`] for the rest.
    memory_len: Option<(u32, u64)>,
    epochs: alloc::collections::BTreeMap<u32, Option<u64>>,
}

impl WasmSharedMappingIo {
    fn new() -> Self {
        Self {
            memory_len: None,
            epochs: alloc::collections::BTreeMap::new(),
        }
    }

    /// Mapping calls supply their committed extent directly, without an
    /// adapter-owned process/extent collection. The extent remains valid
    /// after munmap removes the process VM record because linear memory
    /// cannot shrink.
    fn for_table(_table: &crate::memory::SharedMappingTable) -> Self {
        Self::new()
    }

    fn set_process_memory_len(&mut self, pid: u32, len: u64) {
        self.memory_len = Some((pid, len));
    }
}

/// A lower bound on a live process's committed linear memory, from state the
/// kernel owns.
///
/// The host grows a process's memory to cover every region the kernel hands
/// out (the program break, each mapping, each SysV attachment) before the
/// process can touch it, and a `WebAssembly.Memory` never shrinks. So the end
/// of the highest such region is memory the process certainly has. That is
/// exactly the question the table asks — "is this tracked mapping still inside
/// the process?" — and a tracked mapping is one of those regions.
fn committed_memory_floor(proc: &Process) -> u64 {
    let mut floor = proc.memory.get_brk() as u64;
    for region in proc.memory.mappings() {
        floor = floor.max((region.addr as u64).saturating_add(region.len as u64));
    }
    for attachment in &proc.shm_mappings {
        floor = floor.max((attachment.addr as u64).saturating_add(attachment.size as u64));
    }
    floor
}

impl crate::memory::SharedMappingIo for WasmSharedMappingIo {
    fn read_process(&mut self, pid: u32, addr: u64, dst: &mut [u8]) -> Result<(), Errno> {
        if dst.is_empty() {
            return Ok(());
        }
        let len = checked_host_buffer_len(dst.len())?;
        let result =
            unsafe { host_proc_read_bytes(pid as i32, addr, dst.as_mut_ptr(), len) };
        i32_to_result(result)
    }

    fn read_process_owned(&mut self, pid: u32, addr: u64, len: usize) -> Result<runtime_core::IoBuffer<u8>, Errno> {
        if len == 0 { return Ok(runtime_core::IoBuffer::new()); }
        let host_len = checked_host_buffer_len(len)?;
        // Reserve the incoming I/O budget before lending uninitialized bytes.
        // Only the trusted synchronous full-write acknowledgement may publish
        // their length; partial/refused reads never expose those bytes.
        runtime_core::IoBuffer::allocate(len, false, |bytes| {
            bytes.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
            let result = unsafe { host_proc_read_bytes(pid as i32, addr, bytes.as_mut_ptr(), host_len) };
            i32_to_result(result)?;
            if result != 0 { return Err(Errno::EIO); }
            // SAFETY: exact success initialized len bytes within capacity.
            unsafe { bytes.set_len(len) };
            Ok(())
        })
    }

    fn process_differs_from_snapshot(
        &mut self, pid: u32, addr: u64, len: usize, snapshot: &[u8],
    ) -> Result<Option<bool>, Errno> {
        if len == 0 { return Ok(Some(false)); }
        if snapshot.len() != len { return Ok(None); }
        // A process Worker's instance reaches its process through copies
        // only (`host/src/direct/bridge32.wat`).
        #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
        if direct::in_process_worker() { return Ok(None); }
        let host_len = checked_host_buffer_len(len)?;
        // Existing read-only comparator protocol: unavailable is not equality
        // and must choose bounded reads, never a full replacement allocation.
        let compared = unsafe { host_proc_compare_bytes(pid as i32, addr, snapshot.as_ptr(), host_len) };
        match compared {
            0 => Ok(Some(false)),
            1 => Ok(Some(true)),
            2 => Ok(None),
            other => { i32_to_result(other)?; Err(Errno::EIO) }
        }
    }

    fn read_process_if_changed(
        &mut self,
        pid: u32,
        addr: u64,
        len: usize,
        snapshot: &[u8],
    ) -> Result<Option<runtime_core::IoBuffer<u8>>, Errno> {
        if len == 0 {
            return Ok(None);
        }
        if snapshot.len() != len {
            return self.read_process_owned(pid, addr, len).map(Some);
        }
        let host_len = checked_host_buffer_len(len)?;
        // SAFETY: snapshot names exactly len initialized bytes owned by the
        // current Rust allocation. The trusted synchronous host import only
        // reads that borrow, validates the full process range, and retains no
        // view or capability. Equal is this observation; only the table's
        // boundary proof (`BoundaryRecord`) ever carries it forward.
        let compared = unsafe {
            host_proc_compare_bytes(pid as i32, addr, snapshot.as_ptr(), host_len)
        };
        match compared {
            0 => Ok(None),
            // 2 means the host lacks the optional native comparator; it is
            // not equality. Revalidate and copy through the ordinary path.
            1 | 2 => self.read_process_owned(pid, addr, len).map(Some),
            other => {
                // The compare protocol admits exactly 0/1/2, not every
                // nonnegative value accepted by other host imports.
                i32_to_result(other)?;
                Err(Errno::EIO)
            }
        }
    }

    fn write_process(&mut self, pid: u32, addr: u64, src: &[u8]) -> Result<(), Errno> {
        if src.is_empty() {
            return Ok(());
        }
        // The host changes the process's epoch for this write.
        self.epochs.remove(&pid);
        let len = checked_host_buffer_len(src.len())?;
        let result = unsafe { host_proc_write_bytes(pid as i32, addr, src.as_ptr(), len) };
        i32_to_result(result)
    }

    fn quiescent_epoch(&mut self, pid: u32) -> Option<u64> {
        *self.epochs.entry(pid).or_insert_with(|| {
            let epoch = unsafe { host_proc_quiescent_epoch(pid as i32) };
            u64::try_from(epoch).ok()
        })
    }

    fn kernel_write_position(&mut self) -> u64 {
        crate::memory::with_kernel_process_write_log(|log| log.position())
    }

    fn kernel_wrote_since(&mut self, pid: u32, since: u64, addr: u64, len: u64) -> Option<bool> {
        crate::memory::with_kernel_process_write_log(|log| log.wrote_since(pid, since, addr, len))
    }

    fn process_memory_len(&mut self, pid: u32) -> Option<u64> {
        self.process_memory_len_with_extent(pid, 0)
    }

    fn process_memory_len_with_extent(&mut self, pid: u32, mapped_extent: u64) -> Option<u64> {
        // A length the caller supplied is exact. Otherwise a live process
        // answers its committed floor (see `committed_memory_floor`), and a
        // process that is gone answers `None`, which the table reads as "skip
        // this process". A peer reached through a backing (one process's
        // mmap publishing every other observer first) is answered the second
        // way, so it is never skipped while it lives.
        //
        // CONTRACT: this borrows the global process table for the length of
        // the call, so an entry point driving `SharedMappingTable` must not
        // hold a `&mut Process` across a `SharedMappingIo` call. Every export
        // below touches only `global_shared_mapping_table()` while the table
        // runs.
        let seeded = self.memory_len.filter(|(owner, _)| *owner == pid).map(|(_, length)| length).or_else(|| {
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            table.get(pid).map(|process| committed_memory_floor(process).max(mapped_extent))
        });
        let process_is_live = {
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            table.get(pid).is_some()
        };
        runtime_core::writeback_loss::resolve_process_memory_len(pid, seeded, process_is_live)
    }

    fn pread(&mut self, handle: i64, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
        runtime_core::kernel_file_mapping::pread(handle, offset, dst, &mut WasmHostIO)
    }

    fn pwrite(&mut self, handle: i64, offset: u64, src: &[u8]) -> Result<usize, Errno> {
        runtime_core::kernel_file_mapping::pwrite(handle, offset, src, &mut WasmHostIO)
    }

    fn fstat_handle(&mut self, handle: i64) -> Result<crate::memory::SharedMappingStat, Errno> {
        let (size, mode) = runtime_core::kernel_file_mapping::size_and_mode_with_io(handle, &mut WasmHostIO)?;
        Ok(crate::memory::SharedMappingStat {
            dev: 0,
            ino: 0,
            size,
            mode,
            host_handle: Some(handle),
        })
    }

    fn handle_identity(
        &mut self,
        handle: i64,
        _dev: u64,
        _ino: u64,
    ) -> Option<alloc::string::String> {
        // A kernel mapping handle names one live object for as long as a
        // backing pins it, so it is the identity; see `kernel_file_mapping`.
        runtime_core::kernel_file_mapping::identity_key(handle)
    }

    fn content_generation(&mut self, handle: i64) -> Option<u64> {
        runtime_core::kernel_file_mapping::content_generation(handle)
    }

    fn retain_handle(&mut self, handle: i64) -> Result<(), Errno> {
        runtime_core::kernel_file_mapping::pin(handle)
    }

    fn release_handle(&mut self, handle: i64) {
        runtime_core::kernel_file_mapping::unpin_with_io(handle, &mut WasmHostIO);
    }

    fn shm_read(&mut self, seg_id: i32, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        unsafe { crate::ipc::global_ipc_table() }.read_mapping_bytes(seg_id, offset, dst)
    }

    fn shm_write(&mut self, seg_id: i32, offset: u64, src: &[u8]) -> Result<(), Errno> {
        unsafe { crate::ipc::global_ipc_table() }.write_mapping_bytes(seg_id, offset, src)
    }

    fn report_writeback_loss(&mut self, pid: u32, map_addr: u64, file_key: &str, reason: &str) {
        // Recorded as kernel state, readable through the ordinary `read(2)`
        // path at `/proc/kandelo/writeback_losses`, rather than written to a
        // host console where it would scroll away and could not be counted.
        runtime_core::writeback_loss::record_writeback_loss(pid, map_addr, reason);
        // And reported to the program, as Linux reports a writeback error:
        // every open description of the file answers EIO once from its next
        // fsync, fdatasync or close. Reading the process table is safe here;
        // see the CONTRACT on `process_memory_len`.
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        runtime_core::writeback_loss::note_file_writeback_error(table, file_key);
    }
}

// ---------------------------------------------------------------------------
// 3. Global kernel state
// ---------------------------------------------------------------------------

// The kernel's process table lives in `process_table.rs` so that non-export
// modules can reach it. Aliased here for brevity.
use crate::process_table::GLOBAL_PROCESS_TABLE as PROCESS_TABLE;

// ---------------------------------------------------------------------------
// 3a. Compatibility guard
// ---------------------------------------------------------------------------

/// Kernel execution is serialized by the host, so acquiring or dropping the
/// guard takes no lock. The guard instead marks the outermost kernel scope:
/// process exits queued inside it are applied to the rest of the process
/// table when that scope is entered and again before it returns.
///
/// WHY: a process becomes Exited wherever a syscall or a default signal
/// action ends it, and those paths hold only that one `Process`. Reparenting
/// its children and hanging up newly orphaned groups need the whole table, so
/// they run here, once no `&mut Process` from the scope is still in use. An
/// exit queued by an export that holds no guard is applied when the next
/// guarded scope begins, before any guest can observe the parent change.
struct KernelCounter(core::cell::UnsafeCell<u32>);

unsafe impl Sync for KernelCounter {}

static GKL_DEPTH: KernelCounter = KernelCounter(core::cell::UnsafeCell::new(0));

/// Count of processes sent SIGHUP/SIGCONT by applied exits that the host has
/// not yet been told about. `kernel_publish_process_exit` reports and clears
/// it so the host can apply its group-`kill()` follow-up.
static ORPHANED_GROUP_SIGNALS: KernelCounter = KernelCounter(core::cell::UnsafeCell::new(0));

#[inline(always)]
fn gkl_acquire() {
    let depth = unsafe { &mut *GKL_DEPTH.0.get() };
    *depth += 1;
    if *depth == 1 {
        apply_pending_process_exits();
    }
}

#[inline(always)]
fn gkl_release() {
    if unsafe { *GKL_DEPTH.0.get() } == 1 {
        apply_pending_process_exits();
        // Private metadata drops enqueue already admitted close effects. No
        // process/MM borrow survives this outer-scope boundary or host call.
        if runtime_core::private_mapping::has_releases() {
            drain_private_mapping_releases();
        }
    }
    let depth = unsafe { &mut *GKL_DEPTH.0.get() };
    *depth -= 1;
}

/// Apply queued Exited transitions to the process table. Runs only inside the
/// outermost guard, so nested guards in the cleanup it performs cannot
/// re-enter it.
#[inline(always)]
fn apply_pending_process_exits() {
    if crate::process_table::has_pending_exits() {
        apply_queued_process_exits();
    }
}

#[cold]
#[inline(never)]
fn apply_queued_process_exits() {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    let application = table.apply_pending_exits(&mut host);
    for reap in application.reaped {
        finish_init_reap(reap);
    }
    let signaled = unsafe { &mut *ORPHANED_GROUP_SIGNALS.0.get() };
    *signaled = signaled.saturating_add(application.signaled.len() as u32);
}

#[cold]
#[inline(never)]
fn drain_private_mapping_releases() {
    if let Err(error) = runtime_core::private_mapping::drain_releases(&mut WasmHostIO) {
        panic!("private mapping native close failed: {error:?}");
    }
}

/// RAII guard retained for direct-export compatibility.
struct GklGuard;

impl GklGuard {
    fn acquire() -> Self {
        gkl_acquire();
        GklGuard
    }
}

impl Drop for GklGuard {
    fn drop(&mut self) {
        gkl_release();
    }
}

/// Get a mutable reference to the current process.
///
/// SAFETY: Must only be called from kernel export functions.
#[inline]
unsafe fn get_process() -> (GklGuard, &'static mut Process) {
    let guard = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.current_process() {
        Some(p) => (guard, p),
        // A defined trap (with `panic=immediate-abort`, a Wasm `unreachable`
        // instruction), never `unreachable_unchecked()`. Reaching this without
        // a bound task is a host protocol defect, not guest input (the
        // channel dispatcher refuses an unbound request with ESRCH before any
        // arm runs), but if it is ever reached it must trap, not be undefined
        // behaviour the optimiser may assume away.
        None => panic!("no current process in table"),
    }
}

/// Get disjoint mutable references to the current process and the
/// machine-wide advisory-lock manager under the kernel lock.
///
/// SAFETY: Must only be called from kernel export functions.
#[inline]
unsafe fn get_process_and_advisory_locks() -> (
    GklGuard,
    &'static mut Process,
    &'static mut crate::lock::AdvisoryLockManager,
) {
    let guard = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.current_process_and_advisory_locks() {
        Some((process, locks)) => (guard, process, locks),
        // A defined trap (with `panic=immediate-abort`, a Wasm `unreachable`
        // instruction), never `unreachable_unchecked()`. Reaching this without
        // a bound task is a host protocol defect, not guest input (the
        // channel dispatcher refuses an unbound request with ESRCH before any
        // arm runs), but if it is ever reached it must trap, not be undefined
        // behaviour the optimiser may assume away.
        None => panic!("no current process in table"),
    }
}

/// Borrow disjoint task records for polling an OFD retained by a sibling.
unsafe fn get_process_peers_and_locks() -> (
    GklGuard,
    &'static mut Process,
    alloc::vec::Vec<&'static mut Process>,
    &'static mut crate::lock::AdvisoryLockManager,
) {
    let guard = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let (proc, peers, locks) = table
        .current_process_peers_and_locks()
        .expect("no current process");
    (guard, proc, peers, locks)
}

/// Get the current TID and its disjoint process/lock references from one
/// process-table borrow.
///
/// WHY: obtaining `&mut Process` and then calling the global `current_tid()`
/// helper would reborrow the ProcessTable that owns that live reference.
#[inline]
unsafe fn get_process_tid_and_advisory_locks() -> (
    GklGuard,
    u32,
    &'static mut Process,
    &'static mut crate::lock::AdvisoryLockManager,
) {
    let guard = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let tid = table.current_tid();
    match table.current_process_and_advisory_locks() {
        Some((process, locks)) => (guard, tid, process, locks),
        // A defined trap (with `panic=immediate-abort`, a Wasm `unreachable`
        // instruction), never `unreachable_unchecked()`. Reaching this without
        // a bound task is a host protocol defect, not guest input (the
        // channel dispatcher refuses an unbound request with ESRCH before any
        // arm runs), but if it is ever reached it must trap, not be undefined
        // behaviour the optimiser may assume away.
        None => panic!("no current process in table"),
    }
}

/// Finish machine-wide SCM_RIGHTS releases, if any, at an exported operation
/// boundary.
///
/// The caller must end every pipe-table borrow before entering this helper:
/// cleanup can release nested pipe references and invoke host close callbacks.
/// The pending check keeps ordinary channel dispatches and host-TCP pipe
/// operations to one empty-queue branch and avoids walking an empty release
/// queue.
/// Release OFD/flock locks a close left without an owner
/// (`ProcessTable::release_orphaned_ofd_locks`); one flag read when no close
/// asked for it. Runs after every channel dispatch and exit commit, and at
/// the start of both drains, so a parked lock request sees the release on the
/// same drain that announces it.
fn release_orphaned_ofd_locks() {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.release_orphaned_ofd_locks();
}

/// Queue the kgpu display records this entry's call noted, and kick the
/// host (`ProcessTable::kgpu_queue_noted_display`). Runs after every
/// channel dispatch. The lock-free flag keeps the ordinary system call to
/// one relaxed load: the kernel lock is taken only when a record was noted.
fn queue_noted_kgpu_display() {
    if !crate::dri::kgpu::take_display_noted() {
        return;
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.kgpu_queue_noted_display(&WasmHostIO);
}

fn finish_machine_scm_rights_cleanup_if_pending() {
    syscalls::finish_scm_rights_cleanup_if_pending(|| {
        let _gkl = GklGuard::acquire();
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let mut host = WasmHostIO;
        syscalls::finish_scm_rights_cleanup(table.advisory_locks_mut(), &mut host);
    });
}

/// The pointer width, in bytes, of the process whose channel is being served.
///
/// One kernel Wasm instance serves wasm32 and wasm64 processes at once, so the
/// kernel's own target cannot answer this. The width is registered per process
/// -- at creation, inherited across `fork`, replaced when a new image commits
/// -- so this is a lookup, not an argument. It used to travel in the channel's
/// sixth slot on every call that needed it, which cost `preadv2`/`pwritev2`
/// the `flags` argument that slot belongs to.
///
/// A process with no registration, or one recording a width this kernel does
/// not serve, is an error rather than a guess: choosing a layout for it would
/// mis-parse the caller's memory.
fn current_caller_pointer_width() -> Result<u8, Errno> {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let pid = table.current_pid();
    match table.get(pid).map(|process| process.pointer_width) {
        Some(4) => Ok(4),
        Some(8) => Ok(8),
        _ => Err(Errno::EINVAL),
    }
}

fn current_pid_eids() -> (u32, u32, u32) {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let pid = table.current_pid();
    match table.get(pid) {
        Some(p) => (pid, p.effective_uid(), p.effective_gid()),
        None => (pid, 0, 0),
    }
}

// ---------------------------------------------------------------------------
// 3c. Signal delivery at syscall boundaries
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 4. Exported kernel functions
// ---------------------------------------------------------------------------

/// Kernel's ABI version. The host reads this at instantiation and
/// compares against each user program's `__abi_version` export;
/// mismatches are refused. Mirrors [`wasm_posix_shared::ABI_VERSION`].
#[unsafe(no_mangle)]
pub extern "C" fn __abi_version() -> u32 {
    wasm_posix_shared::ABI_VERSION
}

/// Pointer to the Rust-owned host adapter manifest in kernel Wasm memory.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_host_adapter_manifest_ptr() -> usize {
    &wasm_posix_shared::abi::HOST_ADAPTER_MANIFEST as *const _ as usize
}

/// Size in bytes of the Rust-owned host adapter manifest.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_host_adapter_manifest_len() -> u32 {
    core::mem::size_of::<wasm_posix_shared::abi::HostAdapterManifest>() as u32
}

/// The syscall submit module (`crates/syscall-submit`) for memory32 and
/// memory64 programs, built and checked by this crate's build script. A host
/// compiles each once and instantiates the one that matches a program on that
/// program's memory to supply its `kandelo.syscall-submit.v1` or `.v2` import
/// (docs/program-extensions.md).
static SYSCALL_SUBMIT_MODULE32: &[u8] = include_bytes!(env!("KANDELO_SYSCALL_SUBMIT32_WASM"));
static SYSCALL_SUBMIT_MODULE64: &[u8] = include_bytes!(env!("KANDELO_SYSCALL_SUBMIT64_WASM"));

/// Offset in kernel Wasm memory of the embedded wasm32 syscall submit module.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_submit_module32_ptr() -> usize {
    SYSCALL_SUBMIT_MODULE32.as_ptr() as usize
}

/// Size in bytes of the embedded wasm32 syscall submit module.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_submit_module32_len() -> u32 {
    SYSCALL_SUBMIT_MODULE32.len() as u32
}

/// Offset in kernel Wasm memory of the embedded memory64 syscall submit module.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_submit_module64_ptr() -> usize {
    SYSCALL_SUBMIT_MODULE64.as_ptr() as usize
}

/// Size in bytes of the embedded memory64 syscall submit module.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_submit_module64_len() -> u32 {
    SYSCALL_SUBMIT_MODULE64.len() as u32
}

/// The wasm32 fork resume generator (`crates/fork-resume`), built and checked
/// by this crate's build script. A JavaScript host compiles it once and
/// instantiates it in each process Worker that resumes an on-demand fork
/// program (`wasm_posix_shared::abi::WPK_FORK_RESUME_MODULE_*`).
static FORK_RESUME_MODULE32: &[u8] = include_bytes!(env!("KANDELO_FORK_RESUME32_WASM"));

/// Offset in kernel Wasm memory of the embedded fork resume generator.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_resume_module32_ptr() -> usize {
    FORK_RESUME_MODULE32.as_ptr() as usize
}

/// Size in bytes of the embedded fork resume generator.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_resume_module32_len() -> u32 {
    FORK_RESUME_MODULE32.len() as u32
}

/// The wasm32 retirement checks rewriter (`crates/retirement-checks`), built
/// and checked by this crate's build script. A JavaScript host on
/// JavaScriptCore runs the programs it loads through it
/// (`wasm_posix_shared::retirement`).
///
/// [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
static RETIREMENT_CHECKS_MODULE32: &[u8] = include_bytes!(env!("KANDELO_RETIREMENT_CHECKS32_WASM"));

/// Offset in kernel Wasm memory of the embedded retirement checks rewriter.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_retirement_checks_module32_ptr() -> usize {
    RETIREMENT_CHECKS_MODULE32.as_ptr() as usize
}

/// Size in bytes of the embedded retirement checks rewriter.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_retirement_checks_module32_len() -> u32 {
    RETIREMENT_CHECKS_MODULE32.len() as u32
}

/// Allocate a scratch buffer from the kernel's own heap allocator.
/// Returns the offset in kernel Wasm memory. The caller must ensure
/// the buffer is not freed (it lives for the lifetime of the kernel).
/// This is critical: the host must NOT use memory.grow() for scratch
/// space, as the kernel's allocator would then treat those grown pages
/// as available heap, leading to overlapping writes and corruption.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_alloc_scratch(size: u32) -> usize {
    extern crate alloc;
    let Some(layout) = crate::scratch_alloc::layout(size as usize) else {
        return 0;
    };
    let ptr = unsafe { alloc::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        return 0;
    }
    ptr as usize
}

/// Begin one exclusive initialized reservation for a large I/O payload.
///
/// Returns a positive opaque token on success or a negated errno on failure.
/// The host must query pointer and capacity while the token is Reserved, then
/// either execute it once or cancel it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_transfer_scratch_begin(minimum_capacity: usize) -> i64 {
    match crate::transfer::begin_transfer_scratch(minimum_capacity) {
        Ok(token) => token,
        Err(error) => -(error as i64),
    }
}

/// Pointer owned by exactly the Reserved large-I/O token, or zero otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_transfer_scratch_pointer(token: i64) -> usize {
    crate::transfer::transfer_scratch_pointer(token).unwrap_or(0)
}

/// Initialized writable capacity owned by exactly the Reserved large-I/O
/// token, or zero otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_transfer_scratch_capacity(token: i64) -> usize {
    crate::transfer::transfer_scratch_capacity(token).unwrap_or(0)
}

/// Drop the allocation owned by exactly the Reserved or Ready token.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_transfer_scratch_cancel(token: i64) -> i32 {
    match crate::transfer::cancel_transfer_scratch(token) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// The next resolved bytes of `request` (see `host_resolve_resource`), in
/// order. The kernel stores them; checking hashes stored bytes separately, in
/// the kernel's own background steps. Returns 0, or a negated errno when the
/// resolution has failed (it exceeded its declared size, or the store refused
/// it) and the host should stop it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_resolve_data(request: u32, bytes_ptr: *const u8, bytes_len: u32) -> i32 {
    let bytes = if bytes_len == 0 {
        &[][..]
    } else if bytes_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    } else {
        unsafe { core::slice::from_raw_parts(bytes_ptr, bytes_len as usize) }
    };
    match crate::resolved::data(&mut ImportResolutionPorts, request, bytes) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// The host retries `request` from its first byte.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_resolve_restart(request: u32) -> i32 {
    match crate::resolved::restart(request) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// `request` ended: `status` 0 delivered every byte, or a negated errno.
/// Returns 0 or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_resolve_end(request: u32, status: i32) -> i32 {
    match crate::resolved::end(&mut ImportResolutionPorts, request, status) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Run one bounded step of the kernel's background work, which today is
/// checking stored resources (at most `resolved::STEP_BYTES` per step).
/// Returns the `host_kernel_wake` bits: 1, more work is pending; 2,
/// something readers may be waiting on settled. The host runs steps on its
/// task queue, yielding between them, while 1 is set.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_background_step() -> i32 {
    // A memory group's last member retires through host-called exports, with
    // no syscall after it, so the lifetime pass asks for this step itself
    // (`wake_for_memory_group_settle`).
    settle_memory_groups();
    crate::resolved::step(&mut ImportResolutionPorts)
}

/// Read the approximate Wasm stack pointer for debugging.
/// Returns the address of a stack variable, which is close to the current SP.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_stack_pointer() -> usize {
    let sentinel: u32 = 0xDEAD;
    &sentinel as *const u32 as usize
}

/// Return the current Wasm memory size in pages using the `memory.size` instruction.
/// This is the true internal page count — may differ from what JS reports for shared memory.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_memory_pages() -> u32 {
    #[cfg(target_arch = "wasm32")]
    {
        core::arch::wasm32::memory_size(0) as u32
    }
    #[cfg(target_arch = "wasm64")]
    {
        core::arch::wasm64::memory_size(0) as u32
    }
    #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
    {
        0
    }
}

/// Create a new process in the process table with captured pipe stdio.
/// Returns the kernel-allocated pid on success or a negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_create_process() -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.create_process() {
        Ok(pid) => pid as i32,
        Err(e) => -(e as i32),
    }
}

/// Create a new process with explicit stdio wiring.
///
/// Stdio kind values are per-fd:
/// - 0: host-backed pipe semantics (`isatty` false, FIFO stat mode)
/// - 1: host-backed terminal/char-device semantics
///
/// Returns the kernel-allocated pid on success, -EINVAL for an unknown stdio
/// kind, or another negative errno on allocation failure.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_create_process_with_stdio(
    stdin_kind: u32,
    stdout_kind: u32,
    stderr_kind: u32,
) -> i32 {
    let stdio = match (
        StdioKind::from_abi(stdin_kind),
        StdioKind::from_abi(stdout_kind),
        StdioKind::from_abi(stderr_kind),
    ) {
        (Some(stdin), Some(stdout), Some(stderr)) => StdioConfig {
            stdin,
            stdout,
            stderr,
        },
        _ => return -(Errno::EINVAL as i32),
    };

    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.create_process_with_stdio(stdio) {
        Ok(pid) => pid as i32,
        Err(e) => -(e as i32),
    }
}

/// Make fd 0 of `pid` the read end of a new kernel pipe for host-supplied
/// stdin and return the pipe index, or a negative errno (`-ESRCH` for an
/// unknown pid).
///
/// The host holds the pipe's write end: it writes stdin bytes with
/// `kernel_pipe_write` as the pipe has space and releases the write end with
/// `kernel_pipe_close_write`, after which readers see end-of-file. fd 0 is an
/// ordinary open file description, so it is shared across fork, dup, and
/// exec with one read position (see
/// `runtime_core::process_table::ProcessTable::install_host_stdin_pipe`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_install_host_stdin_pipe(pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    match table.install_host_stdin_pipe(pid, &mut host) {
        Ok(pipe_idx) => pipe_idx as i32,
        Err(e) => -(e as i32),
    }
}

/// Enable (nonzero) or disable (zero) in-kernel tmpfs authority over the scratch
/// mounts (`/tmp`, `/var/*`, `/root`, `/srv`, ...). The host calls this at boot
/// once it hands scratch-mount ownership to the kernel and stops mounting its
/// own scratch backends. Returns the previous state (0/1).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_tmpfs_enabled(enabled: i32) -> i32 {
    crate::tmpfs::set_enabled(enabled != 0) as i32
}

// ---- Kernel-owned wait deadlines (K3) ----
//
// The host still owns the parks -- the timers and the wake routing -- but the
// *deadline* of every finite blocking timeout is kernel state. The host used
// to compute `Date.now() + timeoutMs` and compare against `Date.now()`, so a
// system clock step (NTP correction, DST change, a user setting the clock)
// moved every pending timeout in the machine: a `poll(fds, n, 100)` could
// return after one second or never return at all. These exports replace that
// with `CLOCK_MONOTONIC` deadlines in `crate::wait_queue`.
//
// Return conventions, shared by all of them:
//   * `>= 0`             a real answer (a handle, or nanoseconds remaining)
//   * `WAIT_NO_DEADLINE` the wait is live but has no deadline (wait forever)
//   * `< 0`              `-errno`; a protocol failure the host must not paper
//                        over, since treating a lost handle as "no deadline"
//                        would silently turn a finite timeout into an
//                        infinite one.

/// Sentinel for "this wait is live and has no deadline".
///
/// Deliberately not `-1`: that is `-EPERM`, and an error must never be
/// mistaken for an answer.
const WAIT_NO_DEADLINE: i64 = i64::MIN;

/// Read `CLOCK_MONOTONIC` as nanoseconds, for the wait queue's deadlines.
fn wait_now_ns() -> Result<i64, Errno> {
    let (sec, nsec) = HostIO::host_clock_gettime(
        &mut WasmHostIO,
        wasm_posix_shared::clock::CLOCK_MONOTONIC,
    )?;
    sec.checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(nsec))
        .ok_or(Errno::EOVERFLOW)
}

/// Map the host's numeric wait kind onto the typed [`WaitKind`].
///
/// Unknown values are refused rather than defaulted. A new blocking family
/// must name itself here; silently parking it as a generic sleep would lose
/// the distinction the enum exists to keep.
fn wait_kind_from_u32(kind: u32) -> Result<crate::wait_queue::WaitKind, Errno> {
    use crate::wait_queue::WaitKind;
    Ok(match kind {
        1 => WaitKind::Poll,
        2 => WaitKind::Select,
        3 => WaitKind::EpollWait,
        4 => WaitKind::Sleep,
        5 => WaitKind::SigTimedWait { mask: 0 },
        6 => WaitKind::ChildWait { options: 0 },
        7 => WaitKind::AdvisoryLock,
        8 => WaitKind::Futex,
        _ => return Err(Errno::EINVAL),
    })
}

/// Enable (nonzero) or disable (zero) kernel-owned waiting. Returns the
/// previous state (0/1), or `-errno`.
///
/// Disabling while tasks are parked is refused with `EBUSY` rather than
/// silently dropping their wakeups.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_wait_queue_enabled(enabled: u32) -> i32 {
    match crate::wait_queue::global::set_enabled(enabled != 0) {
        Ok(previous) => previous as i32,
        Err(error) => -(error as i32),
    }
}

/// Open a wait and arm its deadline. Returns the handle (> 0), or `-errno`.
///
/// `timeout_ms` below zero parks with no deadline. The handle is an execution
/// generation: it is never reused, so a timer armed before an `exec` cannot
/// complete a request issued after it (invariant 1 in `wait_queue`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_deadline_open(
    pid: u32,
    tid: u32,
    kind: u32,
    timeout_ms: i64,
) -> i64 {
    let kind = match wait_kind_from_u32(kind) {
        Ok(kind) => kind,
        Err(error) => return -(error as i64),
    };
    let now_ns = match wait_now_ns() {
        Ok(now) => now,
        Err(error) => return -(error as i64),
    };
    let timeout_ns = if timeout_ms < 0 {
        None
    } else {
        match timeout_ms.checked_mul(1_000_000) {
            Some(ns) => Some(ns),
            None => return -(Errno::EOVERFLOW as i64),
        }
    };
    match crate::wait_queue::global::open_deadline(pid, tid, kind, now_ns, timeout_ns) {
        Ok(channel) => {
            // An image-build kernel's realtime clock advances by a timed
            // wait's timeout if the wait reaches it (`image_build_determinism`).
            if let Some(ns) = timeout_ns {
                crate::image_build_determinism::timed_wait_opened(
                    channel.0,
                    pid,
                    tid,
                    u64::try_from(ns).unwrap_or(0),
                );
            }
            i64::try_from(channel.0).unwrap_or(i64::MAX)
        }
        Err(error) => -(error as i64),
    }
}

/// Nanoseconds left on `handle`, saturating at zero when the deadline has
/// passed. `WAIT_NO_DEADLINE` if the wait has none; `-ESRCH` if the handle
/// names no live wait.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_deadline_remaining_ns(handle: i64) -> i64 {
    if handle <= 0 {
        return -(Errno::EINVAL as i64);
    }
    let now_ns = match wait_now_ns() {
        Ok(now) => now,
        Err(error) => return -(error as i64),
    };
    let channel = crate::wait_queue::ChannelGeneration(handle as u64);
    match crate::wait_queue::global::remaining_ns(channel, now_ns) {
        Ok(Some(0)) => {
            crate::image_build_determinism::timed_wait_expired(channel.0);
            0
        }
        Ok(Some(remaining)) => remaining,
        Ok(None) => WAIT_NO_DEADLINE,
        Err(error) => -(error as i64),
    }
}

/// Retire a wait once its call has completed. Returns 1 if the handle named a
/// live wait, 0 if it did not, or `-errno`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_deadline_close(handle: i64) -> i32 {
    if handle <= 0 {
        return -(Errno::EINVAL as i32);
    }
    let channel = crate::wait_queue::ChannelGeneration(handle as u64);
    crate::image_build_determinism::timed_wait_closed(channel.0);
    crate::wait_queue::global::close(channel) as i32
}

/// Retire every wait belonging to `pid`. Returns how many were dropped.
///
/// Process teardown: a sleeper left behind would hold a deadline for a
/// process that can never be completed.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_retire_process(pid: u32) -> i32 {
    let dropped = crate::wait_queue::global::retire_process(pid).len();
    i32::try_from(dropped).unwrap_or(i32::MAX)
}

/// The earliest deadline in the machine, as absolute `CLOCK_MONOTONIC`
/// nanoseconds, or `WAIT_NO_DEADLINE` if nothing is timed.
///
/// This is what lets one host timer for the whole machine replace the
/// per-waiter timers spread across the host's parking containers. Nothing
/// arms that single timer yet; the export is the half the host half needs.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_next_wait_deadline_ns() -> i64 {
    crate::wait_queue::global::next_deadline_ns().unwrap_or(WAIT_NO_DEADLINE)
}

/// Number of waits currently parked. Diagnostics and teardown assertions.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_queue_len() -> i32 {
    i32::try_from(crate::wait_queue::global::len()).unwrap_or(i32::MAX)
}

/// Write the wait queue's counters as eight little-endian `u64`s, in
/// `WaitQueueStats` declaration order. Returns the bytes written, or `-errno`.
///
/// A missed wakeup has no error message, so the only way to see one before a
/// user does is to count the things that stand in for it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_queue_stats(out_ptr: *mut u8, len: u32) -> i32 {
    const FIELDS: usize = 7;
    const BYTES: usize = FIELDS * 8;
    if out_ptr.is_null() || (len as usize) < BYTES {
        return -(Errno::EINVAL as i32);
    }
    let stats = crate::wait_queue::global::stats();
    let values = [
        stats.parked,
        stats.woken_by_source,
        stats.woken_by_deadline,
        stats.broad_wakes,
        stats.deadline_expiries_with_sources,
        stats.retired,
        stats.cancelled,
    ];
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, BYTES) };
    for (i, value) in values.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&value.to_le_bytes());
    }
    BYTES as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_overlay_activation_codec(
    operation: u32,
    input_ptr: *const u8,
    input_len: u32,
    output_ptr: *mut u8,
    output_capacity: u32,
) -> i32 {
    unsafe {
        crate::overlay_activation::codec_ffi(
            operation,
            input_ptr,
            input_len,
            output_ptr,
            output_capacity,
        )
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_set_metadata_budget_bytes(limit: u32) -> i32 {
    match crate::rootfs::set_metadata_budget_bytes(limit as usize) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_metadata_used_bytes() -> u32 {
    crate::rootfs::metadata_budget_usage().0 as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_set_journal_state_budget_bytes(limit: u32) -> i32 {
    match crate::rootfs::set_journal_state_budget_bytes(limit as usize) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_journal_state_used_bytes() -> u32 {
    crate::rootfs::journal_state_budget_usage().0 as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_journal_state_memory_pressure() -> u32 {
    u32::from(crate::rootfs::journal_state_memory_pressure())
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_take_compaction_request() -> u32 {
    u32::from(crate::rootfs::take_compaction_request())
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_set_io_budget_bytes(limit: u32) -> i32 {
    match crate::rootfs::set_io_budget_bytes(limit as usize) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_io_used_bytes() -> u32 {
    crate::rootfs::io_budget_usage().0 as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_io_limit_bytes() -> u32 {
    crate::rootfs::io_budget_usage().1 as u32
}
/// Load the in-kernel rootfs overlay's base tree by parsing the `/` VFS image
/// itself, instead of consuming a tree the host walked and re-encoded.
///
/// `image_len` is the byte length of the whole image, a KIFS v3 volume or a
/// VFSI container; the kernel pulls the bytes it needs through
/// `env.host_image_read` as it walks. It reads the tree and the deferred-file
/// records but no file contents, so a large image is never made resident in
/// kernel memory.
///
/// This is the only way a host loads the base tree (the RTFS manifest export,
/// `kernel_rootfs_load_manifest`, was removed on 2026-10-02 with no host
/// caller left). Returns the number of entries loaded
/// (>=0) or a negative errno — in particular `-ENOSYS` when the host has not
/// installed an image source, which is what keeps the path dormant. See
/// `rootfs::load_image`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_load_image(image_len_lo: u32, image_len_hi: u32) -> i32 {
    let image_len = (u64::from(image_len_hi) << 32) | u64::from(image_len_lo);
    let mut host = WasmHostIO;
    match crate::rootfs::load_image(image_len, |req, b| match req {
        crate::rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, b, offset, size),
        crate::rootfs::ByteReq::DiscardDeferred { uri } => {
            host.discard_deferred(&uri);
            Ok(0)
        }
        crate::rootfs::ByteReq::Image { offset } => host.image_read(b, offset),
    }) {
        Ok(count) => {
            crate::rootfs::record_root_image_loaded(&mut host, count);
            i32::try_from(count).unwrap_or(i32::MAX)
        }
        Err(error) => -(error as i32),
    }
}

/// Refuse host storage and the host's open files in a process Worker's
/// in-thread call: only the kernel Worker has their handles. The call then
/// runs on the channel.
fn host_storage() -> Result<(), Errno> {
    #[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
    direct::refuse_worker_only_import()?;
    Ok(())
}

struct HostOverlayStorage;

/// Open an explicitly selected standalone KIFS v3 root using the active
/// positioned-storage imports. No legacy loader is consulted.
/// Success returns 1: the volume's checksum is CRC32C. The retired SHA-256
/// revision, reported as 0 before, is refused with `EOPNOTSUPP`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_mount_kifs_v3(
    identity0: u32,
    identity1: u32,
    identity2: u32,
    identity3: u32,
    identity4: u32,
    identity5: u32,
    identity6: u32,
    identity7: u32,
) -> i32 {
    let identity = volume_identity([identity0, identity1, identity2, identity3, identity4, identity5, identity6, identity7]);
    match crate::rootfs::mount_kifs_v3(Box::new(HostOverlayStorage), identity) {
        Ok(()) => 1,
        Err(error) => -(error as i32),
    }
}

/// Open an explicitly selected disposable checkpoint with a journal in slot 2.
/// Success returns 1: the volume's checksum is CRC32C. The retired SHA-256
/// revision, reported as 0 before, is refused with `EOPNOTSUPP`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_mount_kifs_v3_journaled(
    initialize: u32,
    id0: u32, id1: u32, id2: u32, id3: u32,
    id4: u32, id5: u32, id6: u32, id7: u32,
) -> i32 {
    if initialize > 1 { return -(Errno::EINVAL as i32); }
    let identity = volume_identity([id0, id1, id2, id3, id4, id5, id6, id7]);
    match crate::rootfs::mount_kifs_v3_journaled(
        Box::new(HostOverlayStorage),
        Box::new(HostOverlayCompactionStorage),
        identity,
        initialize == 1,
    ) {
        Ok(()) => 1,
        Err(error) => -(error as i32),
    }
}

fn volume_identity(words: [u32; 8]) -> [u8; 32] {
    let mut identity = [0; 32];
    for (word, bytes) in words.into_iter().zip(identity.chunks_exact_mut(4)) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    identity
}

/// Stage and trial a quiescent saved computer while retaining its mounted journal.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_stage_saved_kifs_v3(
    target_slot: u32, development_volume: u32,
    identity0: u32, identity1: u32, identity2: u32, identity3: u32,
    identity4: u32, identity5: u32, identity6: u32, identity7: u32,
) -> i32 {
    if development_volume > 1 { return -(Errno::EINVAL as i32); }
    let identity = volume_identity([identity0, identity1, identity2, identity3, identity4, identity5, identity6, identity7]);
    let result = persistent_storage_slot(target_slot).and_then(|target| {
        crate::rootfs::stage_saved_kifs_v3(target, development_volume == 1, identity, |request, bytes| match request {
            crate::rootfs::ByteReq::Image { offset } => WasmHostIO.image_read(bytes, offset),
            _ => Err(Errno::ENOTSUP),
        })
    });
    match result { Ok(()) => 0, Err(error) => -(error as i32) }
}

fn read_physical_persistent_image(offset: u64, destination: &mut [u8]) -> Result<usize, Errno> {
    WasmHostIO.image_read(destination, offset)
}

/// Make a new computer's disk of the loaded image. The volume slot gets it and
/// the compaction slot its journal. Both are empty, but the volume may already
/// hold the bytes of a KIFS v3 image: then nothing is copied. The host mounts
/// the pair once its controls name it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_install_image(
    id0: u32, id1: u32, id2: u32, id3: u32,
    id4: u32, id5: u32, id6: u32, id7: u32,
) -> i32 {
    let identity = volume_identity([id0, id1, id2, id3, id4, id5, id6, id7]);
    let (volume, journal) = (HostOverlayStorage, HostOverlayCompactionStorage);
    let result = crate::rootfs::install_image(volume, journal, identity, |request, bytes| match request {
        crate::rootfs::ByteReq::Image { offset } => WasmHostIO.image_read(bytes, offset),
        _ => Err(Errno::ENOTSUP),
    });
    match result { Ok(()) => 0, Err(error) => -(error as i32) }
}

/// Flush the initial log without replacing the mounted legacy source.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_initialize_saved_kifs_journal(
    id0: u32, id1: u32, id2: u32, id3: u32,
    id4: u32, id5: u32, id6: u32, id7: u32,
) -> i32 {
    let identity = volume_identity([id0, id1, id2, id3, id4, id5, id6, id7]);
    match crate::rootfs::initialize_saved_kifs_journal(
        HostOverlayStorage, HostOverlayCompactionStorage, identity,
    ) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_kifs_compaction_needed() -> i32 {
    match crate::rootfs::kifs_compaction_needed() {
        Ok(needed) => i32::from(needed), Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_prepare_kifs_handoff(
    id0: u32, id1: u32, id2: u32, id3: u32, id4: u32, id5: u32, id6: u32, id7: u32,
) -> i32 {
    let identity = volume_identity([id0, id1, id2, id3, id4, id5, id6, id7]);
    let result = fence_all_mapped_files().and_then(|()| {
        crate::rootfs::prepare_kifs_handoff(Box::new(HostOverlayTargetStorage), identity)
    });
    match result { Ok(()) => 0, Err(error) => -(error as i32) }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_activate_kifs_handoff() -> i32 {
    match crate::rootfs::activate_kifs_handoff(Box::new(HostOverlayStorage)) {
        Ok(()) => 0, Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_cancel_kifs_handoff() -> i32 {
    match crate::rootfs::cancel_kifs_handoff() { Ok(()) => 0, Err(error) => -(error as i32) }
}

/// Prepare a journal checkpoint in the existing spare overlay slot.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_prepare_kifs_journal_checkpoint(
    id0: u32, id1: u32, id2: u32, id3: u32, id4: u32, id5: u32, id6: u32, id7: u32,
) -> i32 {
    let identity = volume_identity([id0, id1, id2, id3, id4, id5, id6, id7]);
    // A full log refuses the fence's writeback with EAGAIN, and only this
    // checkpoint can empty it. Pages that could not be written stay dirty in
    // their backings and reach the successor log after the handoff.
    let result = match fence_all_mapped_files() {
        Ok(()) | Err(Errno::EAGAIN) => crate::rootfs::prepare_kifs_journal_checkpoint(
            Box::new(HostOverlayTargetStorage), identity, Box::new(HostOverlayStorage),
        ),
        Err(error) => Err(error),
    };
    match result { Ok(()) => 0, Err(error) => -(error as i32) }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_prepare_kifs_journal_log() -> i32 {
    match crate::rootfs::prepare_kifs_journal_log(
        Box::new(HostOverlayTargetStorage), Box::new(HostOverlayCompactionStorage),
    ) {
        Ok(()) => 0, Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_cancel_kifs_journal_handoff() -> i32 {
    match crate::rootfs::cancel_kifs_journal_handoff() { Ok(()) => 0, Err(error) => -(error as i32) }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_activate_kifs_journal_handoff() -> i32 {
    match crate::rootfs::finish_kifs_journal_handoff(Ok(())) {
        Ok(()) => 0, Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_load_persistent_image(
    image_len_lo: u32,
    image_len_hi: u32,
    digest0: u32,
    digest1: u32,
    digest2: u32,
    digest3: u32,
    digest4: u32,
    digest5: u32,
    digest6: u32,
    digest7: u32,
    data_pages: u32,
    index_pages: u32,
) -> i32 {
    let mut expected = [0; 32];
    for (index, word) in [digest0, digest1, digest2, digest3, digest4, digest5, digest6, digest7].into_iter().enumerate() {
        expected[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    let cache = match crate::persistent_image::CacheConfig::from_host_limits(data_pages as usize, index_pages as usize) {
        Ok(cache) => cache,
        Err(error) => return -(error as i32),
    };
    let physical_length = (u64::from(image_len_hi) << 32) | u64::from(image_len_lo);
    let mut host = WasmHostIO;
    match crate::rootfs::load_persistent_image(
        physical_length,
        expected,
        cache,
        read_physical_persistent_image,
        |request, bytes| match request {
            crate::rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, bytes, offset, size),
            crate::rootfs::ByteReq::DiscardDeferred { uri } => {
                host.discard_deferred(&uri);
                Ok(0)
            }
            crate::rootfs::ByteReq::Image { offset } => host.image_read(bytes, offset),
        },
    ) {
        Ok(count) => {
            crate::rootfs::record_root_image_loaded(&mut host, count);
            i32::try_from(count).unwrap_or(i32::MAX)
        }
        Err(error) => -(error as i32),
    }
}

struct HostOverlayTargetStorage;

struct HostOverlayCompactionStorage;

impl crate::persistent_overlay::OverlayStorage for HostOverlayStorage {
    fn len(&mut self) -> Result<u64, Errno> {
        host_storage()?;
        let length = unsafe { host_overlay_len() };
        u64::try_from(length).map_err(|_| Errno::EIO)
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        host_storage()?;
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let len = u32::try_from(dst.len()).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_read(offset, dst.as_mut_ptr(), len) })
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        host_storage()?;
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let len = u32::try_from(src.len()).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_write(offset, src.as_ptr(), len) })
    }

    fn flush(&mut self) -> Result<(), Errno> {
        host_storage()?;
        i32_to_result(unsafe { host_overlay_flush() })
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        host_storage()?;
        let len = i64::try_from(len).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_truncate(len) })
    }
}

impl crate::persistent_overlay::OverlayStorage for HostOverlayTargetStorage {
    fn len(&mut self) -> Result<u64, Errno> {
        host_storage()?;
        let length = unsafe { host_overlay_target_len() };
        u64::try_from(length).map_err(|_| Errno::EIO)
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        host_storage()?;
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let len = u32::try_from(dst.len()).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_target_read(offset, dst.as_mut_ptr(), len) })
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        host_storage()?;
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let len = u32::try_from(src.len()).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_target_write(offset, src.as_ptr(), len) })
    }

    fn flush(&mut self) -> Result<(), Errno> {
        host_storage()?;
        i32_to_result(unsafe { host_overlay_target_flush() })
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        host_storage()?;
        let len = i64::try_from(len).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_target_truncate(len) })
    }
}

impl crate::persistent_overlay::OverlayStorage for HostOverlayCompactionStorage {
    fn len(&mut self) -> Result<u64, Errno> {
        host_storage()?;
        let length = unsafe { host_overlay_compaction_len() };
        u64::try_from(length).map_err(|_| Errno::EIO)
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        host_storage()?;
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let len = u32::try_from(dst.len()).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_compaction_read(offset, dst.as_mut_ptr(), len) })
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        host_storage()?;
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let len = u32::try_from(src.len()).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_compaction_write(offset, src.as_ptr(), len) })
    }

    fn flush(&mut self) -> Result<(), Errno> {
        host_storage()?;
        i32_to_result(unsafe { host_overlay_compaction_flush() })
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        host_storage()?;
        let len = i64::try_from(len).map_err(|_| Errno::EOVERFLOW)?;
        i32_to_result(unsafe { host_overlay_compaction_truncate(len) })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_persistence_recovery_is_pristine() -> u32 {
    u32::from(crate::rootfs::persistence_recovery_is_pristine())
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_enable_fixed_persistence(
    image_len_lo: u32,
    image_len_hi: u32,
) -> i32 {
    enable_rootfs_persistence(image_len_lo, image_len_hi, None, false)
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_enable_fixed_persistence_indexed(
    image_len_lo: u32,
    image_len_hi: u32,
    checkpoint_end_lo: u32,
    checkpoint_end_hi: u32,
) -> i32 {
    let checkpoint_end = (u64::from(checkpoint_end_hi) << 32) | u64::from(checkpoint_end_lo);
    enable_rootfs_persistence(image_len_lo, image_len_hi, Some(checkpoint_end), false)
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_convert_unindexed_fixed_persistence() -> i32 {
    let mut source = HostOverlayStorage;
    let base_digest = match runtime_core::persistent_overlay::read_overlay_base_digest(&mut source) {
        Ok(digest) => digest,
        Err(error) => return -(error as i32),
    };
    match runtime_core::persistent_overlay::convert_unindexed_fixed_journal(
        &mut source,
        HostOverlayTargetStorage,
        HostOverlayCompactionStorage,
        base_digest,
    ) {
        Ok(_) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_convert_unindexed_resizable_persistence() -> i32 {
    let mut source = HostOverlayStorage;
    let base_digest = match runtime_core::persistent_overlay::read_overlay_base_digest(&mut source) {
        Ok(digest) => digest,
        Err(error) => return -(error as i32),
    };
    match runtime_core::persistent_overlay::convert_unindexed_resizable_journal(
        &mut source,
        HostOverlayTargetStorage,
        HostOverlayCompactionStorage,
        base_digest,
    ) {
        Ok(_) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_enable_resizable_persistence(
    image_len_lo: u32,
    image_len_hi: u32,
) -> i32 {
    enable_rootfs_persistence(image_len_lo, image_len_hi, None, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_enable_resizable_persistence_indexed(
    image_len_lo: u32,
    image_len_hi: u32,
    checkpoint_end_lo: u32,
    checkpoint_end_hi: u32,
) -> i32 {
    let checkpoint_end = (u64::from(checkpoint_end_hi) << 32) | u64::from(checkpoint_end_lo);
    enable_rootfs_persistence(image_len_lo, image_len_hi, Some(checkpoint_end), true)
}

fn enable_rootfs_persistence(
    image_len_lo: u32,
    image_len_hi: u32,
    checkpoint_end: Option<u64>,
    resizable: bool,
) -> i32 {
    let image_len = (u64::from(image_len_hi) << 32) | u64::from(image_len_lo);
    let mut host = WasmHostIO;
    let base_digest = if let Some(binding) = crate::rootfs::persistent_image_binding() {
        if binding.physical_length != image_len { return -(Errno::EINVAL as i32); }
        binding.digest
    } else {
        if crate::rootfs::image_length() != Some(image_len) { return -(Errno::EINVAL as i32); }
        let mut digest = Sha256::new();
        let mut bytes = [0u8; 64 * 1024];
        let mut offset = 0u64;
        while offset < image_len {
            let length = usize::try_from((image_len - offset).min(bytes.len() as u64))
                .unwrap_or(bytes.len());
            let read = match host.image_read(&mut bytes[..length], offset) {
                Ok(read) if read > 0 && read <= length => read,
                _ => return -(Errno::EIO as i32),
            };
            digest.update(&bytes[..read]);
            offset += read as u64;
        }
        digest.finalize().into()
    };
    let mut image_source = |request, bytes: &mut [u8]| match request {
        crate::rootfs::ByteReq::Image { offset } => host.image_read(bytes, offset),
        _ => Err(Errno::ENOSYS),
    };
    let result = match (checkpoint_end, resizable) {
        (Some(end), true) => crate::rootfs::enable_resizable_persistence_indexed(
            Box::new(HostOverlayStorage),
            Box::new(HostOverlayTargetStorage),
            base_digest,
            end,
            &mut image_source,
        ),
        (None, true) => {
            crate::rootfs::enable_resizable_persistence(Box::new(HostOverlayStorage), base_digest, &mut image_source)
        }
        (Some(end), false) => crate::rootfs::enable_fixed_persistence_indexed(
            Box::new(HostOverlayStorage),
            Box::new(HostOverlayTargetStorage),
            base_digest,
            end,
            &mut image_source,
        ),
        (None, false) => {
            crate::rootfs::enable_fixed_persistence(Box::new(HostOverlayStorage), base_digest, &mut image_source)
        }
    };
    match result {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_sync_persistence() -> i32 {
    match crate::rootfs::sync_persistence() {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

fn sync_rootfs_mappings_and_persistence() -> Result<(), Errno> {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.has_file_backings() {
        let mut io = WasmSharedMappingIo::for_table(table);
        table
            .flush_file_backings_matching(&runtime_core::rootfs::is_rootfs_file_handle, &mut io)?;
    }
    crate::rootfs::sync_persistence()
}

fn flush_rootfs_file_mappings(fd: i32) -> Result<(), Errno> {
    let (_gkl, proc) = unsafe { get_process() };
    let rootfs_handle = proc
        .fd_table
        .get(fd)
        .ok()
        .and_then(|entry| proc.ofd_table.get(entry.ofd_ref.0))
        .filter(|ofd| ofd.file_type == FileType::Regular && !ofd.is_path_only())
        .map(|ofd| ofd.host_handle)
        .filter(|handle| runtime_core::rootfs::is_rootfs_file_handle(*handle));
    if let Some(handle) = rootfs_handle {
        let table = unsafe { crate::memory::global_shared_mapping_table() };
        if table.has_file_backings() {
            let mut io = WasmSharedMappingIo::for_table(table);
            table.flush_file_backings_matching(
                &|backing_handle| backing_handle == handle,
                &mut io,
            )?;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_checkpoint_prepared_persistence(index_slot: u32) -> i32 {
    match persistent_storage_slot(index_slot).and_then(crate::rootfs::checkpoint_prepared_persistence) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

fn persistent_storage_slot(slot: u32) -> Result<Box<dyn crate::persistent_overlay::OverlayStorage + Send>, Errno> {
    match slot {
        0 => Ok(Box::new(HostOverlayStorage)),
        1 => Ok(Box::new(HostOverlayTargetStorage)),
        2 => Ok(Box::new(HostOverlayCompactionStorage)),
        _ => Err(Errno::EINVAL),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_prepare_persistence_compaction(target_slot: u32) -> i32 {
    match persistent_storage_slot(target_slot).and_then(crate::rootfs::prepare_persistence_compaction) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_activate_persistence_compaction() -> i32 {
    match crate::rootfs::activate_persistence_compaction() {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_cancel_persistence_compaction() {
    crate::rootfs::cancel_persistence_compaction();
}

/// Enable (nonzero) or disable (zero) in-kernel rootfs authority over `/`. The
/// host calls this at boot after the kernel has loaded the image
/// (`kernel_rootfs_load_image`); from then on the host only serves image and
/// deferred bytes. Returns the previous state (0/1).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_rootfs_enabled(enabled: i32) -> i32 {
    crate::rootfs::set_enabled(enabled != 0) as i32
}

/// Publish whether the overlay's `/` mount is `nosuid` (nonzero) or set-ID
/// honoring (zero). The host calls this at boot, after loading the image and
/// before enabling rootfs authority, with the resolved `/` mount-spec flag.
/// Defaults set-ID honoring, so a setuid/setgid binary staged in the overlay
/// (for example `/usr/bin/login`) elevates through exec exactly as on the host
/// `/` mount; an explicitly `nosuid` mount drops the bits. Returns the previous
/// state (0/1). See `rootfs::set_nosuid`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_rootfs_nosuid(nosuid: i32) -> i32 {
    crate::rootfs::set_nosuid(nosuid != 0) as i32
}

/// Set how many processors the machine reports through `sysconf` and
/// `sched_getaffinity`: the processors the host can run guest workers on.
/// The host calls this once at boot, before any guest runs, so programs
/// that size their work by the processor count, such as `make -j$(nproc)`,
/// see one number for their whole life. The count is clamped to between 1
/// and the 32 processors the affinity mask can name. Returns the count
/// stored. Without the call the machine has one processor.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_cpu_count(count: u32) -> u32 {
    syscalls::set_online_cpus(count)
}

/// Report the host machine's memory and load, which `sysinfo` returns:
/// `total_ram` and `free_ram` in bytes, and the 1-, 5- and 15-minute load
/// averages in Linux's fixed point (the load times 65536). The host calls
/// this at boot and again just before the kernel services each `sysinfo`,
/// so programs read current figures. A free figure above the total is
/// clamped to it. Returns 0. Without the call, `sysinfo` fails with ENOSYS
/// rather than report figures nobody measured.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_machine_usage(
    total_ram: u64,
    free_ram: u64,
    load_1: u32,
    load_5: u32,
    load_15: u32,
) -> i32 {
    syscalls::set_machine_usage(syscalls::MachineUsage {
        total_ram,
        free_ram,
        loads: [load_1, load_5, load_15],
    });
    0
}

/// Register the set of *foreign* mount prefixes still mounted under `/` after
/// the host hands `/` ownership to the overlay (for example `/var/lib/kandelo-tests/runner`
/// session-seed host mounts and extra `HostFileSystem` mounts). `ptr..len` is a NUL-separated list of canonical absolute mount
/// points in kernel Wasm memory. The overlay must not claim paths at or under
/// these prefixes — they belong to a sibling filesystem and must fall through
/// to the host mount. The host calls this once at boot, after loading the
/// image and before enabling rootfs authority. Returns the number of
/// prefixes registered (>=0). See `rootfs::set_foreign_prefixes`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_set_foreign_prefixes(ptr: *const u8, len: u32) -> i32 {
    let buf: &[u8] = if len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(ptr, len as usize) }
    };
    i32::try_from(crate::rootfs::set_foreign_prefixes(buf)).unwrap_or(i32::MAX)
}

/// Attach a host directory handle to each registered foreign mount, naming that
/// mount's root directory.
///
/// This is the anchor of the handle-only host filesystem contract. Every host
/// file operation under a foreign mount starts from that mount's root handle and
/// steps one path component at a time through `host_openat`, so the host resolves
/// at most a single component and never receives a guest path, a mount prefix, a
/// `..`, or a symlink chain.
///
/// `ptr..len` is a sequence of self-describing records in kernel Wasm memory,
/// each an 8-byte little-endian `i64` root handle followed by the mount's
/// canonical prefix bytes and a NUL terminator. Records bind by prefix name
/// rather than by position: the host's own mount table and the prefix list it
/// published through `kernel_rootfs_set_foreign_prefixes` are not guaranteed to
/// share an ordering, so a positional payload would bind two orderings that can
/// differ.
///
/// This is a separate export rather than an extension of
/// `kernel_rootfs_set_foreign_prefixes` so that the host component which owns
/// the directory-handle table is also the component that publishes the handles,
/// and so that the change is visible to the ABI snapshot as a new signature
/// rather than as a silent reinterpretation of an existing export's payload.
///
/// The host calls this after registering prefixes and before enabling rootfs
/// authority. Returns the number of records that attached to a registered mount
/// (>=0). A foreign mount left without a root handle has no host directory
/// capability; operations under it fail with `ENOSYS` rather than falling back
/// to name resolution. See `rootfs::set_foreign_mount_roots`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_set_foreign_mount_roots(
    roots_ptr: *const u8,
    roots_len: u32,
) -> i32 {
    let buf: &[u8] = if roots_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(roots_ptr, roots_len as usize) }
    };
    i32::try_from(crate::rootfs::set_foreign_mount_roots(buf)).unwrap_or(i32::MAX)
}

/// Publish the wall-clock time the rootfs overlay stamps onto metadata
/// mutations and onto base entries that carry no time of their own. The host
/// calls this once at boot before loading the image (so such entries are not
/// epoch-stamped), and the syscall layer refreshes it before each mutating rootfs op.
///
/// `sec` is split into two 32-bit words (like the `host_pread` offset) so no
/// 64-bit value crosses the JS boundary — the host convention never passes i64
/// parameters to kernel exports.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_rootfs_now(sec_lo: u32, sec_hi: u32, nsec: u32) -> i32 {
    // An image-build kernel's wall clock is the build's epoch, whatever the
    // host's clock says (`image_build_determinism`).
    if let Some(epoch) = crate::image_build_determinism::epoch_sec() {
        // Deterministic image mode validates its epoch against i64::MAX.
        crate::rootfs::set_now(epoch as i64, 0);
        return 0;
    }
    let sec = (i64::from(sec_hi as i32) << 32) | i64::from(sec_lo);
    crate::rootfs::set_now(sec, nsec);
    0
}

/// Put this kernel in deterministic image-build mode: `CLOCK_REALTIME` reads
/// count up from `epoch` and every entropy read draws from a stream seeded by
/// the 64-bit `seed` (see `runtime_core::image_build_determinism` for the
/// design and the security boundary). Both are split into 32-bit words, like
/// `kernel_set_rootfs_now`, so no kernel memory is borrowed.
///
/// Only an image builder calls this, through the Node host's
/// `imageBuildDeterminism` option; no syscall reaches it. It must be the
/// first thing that happens to a kernel: it is refused with `EBUSY` once any
/// user process exists or when the mode is already set, so a kernel that has
/// run a guest on real entropy is never switched, and a seeded kernel is
/// never switched back. `EINVAL` for an epoch beyond `i64::MAX` seconds.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_image_build_determinism(
    seed_lo: u32,
    seed_hi: u32,
    epoch_lo: u32,
    epoch_hi: u32,
) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if table.has_allocated_user_tasks() {
        return -(Errno::EBUSY as i32);
    }
    let seed = (((seed_hi as u64) << 32) | (seed_lo as u64)).to_le_bytes();
    let epoch = ((epoch_hi as u64) << 32) | (epoch_lo as u64);
    match crate::image_build_determinism::enable(&seed, epoch) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Read up to `buf_len` bytes at `offset` from the rootfs file named by the path
/// bytes `path_ptr..path_len`, into kernel memory `buf_ptr..buf_len`. Host-facing
/// because the kernel owns `/`: the host reads current `/` bytes through the
/// overlay (copy-on-written bytes directly; an unmodified base file's bytes
/// from the image via `host_image_read`, or a deferred file's from the
/// kernel's resolved-resource store). `offset` is split into lo/hi
/// words (host convention: no i64 crosses the boundary). Returns bytes read (>=0,
/// 0 at EOF) or a negative errno. See `rootfs::read_file_at`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_read_file(
    path_ptr: *const u8,
    path_len: u32,
    offset_lo: u32,
    offset_hi: i32,
    buf_ptr: usize,
    buf_len: usize,
) -> i32 {
    // A host read observes stores already made through a mapping; see
    // `fence_channel_storage`. The path is not resolved here, so every
    // mapped file is fenced (free when nothing is mapped).
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    if buf_len > i32::MAX as usize {
        return -(Errno::EOVERFLOW as i32);
    }
    if buf_len != 0 && (buf_ptr == 0 || buf_ptr.checked_add(buf_len).is_none()) {
        return -(Errno::EFAULT as i32);
    }
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    let buf: &mut [u8] = if buf_len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, buf_len) }
    };
    let offset = ((offset_hi as i64) << 32) | i64::from(offset_lo);
    // The kernel owns the scratch mounts as well as `/`: a host read of a
    // scratch path is answered by tmpfs, not by whatever the image carries
    // under the same name.
    if crate::tmpfs::claims_path(path) {
        return match crate::tmpfs::read_file_at(path, offset, buf) {
            Ok(read) => read as i32,
            Err(error) => -(error as i32),
        };
    }
    let mut host = WasmHostIO;
    match crate::rootfs::read_file_at(path, offset, buf, |req, b| match req {
        crate::rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, b, offset, size),
        crate::rootfs::ByteReq::DiscardDeferred { uri } => {
            host.discard_deferred(&uri);
            Ok(0)
        }
        crate::rootfs::ByteReq::Image { offset } => host.image_read(b, offset),
    }) {
        Ok(read) => read as i32,
        Err(error) => -(error as i32),
    }
}

/// Write `buf_len` bytes at `offset` from kernel memory `buf_ptr..buf_len` to the
/// rootfs file named by `path_ptr..path_len`, creating it if absent. When
/// `truncate` is nonzero the file is emptied first and its mode set to `mode`
/// (the host "replace this whole file" contract); otherwise the bytes land at
/// `offset` and an existing file's mode is preserved (chunked continuation).
/// Host-facing so the host's `/` writes land in the authoritative overlay and are
/// visible to live guests. Returns bytes written (>=0) or a negative errno. See
/// `rootfs::write_file_at`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_write_file(
    path_ptr: *const u8,
    path_len: u32,
    offset_lo: u32,
    offset_hi: i32,
    buf_ptr: usize,
    buf_len: usize,
    mode: u32,
    truncate: i32,
) -> i32 {
    // A host write lands after stores already made through a mapping, rather
    // than being overwritten by them at a later publication; see
    // `fence_channel_storage`.
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    if buf_len > i32::MAX as usize {
        return -(Errno::EOVERFLOW as i32);
    }
    if buf_len != 0 && (buf_ptr == 0 || buf_ptr.checked_add(buf_len).is_none()) {
        return -(Errno::EFAULT as i32);
    }
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    let buf: &[u8] = if buf_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, buf_len) }
    };
    let offset = ((offset_hi as i64) << 32) | i64::from(offset_lo);
    // Scratch paths are tmpfs's; see `kernel_rootfs_read_file`.
    if crate::tmpfs::claims_path(path) {
        return match crate::tmpfs::write_file_at(path, offset, buf, mode, truncate != 0) {
            Ok(written) => written as i32,
            Err(error) => -(error as i32),
        };
    }
    let mut host = WasmHostIO;
    match crate::rootfs::write_file_at(
        path,
        offset,
        buf,
        mode,
        truncate != 0,
        |req, b| match req {
            crate::rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, b, offset, size),
            crate::rootfs::ByteReq::DiscardDeferred { uri } => {
                host.discard_deferred(&uri);
                Ok(0)
            }
            crate::rootfs::ByteReq::Image { offset } => host.image_read(b, offset),
        },
    ) {
        Ok(written) => written as i32,
        Err(error) => -(error as i32),
    }
}

/// Atomically rename a staged entry in the kernel-owned namespace. Both paths
/// are canonical absolute paths lent from the host's kernel scratch allocation.
/// The existing VFS rename keeps open readers on the previous inode alive.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_rename_file(
    old_ptr: *const u8,
    old_len: u32,
    new_ptr: *const u8,
    new_len: u32,
) -> i32 {
    if old_len == 0 || new_len == 0 {
        return -(Errno::ENOENT as i32);
    }
    if old_ptr.is_null() || new_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    let old = unsafe { core::slice::from_raw_parts(old_ptr, old_len as usize) };
    let new = unsafe { core::slice::from_raw_parts(new_ptr, new_len as usize) };
    match syscalls::rename_kernel_file(&mut WasmHostIO, old, new) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Remove the non-directory rootfs entry named by `path_ptr..path_len`.
/// Returns 0 or a negative errno (`ENOENT` when nothing is there, `EISDIR` for
/// a directory). Host-facing so a host that stages files into the kernel-owned
/// `/` between process spawns (the browser's `unlinkFileFromVfs`) can remove
/// them again through the authority that owns them; the host has no `/` mount
/// of its own to unlink from. See `rootfs::unlink`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_unlink_file(path_ptr: *const u8, path_len: u32) -> i32 {
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    // Scratch paths are tmpfs's; see `kernel_rootfs_read_file`.
    let removed = if crate::tmpfs::claims_path(path) {
        crate::tmpfs::unlink(path)
    } else {
        crate::rootfs::unlink(path)
    };
    match removed {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Give the rootfs directory named by `path_ptr..path_len` an owner and a mode,
/// making it and the directories above it if they are missing. Returns 0 or a
/// negative errno (`ENOTDIR` for an entry of another kind, `EROFS` for the
/// kernel's scratch paths, whose layout the image declares). Host-facing so a
/// host can finish a new computer's disk before anything runs on it. See
/// `rootfs::prepare_directory`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_prepare_directory(
    path_ptr: *const u8, path_len: u32, mode: u32, uid: u32, gid: u32,
) -> i32 {
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    if crate::tmpfs::claims_path(path) {
        return -(Errno::EROFS as i32);
    }
    match crate::rootfs::prepare_directory(path, mode, uid, gid) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Return the mode bits (type + permissions, `st_mode & 0xffff`) of the rootfs
/// entry named by `path_ptr..path_len`, or a negative errno. Host-facing so the
/// `read_vfs_file` includeMode variant reports the authoritative overlay mode
/// rather than a stale base-image mode. No symlink follow
/// (the includeMode consumers stage plain regular files).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_stat_mode(path_ptr: *const u8, path_len: u32) -> i32 {
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    // Scratch paths are tmpfs's; see `kernel_rootfs_read_file`.
    let stat = if crate::tmpfs::claims_path(path) {
        crate::tmpfs::lstat(path)
    } else {
        crate::rootfs::lstat(path)
    };
    match stat {
        Ok(stat) => (stat.st_mode & 0xffff) as i32,
        Err(error) => -(error as i32),
    }
}

// Each worker reads a snapshot synchronously inside one kernel entry. The
// caches own only copied metadata, never inode/guest references. Locks cover
// cache replacement/copy alone; namespace walks and host callbacks run outside.
static INSPECTION_DIRECTORY: spin::Mutex<crate::IoBuffer<u8>> = spin::Mutex::new(crate::IoBuffer::new());
static INSPECTION_URLS: spin::Mutex<crate::IoBuffer<u8>> = spin::Mutex::new(crate::IoBuffer::new());

fn inspection_init() -> Result<&'static Process, Errno> {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.ensure_init()?;
    table.get(crate::process_table::SYNTHETIC_INIT_PID).ok_or(Errno::ESRCH)
}

fn append_inspection_blob(out: &mut crate::IoBuffer<u8>, bytes: &[u8]) -> Result<(), Errno> {
    let len = u32::try_from(bytes.len()).map_err(|_| Errno::EOVERFLOW)?;
    out.try_reserve(bytes.len().checked_add(4).ok_or(Errno::ENOMEM)?)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

// repr(C) includes padding. Never read it as bytes: initialize the wire record
// and copy each declared field using the authoritative Rust layout instead.
fn append_inspection_stat(out: &mut crate::IoBuffer<u8>, stat: &WasmStat) -> Result<(), Errno> {
    let start = out.len();
    out.try_reserve(size_of::<WasmStat>())?;
    out.extend_from_slice(&[0u8; size_of::<WasmStat>()]);
    macro_rules! field {
        ($field:ident) => {{
            let at = start + core::mem::offset_of!(WasmStat, $field);
            let bytes = stat.$field.to_le_bytes();
            out[at..at + bytes.len()].copy_from_slice(&bytes);
        }};
    }
    field!(st_dev);
    field!(st_ino);
    field!(st_mode);
    field!(st_nlink);
    field!(st_uid);
    field!(st_gid);
    field!(st_size);
    field!(st_atime_sec);
    field!(st_atime_nsec);
    field!(st_mtime_sec);
    field!(st_mtime_nsec);
    field!(st_ctime_sec);
    field!(st_ctime_nsec);
    field!(_pad);
    field!(st_rdev);
    field!(st_blksize);
    field!(st_blocks);
    Ok(())
}

fn read_inspection_chunk(cache: &spin::Mutex<crate::IoBuffer<u8>>, offset: u32, out: &mut [u8]) -> i32 {
    let mut bytes = cache.lock();
    let offset = offset as usize;
    if offset >= bytes.len() {
        *bytes = crate::IoBuffer::new();
        return 0;
    }
    let count = out.len().min(bytes.len() - offset);
    out[..count].copy_from_slice(&bytes[offset..offset + count]);
    count as i32
}

/// Host inspection is privileged like image export and staging. The real,
/// immutable init record supplies root credentials to the normal namespace
/// walker; no guest process is created or changed. Output uses WasmStat.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_inspect_stat(
    path_ptr: *const u8,
    path_len: u32,
    out_ptr: *mut WasmStat,
    out_len: u32,
) -> i32 {
    if path_ptr.is_null() || out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if out_len < size_of::<WasmStat>() as u32 {
        return -(Errno::EINVAL as i32);
    }
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    match inspection_init().and_then(|process| syscalls::inspect_namespace_stat(process, &mut WasmHostIO, path, true)) {
        Ok(stat) => {
            unsafe {
                out_ptr.write_unaligned(stat);
            }
            0
        }
        Err(error) => -(error as i32),
    }
}

/// Read a regular file for worker inspection, following namespace symlinks
/// across rootfs, tmpfs and foreign mounts. Data never escapes kernel scratch.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_inspect_read_file(
    path_ptr: *const u8,
    path_len: u32,
    offset_lo: u32,
    offset_hi: i32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    // A host read observes stores already made through a mapping; see
    // `fence_channel_storage`. The path is not resolved here, so every
    // mapped file is fenced (free when nothing is mapped).
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    if path_ptr.is_null() || buf_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if buf_len > i32::MAX as u32 {
        return -(Errno::EOVERFLOW as i32);
    }
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let offset = ((offset_hi as i64) << 32) | i64::from(offset_lo);
    match inspection_init().and_then(|process| syscalls::inspect_namespace_read_file(process, &mut WasmHostIO, path, offset, buf)) {
        Ok(read) => read as i32,
        Err(error) => -(error as i32),
    }
}

/// The version of a regular file's content, or zero when it has none a host may
/// share (`syscalls::inspect_namespace_file_version`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_inspect_file_version(path_ptr: *const u8, path_len: u32) -> i32 {
    // As in `kernel_rootfs_inspect_read_file`: a store through a mapping
    // changes the content.
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    if path_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    match inspection_init()
        .and_then(|process| syscalls::inspect_namespace_file_version(process, &mut WasmHostIO, path))
    {
        Ok(version) => version,
        Err(error) => -(error as i32),
    }
}

/// Admit the installed translation of the library whose bytes hash to the 32
/// bytes at `digest_ptr`, and replace them with the SHA-256 of the admitted
/// bytes (`side_module_variant::admit_installed_variant`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_library_variant_admit(digest_ptr: *mut u8, digest_len: u32) -> i32 {
    if digest_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if digest_len != 32 {
        return -(Errno::EINVAL as i32);
    }
    let mut source = [0u8; 32];
    source.copy_from_slice(unsafe { slice::from_raw_parts(digest_ptr, 32) });
    match inspection_init().and_then(|process| {
        crate::side_module_variant::admit_installed_variant(process, &mut WasmHostIO, &source)
    }) {
        Ok(digest) => {
            unsafe { slice::from_raw_parts_mut(digest_ptr, 32) }.copy_from_slice(&digest);
            0
        }
        Err(error) => -(error as i32),
    }
}

/// Stream one live directory snapshot. Each record is a length-prefixed name,
/// WasmStat, and a length-prefixed symlink target (empty for other entries).
/// Offset zero replaces the snapshot; reading EOF releases the cache.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_inspect_directory(
    path_ptr: *const u8,
    path_len: u32,
    offset: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    if path_ptr.is_null() || out_ptr.is_null() || out_len == 0 || out_len > i32::MAX as u32 {
        return -(Errno::EINVAL as i32);
    }
    if offset == 0 {
        *INSPECTION_DIRECTORY.lock() = crate::IoBuffer::new();
        let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
        let snapshot = (|| -> Result<crate::IoBuffer<u8>, Errno> {
            let mut bytes = crate::IoBuffer::new();
            for (name, stat, target) in
                syscalls::inspect_namespace_directory(inspection_init()?, &mut WasmHostIO, path)?
            {
                append_inspection_blob(&mut bytes, &name)?;
                append_inspection_stat(&mut bytes, &stat)?;
                append_inspection_blob(&mut bytes, target.as_deref().unwrap_or(b""))?;
            }
            Ok(bytes)
        })();
        match snapshot {
            Ok(bytes) => *INSPECTION_DIRECTORY.lock() = bytes,
            Err(error) => return -(error as i32),
        }
    }
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    read_inspection_chunk(&INSPECTION_DIRECTORY, offset, out)
}

/// Enumerate the whole validated image's lazy transport cohort on first use.
/// Paths are served by Node's asynchronous resolver, outside the syscall worker.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_lazy_resource_limits(
    offset: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    if out_ptr.is_null() || out_len == 0 || out_len > i32::MAX as u32 {
        return -(Errno::EINVAL as i32);
    }
    if offset == 0 {
        *INSPECTION_URLS.lock() = crate::IoBuffer::new();
        let mut bytes = crate::IoBuffer::new();
        let resources = match crate::rootfs::lazy_resource_limits() {
            Ok(resources) => resources,
            Err(error) => return -(error as i32),
        };
        for (url, size) in resources {
            if let Err(error) = append_inspection_blob(&mut bytes, &url) {
                return -(error as i32);
            }
            if let Err(error) = bytes.try_reserve(size_of::<u64>()) { return -(error as i32); }
            bytes.extend_from_slice(&size.to_le_bytes());
        }
        *INSPECTION_URLS.lock() = bytes;
    }
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    read_inspection_chunk(&INSPECTION_URLS, offset, out)
}

/// Copy up to `buf_len` bytes of the overlay tree export (RXPT metadata buffer,
/// see `rootfs::export_tree`) at byte `offset` into kernel memory
/// `buf_ptr..buf_len`. Returns bytes copied (>=0, 0 at end of buffer) or a
/// negative errno. A metadata-only view of the authoritative overlay tree; its
/// caller is the host test suite (the image a host saves comes from
/// `kernel_rootfs_export_image`). The caller reads the buffer in scratch-region-sized chunks; the kernel
/// starts a quiescent stream on the `offset == 0` chunk and serializes each
/// range with admitted traversal scratch, without caching the whole namespace.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_export_tree(
    offset_lo: u32,
    offset_hi: i32,
    buf_ptr: usize,
    buf_len: usize,
) -> i32 {
    // The exported tree carries stores already made through a mapping. Only
    // the first chunk serializes the tree, so only it needs the fence.
    if offset_lo == 0 && offset_hi == 0 {
        if let Err(error) = fence_all_mapped_files() {
            return -(error as i32);
        }
    }
    if buf_len > i32::MAX as usize {
        return -(Errno::EOVERFLOW as i32);
    }
    if buf_len != 0 && (buf_ptr == 0 || buf_ptr.checked_add(buf_len).is_none()) {
        return -(Errno::EFAULT as i32);
    }
    let buf: &mut [u8] = if buf_len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, buf_len) }
    };
    let offset = ((offset_hi as i64) << 32) | i64::from(offset_lo);
    match crate::rootfs::export_tree_read(offset, buf) {
        Ok(read) => read as i32,
        Err(error) => -(error as i32),
    }
}

/// Write the published `/` as a KIFS v3 volume that another computer can start
/// from. `slot` names the storage, which the host leaves empty and unused by
/// the mounted computer. When this returns 0 the volume is written and
/// flushed, and both superblocks were read back. File blocks were checked as
/// they were copied, and not again from `slot`.
///
/// `portable` is 0 for a copy for this deployment. No program may run then,
/// and stores made through a shared mapping are part of the copy. Otherwise
/// the copy starts elsewhere: a file whose bytes are not here gets an address
/// that works there, which the host supplies. Programs may stay alive, and
/// stores that no program published yet are left out. A tree that was not in a
/// KIFS v3 volume before is compared with the new one when `portable` is 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_export_image(slot: u32, portable: u32) -> i32 {
    fn resolve(uri: &[u8]) -> Result<crate::IoBuffer<u8>, Errno> {
        let mut url = crate::IoBuffer::try_filled(crate::sdef::MAX_URI_LEN as usize, 0)?;
        let status = unsafe {
            host_resolve_export_lazy_url(uri.as_ptr(), uri.len() as u32, url.as_mut_ptr(), url.len() as u32)
        };
        let length = checked_host_transfer_result(status, url.len())?;
        url.truncate(length);
        if url.is_empty() { return Err(Errno::EINVAL); }
        Ok(url)
    }
    let mut host = WasmHostIO;
    let source = |request, bytes: &mut [u8]| match request {
        crate::rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, bytes, offset, size),
        crate::rootfs::ByteReq::DiscardDeferred { uri } => {
            host.discard_deferred(&uri);
            Ok(0)
        }
        crate::rootfs::ByteReq::Image { offset } => host.image_read(bytes, offset),
    };
    let result = persistent_storage_slot(slot).and_then(|target| {
        if portable != 0 {
            return crate::rootfs::export_volume(target, Some(&resolve), source);
        }
        fence_all_mapped_files()?;
        crate::rootfs::export_volume(target, None, source)
    });
    match result {
        Ok(_) => 0,
        Err(error) => -(error as i32),
    }
}

/// Register where the host placed process `pid`'s main-thread syscall
/// channel (`Process::main_channel_addr`). Hosts call it at every
/// registration of an address space -- a fresh process, a fork child, the
/// image after an exec -- before that image issues a syscall. 0 on success,
/// -ESRCH for an unknown process.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_main_channel_addr(pid: u32, addr: u64) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get_mut(pid) {
        Some(proc) => {
            proc.main_channel_addr = addr;
            0
        }
        None => -(Errno::ESRCH as i32),
    }
}

/// Record the extension for a fresh host-supplied module without an exec
/// target. Retained executable targets install it during exec commit.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_psync_admit_image(pid: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else { return -(Errno::ESRCH as i32); };
    if pid == crate::process_table::SYNTHETIC_INIT_PID
        || !matches!(proc.state, ProcessState::Running | ProcessState::Stopped)
    {
        return -(Errno::ESRCH as i32);
    }
    if proc.exec_generation != 0 {
        return -(Errno::EINVAL as i32);
    }
    proc.admit_psync().map_or_else(|error| -(error as i32), |()| 0)
}

/// `brk(0)` returns a value above the program's data section and stack
/// region. Returns 0 on success, -ESRCH if pid not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_brk_base(pid: u32, addr: usize) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.memory.set_brk_base(addr);
        0
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Register the pointer width, in bytes, of a process's address space.
///
/// # Why this is registered once
///
/// A process's data model is a property of the image the host instantiated,
/// and it does not change while that image runs. The kernel needs it whenever
/// it parses a caller-native structure -- `struct msghdr`, the SysV IPC
/// control records, `struct iovec` -- because one kernel Wasm instance serves
/// wasm32 and wasm64 processes at once and its own target cannot answer for
/// the caller. Carrying the answer on every such call cost the channel's sixth
/// argument slot, which is where `preadv2`/`pwritev2` keep `flags`.
///
/// # Who calls this, and who does not
///
/// Only the creation of a *fresh* image needs it: the host has just read the
/// program's bytes and knows its memory type. A `fork` child inherits the
/// width with the rest of its address space, through the fork state record. An
/// `exec` does NOT come back here -- the kernel replaces the width itself when
/// it commits the new image, from the artifact bytes that image committed to,
/// so a width-changing exec cannot land under the outgoing image's model.
///
/// Returns 0 on success, -EINVAL for a width this kernel does not serve, and
/// -ESRCH if pid is not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_process_pointer_width(pid: u32, pointer_width: u32) -> i32 {
    let width = match pointer_width {
        4 => 4u8,
        8 => 8u8,
        _ => return -(Errno::EINVAL as i32),
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.pointer_width = width;
        0
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Set the mmap address space upper bound for a process.
/// Used to prevent mmap from overlapping the channel region.
/// Returns 0 on success, -ESRCH if pid not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_max_addr(pid: u32, max_addr: usize) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.memory.set_max_addr(max_addr);
        0
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Set the mmap lower bound for a process.
/// Compact hosts use this to place automatic mmap allocations immediately
/// after the process's reserved low prefix instead of at the legacy 64MB
/// boundary. Returns 0 on success, -ESRCH if pid not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_mmap_base(pid: u32, mmap_base: usize) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.memory.set_mmap_base(mmap_base);
        0
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Set the brk address space upper bound for a process.
/// Used to prevent brk from overlapping low host control pages.
/// Returns 0 on success, -ESRCH if pid not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_brk_limit(pid: u32, brk_limit: usize) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.memory.set_brk_limit(brk_limit);
        0
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Say how many threads the image of `pid` may have and what their TLS needs
/// (`thread_slots`). The host reads both from the program it launches. The
/// image then starts without slots.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_configure_thread_slots(
    pid: u32,
    threads: u32,
    tls_length: u64,
    tls_alignment: u64,
) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    match proc.thread_slots.configure(threads, tls_length, tls_alignment) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Write a slot as `thread_slot_contract` lays it out.
fn put_thread_slot(slot: &crate::thread_slots::ThreadSlot, out: &mut [u8]) {
    let fields = [slot.id as u64, slot.address as u64, slot.length as u64,
        slot.tls_address as u64, slot.tls_length as u64];
    for (field, bytes) in fields.iter().zip(out.chunks_exact_mut(8)) {
        bytes.copy_from_slice(&field.to_le_bytes());
    }
}

/// Hand out a slot of `pid`'s memory for its `vfork` child and write it to
/// `out`. The host grows the memory over the slot and clears it. `-ENOMEM`:
/// no room.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_take_vfork_slot(pid: u32, out_ptr: *mut u8, out_len: u32) -> i32 {
    const LENGTH: u32 = wasm_posix_shared::thread_slot_contract::RECORD_BYTES;
    if out_ptr.is_null() || out_len < LENGTH {
        return -(Errno::EFAULT as i32);
    }
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    let slot_use = crate::thread_slots::SlotUse::VforkChild;
    match proc.thread_slots.take(&mut proc.memory, slot_use, 0) {
        Ok(slot) => {
            put_thread_slot(&slot, unsafe { core::slice::from_raw_parts_mut(out_ptr, LENGTH as usize) });
            0
        }
        Err(error) => -(error as i32),
    }
}

/// Do what a `clone` asks for in the channel of task `caller_tid`, up to the
/// thread's Worker (`thread_create`). Writes what the host needs to start
/// that Worker to `out` (`thread_slot_contract`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_thread_create(
    pid: u32,
    caller_tid: u32,
    channel: u64,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    use wasm_posix_shared::thread_slot_contract as contract;
    if out_ptr.is_null() || out_len < contract::LAUNCH_RECORD_BYTES {
        return -(Errno::EFAULT as i32);
    }
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let launch = match crate::thread_create::create(table, &mut WasmHostIO, pid, caller_tid, channel) {
        Ok(launch) => launch,
        Err(error) => return -(error as i32),
    };
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, contract::LAUNCH_RECORD_BYTES as usize) };
    let (slot, start) = out.split_at_mut(contract::RECORD_BYTES as usize);
    put_thread_slot(&launch.slot, slot);
    let fields = [launch.tid as u64, launch.function as u64, launch.argument as u64, launch.stack as u64,
        launch.tls as u64, launch.clear_tid as u64, launch.parent_tid as u64];
    for (field, bytes) in fields.iter().zip(start.chunks_exact_mut(8)) {
        bytes.copy_from_slice(&field.to_le_bytes());
    }
    0
}

/// Undo `kernel_thread_create`: no Worker runs the thread. When one was made
/// for the slot all the same (`slot_in_use`), the host still has to give the
/// slot back. `-ESRCH`: the thread is gone already, as after an exec.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_thread_launch_failed(pid: u32, tid: u32, slot_in_use: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match crate::thread_create::launch_failed(table, &mut WasmHostIO, pid, tid, slot_in_use != 0) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Take back a slot that nothing can write to any more. `-EINVAL` when the
/// image of `pid` has no such slot, as after an exec.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_give_back_thread_slot(pid: u32, slot: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    match proc.thread_slots.give_back(slot) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Reserve a host-owned dynamic control range at an exact address.
/// Used by fork-from-pthread children to retain only the calling thread's
/// copied TLS/fork-save/channel slot. Returns the byte address on success,
/// or MAP_FAILED if the pid is missing or the range collides with guest
/// brk/mmap state.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_reserve_host_region_at(pid: u32, addr: usize, len: usize) -> usize {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.memory.reserve_host_region_at(addr, len)
    } else {
        wasm_posix_shared::mmap::MAP_FAILED
    }
}

/// Set the working directory for a process.
/// Called by host to set the initial cwd before the process starts.
/// Returns 0 on success or a negative errno if the process/path is invalid.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_cwd(pid: u32, path_ptr: *const u8, path_len: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
        let mut host = WasmHostIO;
        match syscalls::sys_chdir(proc, &mut host, path) {
            Ok(()) => 0,
            Err(error) => -(error as i32),
        }
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Set a process's initial real/effective uid and gid.
/// The host calls this after creating the process but before user code starts.
/// Pass `u32::MAX` for either uid or gid to leave that side unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_process_credentials(pid: u32, uid: u32, gid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) {
        proc.configure_ids(
            (uid != u32::MAX).then_some(uid),
            (gid != u32::MAX).then_some(gid),
        );
        0
    } else {
        -(Errno::ESRCH as i32)
    }
}

/// Return the sticky secure-execution marker for one committed process image.
///
/// The host queries this only after the kernel has committed the exact exec
/// target (or after creating/copying an initial/fork process record).  The
/// value is kernel-owned: launch paths must not reconstruct it from ids,
/// paths, argv, environment, or host configuration.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_secure_exec(pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => i32::from(proc.secure_exec),
        None => -(Errno::ESRCH as i32),
    }
}

/// Begin one Rust-owned argv/environment replacement.
///
/// The returned positive token owns two initially empty staging vectors. The
/// live Process remains unchanged until one matching commit replaces both.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_metadata_begin(pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    match proc.begin_metadata_replacement() {
        Ok(token) => token as i32,
        Err(e) => -(e as i32),
    }
}

/// Stage one argv or environment entry from the host's bounded scratch lease.
///
/// Rust copies the complete entry before returning. Empty entries are
/// preserved; a failed stage permanently makes this token uncommittable.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_metadata_stage(
    pid: u32,
    token: u32,
    kind: u32,
    data_ptr: *const u8,
    data_len: u32,
) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    let data = unsafe { core::slice::from_raw_parts(data_ptr, data_len as usize) };
    match proc.stage_metadata_entry(token, kind, data) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Atomically publish both vectors owned by the matching transaction.
///
/// All entry allocations completed during staging. Commit performs no host
/// import and no fallible allocation between the argv and environment swaps.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_metadata_commit(pid: u32, token: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    match proc.commit_metadata_replacement(token) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Drop one uncommitted replacement without changing live process metadata.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_metadata_cancel(pid: u32, token: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    match proc.cancel_metadata_replacement(token) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

fn finish_removed_process(result: crate::process_table::ProcessRemovalState) {
    for zombie in result.adopted_zombies {
        let _ = reap_for_init_and_cleanup(zombie);
    }
}

fn finish_init_reap(reap: crate::process_table::InitReap) {
    finish_removed_process(reap.removal);
    crate::exchange::activation::on_reaped(reap.pid, reap.exit_status, reap.exit_signal);
}

fn reap_for_init_and_cleanup(pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.get(pid).is_none() {
        return -(Errno::ECHILD as i32);
    }
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::ReapInit { pid },
    ) {
        Ok(LifecycleCompletion::InitReaped(reap)) => {
            finish_init_reap(reap);
            0
        }
        Ok(_) => unreachable!("init reap lifecycle completion"),
        Err(error) => -(error as i32),
    }
}
fn remove_process_and_cleanup(pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::Remove { pid, reap: false },
    ) {
        Ok(LifecycleCompletion::Removed(result)) => {
            finish_removed_process(result);
            0
        }
        Ok(_) => unreachable!("remove lifecycle completion"),
        Err(error) => -(error as i32),
    }
}

fn reap_process_and_cleanup(pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::Remove { pid, reap: true },
    ) {
        Ok(LifecycleCompletion::Removed(result)) => {
            finish_removed_process(result);
            0
        }
        Ok(_) => unreachable!("reap lifecycle completion"),
        Err(error) => -(error as i32),
    }
}

/// Acknowledge that the host has observed `pid`'s exit and begun retiring
/// its workers.
///
/// The kernel already reparented `pid`'s children and hung up any newly
/// orphaned stopped group when `pid` became Exited. What waits for the host
/// is reaping: until this call the host still needs the zombie record to
/// discover the death. If synthetic init is `pid`'s parent, init reaps `pid`
/// now, and `kernel_get_parent_pid` then reports `ESRCH`, so no parent is
/// notified.
///
/// Returns how many processes applied exits have sent SIGHUP and SIGCONT
/// since the previous call; when positive, the host applies the same
/// follow-up as a group `kill()`. Returns `-EINVAL` when `pid` has not exited.
///
/// An absent `pid` counts as already published and still returns the count.
/// The kernel decides parked `wait4`/`waitid` calls itself
/// (`runtime_core::wait_child`), so a waiting parent, or the SA_NOCLDWAIT
/// auto-reap, can consume a zombie before the host's exit path reaches this
/// call. Failing then would leave an orphaned group's SIGHUP/SIGCONT
/// follow-up unreported until some later exit.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_publish_process_exit(pid: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let publication = match table.publish_process_exit_with_io(pid, &mut WasmHostIO) {
        Ok(publication) => Some(publication),
        Err(Errno::ESRCH) => None,
        Err(error) => return -(error as i32),
    };
    if let Some(reap) = publication.and_then(|publication| publication.reaped_by_init) {
        finish_init_reap(reap);
    }
    let signaled = unsafe { core::mem::take(&mut *ORPHANED_GROUP_SIGNALS.0.get()) };
    signaled.min(i32::MAX as u32) as i32
}

/// Remove a process from the process table.
/// Returns 0 on success, -ESRCH if pid not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_remove_process(pid: u32) -> i32 {
    remove_process_and_cleanup(pid)
}

/// Reap a wait-consumed process from the process table.
/// Reaped process-group leaders are retained as limbo records while group
/// members remain, so getpgid/setpgid can still resolve the leader.
/// Returns 0 on success, -ESRCH if pid not found.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_reap_process(pid: u32) -> i32 {
    reap_process_and_cleanup(pid)
}

/// Fork a process in the process table on behalf of a validated parent task.
/// Clones parent's Process state under a kernel-allocated child pid and
/// preserves the calling task's signal mask in the child.
///
/// Both modes inherit the same kernel-owned process state. The distinction is
/// carried explicitly because the host memory/lifetime transaction differs:
/// ordinary fork owns a memory clone, while genuine vfork will borrow the
/// parent's memory and suspend only its calling thread until exec or exit.
/// Returns the child pid on success, negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_process(parent_pid: u32, caller_tid: u32, mode: u32) -> i32 {
    let Some(mode) = wasm_posix_shared::fork_contract::Mode::from_u32(mode) else {
        return -(Errno::EINVAL as i32);
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    // Grouped images must report their paused logical growth through the
    // dedicated receipt-bound export before their MM can be snapshotted.
    match table.process_memory_group(parent_pid) {
        Ok(Some(_)) => {
            if !table.get(parent_pid).is_some_and(|proc| proc.is_live_explicit_tid(caller_tid)) {
                return -(Errno::ESRCH as i32);
            }
            return -(Errno::EOPNOTSUPP as i32);
        },
        Ok(None) => {},
        Err(error) => return -(error as i32),
    }
    match table.fork_process_for_caller_with_mode(parent_pid, caller_tid, mode) {
        Ok(child_pid) => {
            // Only memory-group processes map BOs (`refuse_ordinary_dumb`),
            // and this export refuses a grouped parent above, so
            // an ordinary child inherits no BO mapping to bind.
            debug_assert!(table.get(child_pid).is_some_and(|child| child.dri_bindings.is_empty()));
            child_pid as i32
        },
        Err(e) => -(e as i32),
    }
}

/// Return the positive guest errno for two host observations about a failed
/// ordinary fork launch. The host calls this after releasing the child.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_launch_errno(resource_busy: u32, worker_startup_failed: u32) -> i32 {
    runtime_core::fork::launch_errno(resource_busy != 0, worker_startup_failed != 0) as i32
}

/// Handle SYS_SPAWN for `caller_tid` in `parent_pid`: read the target path
/// and request blob from the caller's memory, refuse a target a launch could
/// not run before anything changes (`exec_target::probe_spawn_target`), then
/// build the child, applying its attributes and file actions exactly once.
///
/// Returns the child pid, or a negated errno. `EAGAIN` means a lazily fetched
/// target is still arriving; nothing has changed, so the host retries.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_spawn_process(
    parent_pid: u32,
    caller_tid: u32,
    path_addr: u64,
    path_len: u32,
    blob_addr: u64,
    blob_len: u32,
) -> i32 {
    // The program image is read from the file as mappings last published it;
    // see `fence_channel_storage`.
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    let parsed = {
        let Some((proc, locks)) = table.process_and_advisory_locks(parent_pid) else {
            return -(Errno::ESRCH as i32);
        };
        if !proc.is_live_explicit_tid(caller_tid) {
            return -(Errno::ESRCH as i32);
        }
        let request = crate::spawn::read_request(
            &mut host,
            parent_pid,
            proc.pointer_width,
            path_addr,
            path_len as usize,
            blob_addr,
            blob_len as usize,
        )
        .and_then(|(path, parsed)| {
            crate::exec_target::probe_spawn_target(proc, locks, &mut host, &path)
                .map(|()| (path, parsed))
        });
        match request {
            Ok(request) => request,
            Err(error) => return -(error as i32),
        }
    };
    let (path, parsed) = parsed;
    let child_pid = spawn_parsed_for_caller(parent_pid, caller_tid, parsed);
    if child_pid <= 0 {
        return child_pid;
    }
    // The child's own state decides what its path names: its file actions may
    // have changed the working directory, and its attributes the credentials.
    match table.request_spawn_program(parent_pid, child_pid as u32, &path) {
        Ok(()) => child_pid,
        Err(error) => {
            let _ = kernel_remove_process(child_pid as u32);
            -(error as i32)
        }
    }
}

/// Publish one fully launched `posix_spawn` child to its exact parent.
///
/// `-1` is the live-child sentinel, `0` identifies a normal zombie, a
/// positive result is the terminating signal, and other negative values are
/// negated errnos. Keeping publication in Rust makes wait selection/reaping
/// atomic with the state transition instead of trusting a host shadow.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_publish_spawn_child(parent_pid: u32, child_pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.publish_spawn_child(parent_pid, child_pid) {
        Ok(disposition) => disposition,
        Err(error) => -(error as i32),
    }
}

fn spawn_parsed_for_caller(
    parent_pid: u32,
    caller_tid: u32,
    parsed: crate::spawn::ParsedBlob,
) -> i32 {
    // Borrow argv/envp as &[&[u8]] for the spawn_child API.
    let argv_refs: alloc::vec::Vec<&[u8]> = parsed.argv.iter().map(|v| v.as_slice()).collect();
    let envp_refs: alloc::vec::Vec<&[u8]> = parsed.envp.iter().map(|v| v.as_slice()).collect();

    // The kernel-worker dispatch path that landed us here calls into
    // ProcessTable; reuse the global instance. spawn_child's host trait
    // parameter dispatches file-action-time host I/O (sys_open / sys_chdir
    // / etc) — host imports defined at the top of this module.
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    match table.spawn_child_for_caller(
        parent_pid,
        caller_tid,
        &argv_refs,
        &envp_refs,
        &parsed.file_actions,
        &parsed.attrs,
        &mut host,
    ) {
        Ok(child_pid) => child_pid as i32,
        Err(e) => -(e as i32),
    }
}

/// Returns the per-process fork counter (parent side, incremented on
/// successful fork). Used by the non-forking spawn test suite as a
/// regression guardrail. Returns `u64::MAX` as a sentinel if the pid
/// does not exist (so callers can distinguish "no process" from
/// "0 forks").
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fork_count(pid: u32) -> u64 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => proc.fork_count(),
        None => u64::MAX,
    }
}

/// Clear the fork_child flag for a process.
/// Called by the host after returning 0 to a fork child's SYS_FORK call.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clear_fork_child(pid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get_mut(pid) {
        Some(proc) => {
            proc.fork_child = false;
            0
        }
        None => -(Errno::ESRCH as i32),
    }
}

/// Get the shell-style process exit status used by the host lifecycle scan.
/// Returns a normal exit code, 128+signal for signal termination, -1 while
/// alive, or -ESRCH when the process does not exist.
/// A retained, reaped group leader is a group identity, not a live process.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_process_exit_status(pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) if proc.state == crate::process::ProcessState::Exited => {
            if proc.exit_signal != 0 {
                128 + proc.exit_signal as i32
            } else {
                proc.exit_status
            }
        }
        Some(proc) if proc.state == crate::process::ProcessState::Limbo => {
            -(Errno::ESRCH as i32)
        }
        Some(_) => -1,
        None => -(Errno::ESRCH as i32),
    }
}

/// Return the signal that terminated an exited process, or zero for a normal
/// exit. Returns -1 while the process is alive and -ESRCH when it is absent.
/// Reaped group identities report ESRCH even while other group members live.
/// Hosts use this explicit cause instead of guessing from high exit codes.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_process_exit_signal(pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) if proc.state == crate::process::ProcessState::Exited => proc.exit_signal as i32,
        Some(proc) if proc.state == crate::process::ProcessState::Limbo => {
            -(Errno::ESRCH as i32)
        }
        Some(_) => -1,
        None => -(Errno::ESRCH as i32),
    }
}

/// Return 1 after host exit acknowledgement, 0 before it, or -ESRCH for an
/// absent/reaped process. This reads the existing kernel-owned publication
/// bit; it does not create a host-side lifetime record or publish an exit.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_process_exit_published(pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.process_exit_published(pid) {
        Ok(published) => i32::from(published),
        Err(error) => -(error as i32),
    }
}

/// Return the host-visible parent pid for a process, or -ESRCH if absent or
/// still hidden inside an unpublished spawn transaction.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_parent_pid(pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.parent_pid(pid) {
        Some(parent_pid) => parent_pid as i32,
        None => -(Errno::ESRCH as i32),
    }
}

/// Return the host-visible lifecycle state. Reaped limbo group identities are
/// not processes and report ESRCH just like an absent pid.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_process_state(pid: u32) -> i32 {
    use crate::process::ProcessState;
    use wasm_posix_shared::wait::{
        PROCESS_STATE_EXITED, PROCESS_STATE_RUNNING, PROCESS_STATE_STOPPED,
    };

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid).map(|proc| proc.state) {
        Some(ProcessState::Running) => PROCESS_STATE_RUNNING,
        Some(ProcessState::Stopped) => PROCESS_STATE_STOPPED,
        Some(ProcessState::Exited) => PROCESS_STATE_EXITED,
        Some(ProcessState::Limbo) | None => -(Errno::ESRCH as i32),
    }
}

/// Memory-group admission metadata is an independent kernel-host capability.
/// These exports do not advertise a ready execution/stop backend. Fixed output
/// records belong to kernel scratch leases, never guest address-space pointers.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_protocol_version() -> u32 {
    wasm_posix_shared::memory_group::PROTOCOL_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_capabilities() -> u32 {
    wasm_posix_shared::memory_group::CAPABILITY_ADMISSION | wasm_posix_shared::group_memory_change::CAPABILITY
        | wasm_posix_shared::group_memory_layout::CAPABILITY | wasm_posix_shared::group_exec::CAPABILITY
}

/// Bounded kernel-scratch output only. Future identity is kernel minted; no
/// prepared target or old MM is consumed by allocation admission failure.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_exec_prepare(pid: u32, tid: u32, target: u32, out_ptr: *mut u8, out_len: u32) -> i32 {
    use wasm_posix_shared::group_exec::{PREPARATION_BYTES, Preparation};
    if out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if out_len as usize != PREPARATION_BYTES { return -(Errno::EINVAL as i32); }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let prepared = match table.prepare_grouped_exec(pid, tid, target) {
        Ok(prepared) => prepared, Err(error) => return -(error as i32),
    };
    let output = unsafe { core::slice::from_raw_parts_mut(out_ptr, PREPARATION_BYTES) };
    Preparation { receipt: prepared.receipt.record(), initial_pages: prepared.initial_pages, maximum_pages: prepared.maximum_pages }
        .encode(output).map(|()| PREPARATION_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_exec_layout(record_ptr: *const u8, record_len: u32) -> i32 {
    use wasm_posix_shared::group_memory_layout::{BYTES, Record};
    if record_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if record_len as usize != BYTES { return -(Errno::EINVAL as i32); }
    let record = match Record::decode(unsafe { core::slice::from_raw_parts(record_ptr, BYTES) }) {
        Ok(record) => record, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.configure_grouped_exec(record).map(|()| 0).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_exec_action(receipt_ptr: *const u8, receipt_len: u32, action: u32) -> i32 {
    use wasm_posix_shared::{memory_group::{RECEIPT_BYTES, ReceiptRecord}, group_exec};
    if receipt_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES { return -(Errno::EINVAL as i32); }
    let receipt = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(receipt) => receipt, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match action {
        group_exec::VALIDATE => table.validate_grouped_exec(receipt),
        group_exec::CANCEL => table.cancel_grouped_exec(receipt, &mut WasmHostIO),
        group_exec::FINISH_CANCELLATION => table.finish_grouped_exec_cancellation(receipt),
        _ => Err(Errno::EINVAL),
    }.map(|()| 0).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_layout_install(record_ptr: *const u8, record_len: u32) -> i32 {
    use wasm_posix_shared::group_memory_layout::{BYTES, Record};
    if record_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if record_len as usize != BYTES { return -(Errno::EINVAL as i32); }
    let record = match Record::decode(unsafe { core::slice::from_raw_parts(record_ptr, BYTES) }) {
        Ok(record) => record, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.install_group_memory_layout(record).map(|()| 0).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_break(pid: u32, tid: u32) -> i64 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    table.group_memory_break(pid, tid).map(|address| address as i64).unwrap_or_else(|error| -(error as i64))
}

/// Private grouped fork after an acknowledged host-owned image barrier. All
/// identity words are copied scalars, never guest pointers or caller PIDs to
/// allocate. The normal fork export remains unchanged for ordinary execution.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_fork(group: u32, pid: u32, tid: u32,
    serial_lo: u32, serial_hi: u32, generation_lo: u32, generation_hi: u32, observed_pages: u32,
) -> i32 {
    let receipt = wasm_posix_shared::memory_group::ReceiptRecord { group, pid, tid,
        serial: serial_lo as u64 | ((serial_hi as u64) << 32),
        generation: generation_lo as u64 | ((generation_hi as u64) << 32) };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.fork_group_memory_process(receipt, observed_pages)
        .map(|child| child as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_owned_mapping_prepare(pid: u32, tid: u32, observed_pages: u32,
    packet_ptr: *mut u8, packet_len: u32, out_ptr: *mut u8, out_capacity: u32) -> i32 {
    use wasm_posix_shared::group_memory_change::DESCRIPTION_BYTES;
    if packet_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if packet_len != 320 || out_capacity as usize != DESCRIPTION_BYTES { return -(Errno::EINVAL as i32); }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let packet = unsafe { core::slice::from_raw_parts_mut(packet_ptr, packet_len as usize) };
    match table.prepare_group_owned_mapping(pid, tid, observed_pages, packet, &mut WasmHostIO) {
        Ok(None) => 0,
        Ok(Some(description)) => {
            // Exact constants and a Rust-produced record make encoding infallible.
            // Never erase custody if that internal invariant is broken.
            description.record().encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, DESCRIPTION_BYTES) })
                .expect("valid grouped driver mapping description");
            DESCRIPTION_BYTES as i32
        }
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_owned_mapping_validate(pid: u32, tid: u32, token: u32, transaction: u64,
    out_ptr: *mut u8, out_capacity: u32) -> i32 {
    use wasm_posix_shared::group_memory_change::DESCRIPTION_BYTES;
    if out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if out_capacity as usize != DESCRIPTION_BYTES { return -(Errno::EINVAL as i32); }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.validate_group_owned_mapping(pid, tid, token, transaction) {
        Ok(description) => description.record().encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, DESCRIPTION_BYTES) })
            .map(|()| DESCRIPTION_BYTES as i32).unwrap_or_else(|error| -(error as i32)),
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_change_prepare(
    pid: u32, tid: u32, request_ptr: *const u8, request_len: u32,
    out_ptr: *mut u8, out_capacity: u32,
) -> i32 {
    use wasm_posix_shared::group_memory_change::{DESCRIPTION_BYTES, REQUEST_BYTES, Request};
    if request_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if out_capacity as usize != DESCRIPTION_BYTES || request_len as usize != REQUEST_BYTES {
        return -(Errno::EINVAL as i32);
    }
    let request = match Request::decode(unsafe { core::slice::from_raw_parts(request_ptr, request_len as usize) }) {
        Ok(request) => request, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let description = match table.prepare_group_memory_change_with_io(pid, tid, request.syscall, request.args, request.observed_pages, &mut WasmHostIO) {
        Ok(description) => description, Err(error) => return -(error as i32),
    };
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, DESCRIPTION_BYTES) };
    match description.record().encode(out) {
        Ok(()) => DESCRIPTION_BYTES as i32,
        Err(error) => match table.cancel_group_memory_change_with_io(pid, tid, description.token, &mut WasmHostIO) {
            Ok(()) => -(error as i32), Err(_) => -(Errno::EIO as i32),
        },
    }
}

/// A virtual slot selected by Rust, or a negative errno. No kernel pointer.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_thread_control_reuse(pid: u32, caller_tid: u32, thread_tid: u32) -> i64 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.reuse_group_thread_control(pid, caller_tid, thread_tid).map(|address| address as i64)
        .unwrap_or_else(|error| -(error as i64))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_thread_control_release(group: u32, pid: u32, tid: u32,
    serial_lo: u32, serial_hi: u32, generation_lo: u32, generation_hi: u32) -> i32 {
    let receipt = wasm_posix_shared::memory_group::ReceiptRecord { group, pid, tid,
        serial: (u64::from(serial_hi) << 32) | u64::from(serial_lo),
        generation: (u64::from(generation_hi) << 32) | u64::from(generation_lo) };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.retirement_control_retains(receipt) { return -(Errno::EBUSY as i32); }
    table.release_group_storage_control(receipt, &mut WasmHostIO).map(|()| 0).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_thread_control_prepare(
    pid: u32, caller_tid: u32, thread_tid: u32, observed_pages: u32,
    out_ptr: *mut u8, out_capacity: u32,
) -> i32 {
    use wasm_posix_shared::group_memory_change::DESCRIPTION_BYTES;
    if out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if out_capacity as usize != DESCRIPTION_BYTES { return -(Errno::EINVAL as i32); }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let description = match table.prepare_group_thread_control(pid, caller_tid, thread_tid, observed_pages) {
        Ok(value) => value, Err(error) => return -(error as i32),
    };
    match description.record().encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, DESCRIPTION_BYTES) }) {
        Ok(()) => DESCRIPTION_BYTES as i32,
        Err(error) => match table.cancel_group_memory_change_with_io(pid, caller_tid, description.token, &mut WasmHostIO) {
            Ok(()) => -(error as i32), Err(_) => -(Errno::EIO as i32),
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_change_validate(
    pid: u32, tid: u32, token_lo: u32, token_hi: u32, out_ptr: *mut u8, out_capacity: u32,
) -> i32 {
    use wasm_posix_shared::group_memory_change::DESCRIPTION_BYTES;
    if out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if out_capacity as usize != DESCRIPTION_BYTES { return -(Errno::EINVAL as i32); }
    let token = (u64::from(token_hi) << 32) | u64::from(token_lo);
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let description = match table.validate_group_memory_change(pid, tid, token) {
        Ok(description) => description, Err(error) => return -(error as i32),
    };
    description.record().encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, DESCRIPTION_BYTES) })
        .map(|()| DESCRIPTION_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_prepare(receipt_ptr: *const u8, receipt_len: u32,
    initial: u32, maximum: u32, scratch: u32, out_ptr: *mut u8, capacity: u32,
) -> i32 {
    use wasm_posix_shared::{memory_group::{ReceiptRecord, RECEIPT_BYTES}, group_storage::REPLY_BYTES};
    if receipt_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES || capacity as usize != REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let record = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(record) => record, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let result = (|| {
        let descriptor = if record.pid == record.tid {
            let groups = table.memory_groups();
            let admission = groups.resolve_receipt(record)?;
            groups.prepare_storage_image(admission, runtime_core::memory_group::ImageLayout {
                initial_pages: initial, maximum_pages: maximum, scratch_bytes: scratch,
            }, &mut WasmHostIO)?
        } else {
            if initial != 0 || maximum != 0 || scratch != 0 { return Err(Errno::EINVAL); }
            table.prepare_group_storage_thread(record, &mut WasmHostIO)?
        };
        let reply = runtime_core::memory_group::StorageReply { descriptor: Some(descriptor), value: 0, wait: None };
        reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, REPLY_BYTES) })?;
        Ok(REPLY_BYTES as i32)
    })();
    result.unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_action(receipt_ptr: *const u8, receipt_len: u32,
    action: u32, token: u64, argument: u32, out_ptr: *mut u8, capacity: u32,
) -> i32 {
    use wasm_posix_shared::{memory_group::{ReceiptRecord, RECEIPT_BYTES}, group_storage::{Action, REPLY_BYTES}};
    if receipt_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES || capacity as usize != REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let record = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(record) => record, Err(error) => return -(error as i32),
    };
    let action = match Action::try_from(action) { Ok(action) => action, Err(error) => return -(error as i32) };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if action == wasm_posix_shared::group_storage::Action::ReleaseStoppedImage && (table.exec_control_retains_image(record) || table.retirement_control_retains(record)) { return -(Errno::EAGAIN as i32); }
    let result = if action == wasm_posix_shared::group_storage::Action::ReleaseStoppedImage {
        table.release_group_storage_image(record, &mut WasmHostIO)
    } else {
        table.memory_groups().storage_action(record, action, token, argument, &mut WasmHostIO)
    };
    result
        .and_then(|reply| reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, REPLY_BYTES) }))
        .map(|()| REPLY_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_fork(parent_ptr: *const u8, parent_len: u32,
    child_ptr: *const u8, child_len: u32, epoch: u32, out_ptr: *mut u8, capacity: u32,
) -> i32 {
    use wasm_posix_shared::{memory_group::{ReceiptRecord, RECEIPT_BYTES}, group_storage::REPLY_BYTES};
    if parent_ptr.is_null() || child_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if parent_len as usize != RECEIPT_BYTES || child_len as usize != RECEIPT_BYTES || capacity as usize != REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let result = (|| {
        let parent = ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(parent_ptr, RECEIPT_BYTES) })?;
        let child = ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(child_ptr, RECEIPT_BYTES) })?;
        let _gkl = GklGuard::acquire();
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let descriptor = table.memory_groups().prepare_storage_fork(parent, child, epoch, &mut WasmHostIO)?;
        runtime_core::memory_group::StorageReply { descriptor: Some(descriptor), value: 0, wait: None }
            .encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, REPLY_BYTES) })?;
        Ok(REPLY_BYTES as i32)
    })();
    result.unwrap_or_else(|error: Errno| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_completion(input_ptr: *const u8, input_len: u32, out_ptr: *mut u8, capacity: u32) -> i32 {
    use wasm_posix_shared::group_completion as W;
    if input_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if input_len as usize != W::REQUEST_BYTES || capacity as usize != W::REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let request=match W::Request::decode(unsafe{core::slice::from_raw_parts(input_ptr,W::REQUEST_BYTES)}) { Ok(request)=>request,Err(error)=>return -(error as i32) };
    let result = (|| {
        let mut reply = {
            let _gkl = GklGuard::acquire();
            let table = unsafe { &mut *PROCESS_TABLE.0.get() };
            table.group_completion_control(request, &mut WasmHostIO)?
        };
        // Only this raw scalar call can reuse its existing handler without
        // scratch arguments or result copy-out. The exact receipt was
        // admitted and dispatched by group completion before this binding.
        if request.command == W::command::CAPTURE_EXECUTE
            && reply.effect == W::effect::DISPATCH
            && reply.syscall == wasm_posix_shared::Syscall::Getpid as u32
            && reply.request_flags == 0
            && request.receipt.pid == request.receipt.tid
        {
            let _ = crate::rootfs::take_compaction_request();
            let receipt = request.receipt;
            let table = unsafe { &mut *PROCESS_TABLE.0.get() };
            table.bind_current_tid(receipt.pid, receipt.tid)?;
            let result = match activate_blocking_retry_for_current_task(reply.syscall, 0) {
                Ok(()) => kernel_getpid(),
                Err(error) => -(error as i32),
            };
            let _ = crate::wait_park::take_parked_result();
            let _ = crate::wait_park::take_eagain_final();
            finish_channel_dispatch(true);
            let outcome = ChannelDispatchOutcome::narrow(result);
            reply.value = outcome.channel_result;
            reply.errno = outcome.channel_errno;
            reply.flags |= W::flags::EXECUTED;
        }
        reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, W::REPLY_BYTES) })?;
        Ok(W::REPLY_BYTES as i32)
    })();
    result.unwrap_or_else(|error: Errno| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_retirement_control(receipt_ptr: *const u8, receipt_len: u32,
    command: u32, argument: u32, out_ptr: *mut u8, capacity: u32) -> i32 {
    use wasm_posix_shared::{group_operation as W, memory_group::{ReceiptRecord, RECEIPT_BYTES}};
    if receipt_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES || capacity as usize != W::REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let receipt = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(receipt) => receipt, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.retirement_control(receipt, command, argument, &mut WasmHostIO)
        .and_then(|reply| reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, W::REPLY_BYTES) }))
        .map(|()| W::REPLY_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_root_control(group: u32, pid: u32, receipt_ptr: *const u8, receipt_len: u32,
    command: u32, ceiling: u32, default_slots: u32, out_ptr: *mut u8, capacity: u32) -> i32 {
    use wasm_posix_shared::{root_control::command as C, group_operation as W, memory_group::{ReceiptRecord, RECEIPT_BYTES}};
    if receipt_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES || capacity as usize != W::REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let result = if command == C::BEGIN {
        if unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }.iter().any(|v| *v != 0) { return -(Errno::EINVAL as i32); }
        table.begin_root_control(group, pid, ceiling, default_slots, &mut WasmHostIO)
    } else {
        if default_slots != 0 || (!matches!(command, C::PLATFORM_COMPLETED | C::PLATFORM_FAILED | C::ENTER_NATIVE) && ceiling != 0) { return -(Errno::EINVAL as i32); }
        let receipt = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
            Ok(receipt) if receipt.group == group && receipt.pid == pid && receipt.tid == pid => receipt,
            _ => return -(Errno::EINVAL as i32),
        };
        table.root_control_effect(receipt, command, ceiling, &mut WasmHostIO)
    };
    result.and_then(|reply| reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, W::REPLY_BYTES) }))
        .map(|()| W::REPLY_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_exec_control(receipt_ptr: *const u8, receipt_len: u32,
    command: u32, target: u32, out_ptr: *mut u8, capacity: u32,
) -> i32 {
    use wasm_posix_shared::{exec_control as C, group_operation as W, memory_group::{ReceiptRecord, RECEIPT_BYTES}};
    if receipt_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES || capacity as usize != W::REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let receipt = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(receipt) => receipt, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let result = if command == C::command::BEGIN { table.begin_exec_control(receipt, target, &mut WasmHostIO) }
        else { table.exec_control_effect(receipt, command, target, &mut WasmHostIO) };
    result.and_then(|reply| reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, W::REPLY_BYTES) }))
        .map(|()| W::REPLY_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_operation(receipt_ptr: *const u8, receipt_len: u32,
    command: u32, token: u64, argument: u32, request_ptr: *const u8, request_len: u32,
    out_ptr: *mut u8, capacity: u32,
) -> i32 {
    use wasm_posix_shared::{group_operation as W, memory_group::{ReceiptRecord, RECEIPT_BYTES}};
    if receipt_ptr.is_null() || out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES || capacity as usize != W::REPLY_BYTES { return -(Errno::EINVAL as i32); }
    let receipt = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(receipt) => receipt, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut result = match command {
        W::command::BEGIN if token == 0 && argument == 0 => {
            if request_ptr.is_null() || request_len as usize != W::REQUEST_BYTES { return -(Errno::EINVAL as i32); }
            table.begin_group_operation(receipt, unsafe { core::slice::from_raw_parts(request_ptr, W::REQUEST_BYTES) }, &mut WasmHostIO)
        }
        W::command::POLL if request_len == 0 && argument == 0 => table.poll_group_operation(receipt, token, None, &mut WasmHostIO),
        W::command::CANCEL if request_len == 0 => table.poll_group_operation(receipt, token, Some(argument), &mut WasmHostIO),
        W::command::THREAD_BOUND | W::command::THREAD_DETACHED if request_len == 0 && argument == 0 =>
            table.report_group_thread_binding(receipt, token, command == W::command::THREAD_DETACHED, &mut WasmHostIO),
        W::command::THREAD_BINDING_FAILED | W::command::THREAD_BINDING_NO_MEMORY if request_len == 0 && argument == 0 =>
            table.report_group_thread_binding_failure(receipt, token, command == W::command::THREAD_BINDING_NO_MEMORY, &mut WasmHostIO),
        W::command::THREAD_BINDING_ENTER if request_len == 0 => table.enter_group_thread_binding(receipt, token, argument),
        W::command::FORK_LAUNCHED | W::command::FORK_IMAGE_RETIRED | W::command::FORK_DETACHED if request_len == 0 =>
            table.report_group_fork_effect(receipt, token, command, argument, &mut WasmHostIO),
        native if (W::command::FORK_NATIVE_POLL..=W::command::FORK_NATIVE_NOT_APPLIED).contains(&native) && request_len == 0 =>
            table.group_fork_launch_control(receipt, token, native, argument, &mut WasmHostIO),
        W::command::FORK_SETUP_FAILED | W::command::FORK_SETUP_NO_MEMORY if request_len == 0 && argument == 0 =>
            table.report_group_fork_setup_failure(receipt, token, command == W::command::FORK_SETUP_NO_MEMORY, &mut WasmHostIO),
        native if (W::command::THREAD_NATIVE_POLL..=W::command::THREAD_NATIVE_NOT_APPLIED).contains(&native) && request_len == 0 =>
            table.group_thread_launch_control(receipt, token, native, argument, &mut WasmHostIO),
        W::command::THREAD_SETUP_FAILED | W::command::THREAD_SETUP_NO_MEMORY | W::command::THREAD_SETUP_UNAVAILABLE if request_len == 0 && argument == 0 =>
            table.report_group_thread_setup_failure(receipt, token, command, &mut WasmHostIO),
        W::command::ACK if request_len == 0 && argument == 0 => {
            return table.acknowledge_group_operation(receipt, token).map(|()| 0).unwrap_or_else(|error| -(error as i32));
        }
        _ => return -(Errno::EINVAL as i32),
    };
    // Native lifecycle effects execute in this same real kernel entry. JS
    // cannot supply a target PID or advance a different continuation's phase.
    for _ in 0..4 {
        let Ok(reply) = &result else { break; };
        let operation = reply.operation;
        match reply.effect {
            W::effect::KERNEL_THREAD_EXIT => {
                let target = match table.group_operation_thread_exit_target(receipt, operation) {
                    Ok(target) => target, Err(error) => return -(error as i32),
                };
                let clear_child_tid = match table.group_operation_thread_exit_clears_child_tid(receipt, operation) {
                    Ok(clear) => clear, Err(error) => return -(error as i32),
                };
                let current = table.get(target.pid).is_some_and(|proc| proc.exec_generation == target.generation);
                let exited = if current { lifecycle::thread_exit(table, &mut WasmHostIO, target.pid, target.tid, clear_child_tid).map(|_| ()) } else { Ok(()) };
                match exited {
                    Ok(()) | Err(Errno::ESRCH) => {
                        if let Err(error) = table.finish_group_operation_thread_exit(receipt, operation) { return -(error as i32); }
                        result = table.poll_group_operation(receipt, operation, None, &mut WasmHostIO);
                    }
                    Err(Errno::EBUSY) | Err(Errno::EAGAIN) => {
                        let mut reply = W::Reply::new(receipt, operation, W::effect::YIELD); reply.delay = 10; result = Ok(reply);
                    }
                    Err(error) => return -(error as i32),
                }
            }
            W::effect::KERNEL_FORK_CREATE => {
                let pages = match table.group_operation_fork_create_input(receipt, operation) {
                    Ok(pages) => pages, Err(error) => return -(error as i32),
                };
                let child = table.fork_group_memory_process(receipt, pages);
                if let Err(error) = table.finish_group_operation_fork_create(receipt, operation, child) { return -(error as i32); }
                result = table.poll_group_operation(receipt, operation, None, &mut WasmHostIO);
            }
            W::effect::KERNEL_FORK_REMOVE => {
                let target = match table.group_operation_fork_remove_target(receipt, operation) {
                    Ok(target) => target, Err(error) => return -(error as i32),
                };
                if table.get(target.pid).is_some_and(|proc| proc.exec_generation != target.generation) { return -(Errno::ESRCH as i32); }
                let removed = if table.get(target.pid).is_none() { Ok(()) } else {
                    match lifecycle::run(table, &mut WasmHostIO, LifecycleRequest::Remove { pid: target.pid, reap: false }) {
                        Ok(LifecycleCompletion::Removed(removed)) => { finish_removed_process(removed); Ok(()) },
                        Ok(_) => unreachable!("grouped fork removal completion"),
                        Err(error) => Err(error),
                    }
                };
                match removed {
                    Ok(()) => result = table.finish_group_operation_fork_remove(receipt, operation, &mut WasmHostIO),
                    Err(Errno::EBUSY) | Err(Errno::EAGAIN) => {
                        let mut reply = W::Reply::new(receipt, operation, W::effect::YIELD); reply.delay = 10; result = Ok(reply);
                    }
                    Err(error) => return -(error as i32),
                }
            }
            _ => break,
        }
    }
    result.and_then(|reply| reply.encode(unsafe { core::slice::from_raw_parts_mut(out_ptr, W::REPLY_BYTES) }))
        .map(|()| W::REPLY_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_mapping(receipt_ptr: *const u8, receipt_len: u32,
    command: u32, token: u64, driver: u32, transaction: u64, argument: u32,
) -> i32 {
    use wasm_posix_shared::memory_group::{ReceiptRecord, RECEIPT_BYTES};
    if receipt_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if receipt_len as usize != RECEIPT_BYTES { return -(Errno::EINVAL as i32); }
    let receipt = match ReceiptRecord::decode(unsafe { core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES) }) {
        Ok(receipt) => receipt, Err(error) => return -(error as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.group_storage_mapping_action(receipt, command, token, driver, transaction, argument, &mut WasmHostIO)
        .map(|value| value as i32).unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_snapshot(group: u32, out_ptr: *mut u8, capacity: u32) -> i32 {
    use wasm_posix_shared::group_storage::SNAPSHOT_BYTES;
    if out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    if capacity as usize != SNAPSHOT_BYTES { return -(Errno::EINVAL as i32); }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let groups = table.memory_groups();
    groups.resolve_group(group).and_then(|group| groups.storage_snapshot(group, &mut WasmHostIO,
        unsafe { core::slice::from_raw_parts_mut(out_ptr, SNAPSHOT_BYTES) }))
        .map(|()| SNAPSHOT_BYTES as i32).unwrap_or_else(|error| -(error as i32))
}

/// Configure the machine's memory-group budget once, in bytes, with the
/// adapter's platform facts (`memory_group::PLATFORM_*`). The embedder
/// provisions this total the way a virtual machine is given its RAM size;
/// every group the kernel creates is charged against it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_configure_machine(
    total_bytes: u64,
    maximum_groups: u32,
    platform_flags: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    runtime_core::memory_group::set_settle_waker(wake_for_memory_group_settle);
    table
        .memory_groups()
        .configure_machine(total_bytes, maximum_groups, platform_flags)
        .map(|()| 0)
        .unwrap_or_else(|e| -(e as i32))
}

/// Where the next image of `pid` belongs: 0 for no group, otherwise the
/// group's id in the low 32 bits, with bit 32 set when the process asked for
/// it (its exec memory group) and clear when it only inherits it. A negated
/// errno on failure. The host uses this to know whether a grouped build is
/// worth looking for; the decision itself is `kernel_exec_target_backend`'s.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_launch_target(pid: u32) -> i64 {
    use runtime_core::memgroup::LaunchTarget;
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.launch_memory_group(pid) {
        Ok(LaunchTarget::None) => 0,
        Ok(LaunchTarget::Inherited(group)) => i64::from(group.as_raw()),
        Ok(LaunchTarget::Requested(group)) => i64::from(group.as_raw()) | (1 << 32),
        Err(error) => -(error as i64),
    }
}

/// Which backend the retained target `token` of `owner_pid` runs on: 0 for
/// ordinary, a group id for that group, or a negated errno (`ENOEXEC` when
/// the process asked for a group and the target has no grouped build,
/// `EBUSY` for a sealed group, `EAGAIN` for a full one). The commit decides
/// again, so a host cannot commit a backend the kernel did not choose.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_target_backend(owner_pid: u32, token: u32) -> i32 {
    use runtime_core::memgroup::Backend;
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.exec_target_backend(owner_pid, token) {
        Ok(Backend::Ordinary) => 0,
        Ok(Backend::Grouped(group)) => group.as_raw() as i32,
        Err(error) => -(error as i32),
    }
}

/// Bind the SDK-prepared grouped build `image` to the retained target, for
/// the group the launch decision names. The host supplies no group.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_launch_exec_target_bind_image(owner_pid: u32, target: u32, image: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    match table.bind_launch_memory_group_image(&mut host, owner_pid, target, image) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Make sure `group` has its backing. The kernel chooses how much to
/// provision at construction; the host only constructs the memory through
/// `host_group_memory_create`. Returns 1 when the backing was created now, 0
/// when it already existed, or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_ensure(group: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let groups = table.memory_groups();
    let id = match groups.resolve_group(group) {
        Ok(id) => id,
        Err(error) => return -(error as i32),
    };
    if groups.has_storage(id) {
        return 0;
    }
    if let Err(error) = groups
        .initial_backing_pages(id)
        .and_then(|initial| groups.create_storage(id, initial, &mut WasmHostIO))
    {
        return -(error as i32);
    }
    // If this is the GPU's group, the device's restart begins now.
    let now = crate::wait_park::now_ns(&mut WasmHostIO).ok().and_then(|ns| u64::try_from(ns).ok()).unwrap_or(0);
    table.kgpu_follow_backing(now);
    1
}

/// The resource the kernel issued for `group`'s backing, or a negated
/// errno (`ENOENT` before the backing exists).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_storage_resource(group: u32) -> i64 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let groups = table.memory_groups();
    groups
        .resolve_group(group)
        .and_then(|id| groups.storage_resource(id))
        .map(|resource| resource as i64)
        .unwrap_or_else(|error| -(error as i64))
}

/// Whether the machine's GPU device serves `group`: 1, 0, or a negated
/// errno. The host starts its GPU worker on that group's backing and on no
/// other.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_serves_gpu(group: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let groups = table.memory_groups();
    groups
        .resolve_group(group)
        .and_then(|id| groups.serves_gpu(id))
        .map(i32::from)
        .unwrap_or_else(|error| -(error as i32))
}

/// The next live group after `after` in id order, or 0 when there is none.
/// Inspection and shutdown enumerate the ledger with this.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_next(after: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.memory_groups().next_group(after).map_or(0, |group| group.as_raw() as i32)
}

/// Create a group for the root `pid` that the host is about to launch and
/// make it that root's exec memory group. `record` is a
/// `memgroup::MemgroupCreate`; its descriptor flags are ignored because no
/// descriptor is made. The group belongs to the root's own credentials.
/// Returns the group's id or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_launch_create(pid: u32, record_ptr: *const u8, record_len: u32) -> i32 {
    use wasm_posix_shared::memgroup::MemgroupCreate;
    if record_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if record_len as usize != core::mem::size_of::<MemgroupCreate>() {
        return -(Errno::EINVAL as i32);
    }
    // SAFETY: the host staged exactly one record at `record_ptr`.
    let request: MemgroupCreate = unsafe { core::ptr::read_unaligned(record_ptr.cast()) };
    if request.options & !wasm_posix_shared::memgroup::MEMGROUP_CREATE_OPTIONS != 0 || request.fd_flags != 0 {
        return -(Errno::EINVAL as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table
        .launch_create_memory_group(&mut WasmHostIO, pid, runtime_core::memory_group::MemoryGroupAttributes {
            memory_bytes: request.memory_bytes,
            maximum_processes: request.maximum_processes,
            maximum_tasks: request.maximum_tasks,
            flags: request.flags,
            mode: request.mode,
            uid: 0,
            gid: 0,
            name: request.name,
        }, request.options & wasm_posix_shared::memgroup::MEMGROUP_JOIN_EXISTING != 0)
        .map(|group| group.as_raw() as i32)
        .unwrap_or_else(|error| -(error as i32))
}

/// Make the live group called `name` the exec memory group of the root
/// `pid` that the host is about to launch, if the root's credentials may
/// join it. Returns the group's id or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_launch_join(pid: u32, name_ptr: *const u8, name_len: u32) -> i32 {
    if name_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if name_len as usize > wasm_posix_shared::memgroup::MEMGROUP_NAME_MAX {
        return -(Errno::EINVAL as i32);
    }
    // SAFETY: the host staged `name_len` bytes at `name_ptr`.
    let name = unsafe { core::slice::from_raw_parts(name_ptr, name_len as usize) };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table
        .launch_join_memory_group(pid, name)
        .map(|group| group.as_raw() as i32)
        .unwrap_or_else(|error| -(error as i32))
}

/// Stop one actual group member and return its native-notification identity.
/// Zero means no live member remains; physical owners may still be retiring.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_stop_next(group: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    table.memory_groups().resolve_group(group)
        .and_then(|id| table.stop_next_memory_group_member(id, &mut host))
        .map(|pid| pid.unwrap_or(0) as i32)
        .unwrap_or_else(|error| -(error as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_snapshot(
    group: u32,
    out_ptr: *mut u8,
    out_capacity: u32,
) -> i32 {
    use wasm_posix_shared::memory_group::{SNAPSHOT_BYTES, SNAPSHOT_FIELDS};
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if out_capacity as usize != SNAPSHOT_BYTES {
        return -(Errno::EINVAL as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let groups = table.memory_groups();
    let snapshot = match groups
        .resolve_group(group)
        .and_then(|id| groups.snapshot(id))
    {
        Ok(snapshot) => snapshot,
        Err(e) => return -(e as i32),
    };
    let values = [
        snapshot.id.as_raw(),
        snapshot.limits.maximum_pages,
        snapshot.limits.maximum_processes,
        snapshot.limits.maximum_tasks,
        u32::from(snapshot.accepting),
        snapshot.processes,
        snapshot.tasks,
        snapshot.quarantined_tasks,
        snapshot.backings,
        snapshot.images,
    ];
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, SNAPSHOT_BYTES) };
    for ((_, offset), value) in SNAPSHOT_FIELDS.iter().zip(values) {
        out[*offset..*offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    SNAPSHOT_BYTES as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_prepare_process(
    group: u32,
    pid: u32,
    generation_lo: u32,
    generation_hi: u32,
) -> i32 {
    let generation = (u64::from(generation_hi) << 32) | u64::from(generation_lo);
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.exec_generation(pid) {
        Ok(current) if current == generation => {}
        Ok(_) => return -(Errno::EAGAIN as i32),
        Err(e) => return -(e as i32),
    }
    let group = match table.memory_groups().resolve_group(group) {
        Ok(group) => group,
        Err(e) => return -(e as i32),
    };
    table
        .prepare_process_memory_group(group, pid)
        .map(|_| 0)
        .unwrap_or_else(|e| -(e as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_task_receipt(
    pid: u32,
    tid: u32,
    out_ptr: *mut u8,
    out_capacity: u32,
) -> i32 {
    use wasm_posix_shared::memory_group::RECEIPT_BYTES;
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if out_capacity as usize != RECEIPT_BYTES {
        return -(Errno::EINVAL as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let receipt = match table.memory_group_task(pid, tid) {
        Ok(Some(receipt)) => receipt,
        Ok(None) => return -(Errno::ENOENT as i32),
        Err(e) => return -(e as i32),
    };
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, RECEIPT_BYTES) };
    receipt
        .record()
        .encode(out)
        .map(|()| RECEIPT_BYTES as i32)
        .unwrap_or_else(|e| -(e as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_task_action(
    receipt_ptr: *const u8,
    receipt_len: u32,
    action: u32,
) -> i32 {
    use wasm_posix_shared::memory_group::{RECEIPT_BYTES, ReceiptRecord, TaskAction};
    if receipt_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if receipt_len as usize != RECEIPT_BYTES {
        return -(Errno::EINVAL as i32);
    }
    let action = match TaskAction::try_from(action) {
        Ok(action) => action,
        Err(e) => return -(e as i32),
    };
    let record = match ReceiptRecord::decode(unsafe {
        core::slice::from_raw_parts(receipt_ptr, RECEIPT_BYTES)
    }) {
        Ok(record) => record,
        Err(e) => return -(e as i32),
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let result = if action == TaskAction::CancelUnconstructed {
        let groups = table.memory_groups();
        groups.resolve_receipt(record).and_then(|receipt| groups.cancel_unconstructed_with_storage(receipt, &mut WasmHostIO))
    } else {
        table.memory_group_task_action(record, action)
    };
    if let Err(e) = result {
        return -(e as i32);
    }
    // Init has no waiter to retry a reap which was blocked by execution
    // custody at exit publication. Only the last exact stop may finish it;
    // unpublished exits must remain for the host's normal exit observer.
    if action == TaskAction::RetireQuiescent
        && !table.memory_group_removal_pending(record.pid)
        && table.get(record.pid).is_some_and(|p| {
            p.ppid == crate::process_table::SYNTHETIC_INIT_PID
                && p.state == ProcessState::Exited && p.exit_published
        })
    {
        return reap_for_init_and_cleanup(record.pid);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_group_retire_image(
    pid: u32,
    generation_lo: u32,
    generation_hi: u32,
) -> i32 {
    let generation = (u64::from(generation_hi) << 32) | u64::from(generation_lo);
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let result = table
        .memory_groups()
        .retire_image(pid, generation)
        .map(|()| 0)
        .unwrap_or_else(|e| -(e as i32));
    if result == 0 {
        // Cancelling a committed, never-started exec may remove the last
        // host hold after all outgoing execution receipts already retired.
        runtime_core::wait_park::note_children_changed();
        if !table.memory_group_removal_pending(pid)
            && table.get(pid).is_some_and(|p| {
                p.ppid == crate::process_table::SYNTHETIC_INIT_PID
                    && p.state == ProcessState::Exited && p.exit_published
            })
        {
            return reap_for_init_and_cleanup(pid);
        }
    }
    result
}

/// Copy the exact unsigned image generation into an owned host scratch lease.
/// Keep status separate from all 64 generation bits; negative i64 sentinels
/// would alias valid generations after the high bit becomes set.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_process_exec_generation(
    pid: u32,
    out_ptr: *mut u8,
    out_capacity: u32,
) -> i32 {
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if out_capacity != 8 {
        return -(Errno::EINVAL as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.exec_generation(pid) {
        Ok(generation) => {
            let output = unsafe { core::slice::from_raw_parts_mut(out_ptr, 8) };
            output.copy_from_slice(&generation.to_le_bytes());
            8
        }
        Err(error) => -(error as i32),
    }
}

/// Classify a request the host observed on a channel of image `generation`
/// of `pid`: `IMAGE_REQUEST_CURRENT`, `IMAGE_REQUEST_EXEC_RETIRED`, or a
/// negative errno (`ESRCH` when the process has no such image).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_image_request(pid: u32, generation: u64) -> i32 {
    use crate::process_table::ImageRequest;
    use wasm_posix_shared::abi::{IMAGE_REQUEST_CURRENT, IMAGE_REQUEST_EXEC_RETIRED};
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.image_request(pid, generation) {
        Ok(ImageRequest::Current) => IMAGE_REQUEST_CURRENT,
        Ok(ImageRequest::ExecRetired) => IMAGE_REQUEST_EXEC_RETIRED,
        Err(error) => -(error as i32),
    }
}

/// Pick the next live process/fd that should receive a host-bridged TCP
/// connection for `port`.
///
/// Writes `{ u32 pid, i32 fd }` to `out_ptr`; returns 1 if a target was
/// written, 0 if none exists, or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pick_tcp_listener_target(
    port: u32,
    exclude_pid: u32,
    out_ptr: *mut u8,
    out_capacity: u32,
) -> i32 {
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if out_capacity != 8 {
        return -(Errno::EINVAL as i32);
    }
    if port > u16::MAX as u32 {
        return -(Errno::EINVAL as i32);
    }

    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.pick_tcp_listener_target(port as u16, exclude_pid) {
        Ok(Some((pid, fd))) => {
            let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, 8) };
            out[0..4].copy_from_slice(&pid.to_le_bytes());
            out[4..8].copy_from_slice(&fd.to_le_bytes());
            1
        }
        Ok(None) => 0,
        Err(error) => -(error as i32),
    }
}

/// Drain the complete bounded Rust-owned timer identity list for host teardown.
///
/// Writes `{ u32 cancel_alarm, u32 posix_count, u32 timer_ids[posix_count] }`
/// into the caller's exact scratch capacity. The return value is
/// `posix_count`. If the complete list does not fit, returns `ERANGE` without
/// consuming any timer state. A reaped limbo group identity returns `ESRCH`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_take_process_timer_cleanup(
    pid: u32,
    out_ptr: *mut u8,
    out_capacity: u32,
) -> i32 {
    const HEADER_BYTES: usize = 8;
    const TIMER_ID_BYTES: usize = 4;

    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let out_capacity = out_capacity as usize;
    if out_capacity < HEADER_BYTES + TIMER_ID_BYTES
        || (out_capacity - HEADER_BYTES) % TIMER_ID_BYTES != 0
    {
        return -(Errno::EINVAL as i32);
    }
    let max_timer_ids = (out_capacity - HEADER_BYTES) / TIMER_ID_BYTES;

    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    let cleanup = match proc.take_host_timer_cleanup(max_timer_ids) {
        Ok(cleanup) => cleanup,
        Err(error) => return -(error as i32),
    };

    let out_len = HEADER_BYTES + cleanup.posix_timer_ids.len() * TIMER_ID_BYTES;
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, out_len) };
    out[0..4].copy_from_slice(&(cleanup.cancel_alarm as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(cleanup.posix_timer_ids.len() as u32).to_le_bytes());
    for (index, timer_id) in cleanup.posix_timer_ids.iter().enumerate() {
        let offset = HEADER_BYTES + index * TIMER_ID_BYTES;
        out[offset..offset + TIMER_ID_BYTES].copy_from_slice(&timer_id.to_le_bytes());
    }
    cleanup.posix_timer_ids.len() as i32
}

/// Record that the host observed `pid` end without the kernel seeing it
/// exit, for `cause` (a `HostProcessFailure`), and let the kernel decide the
/// signal it died of (`host_process_failure::signal`).
///
/// Used when a Worker cannot start, traps, or vanishes before the guest
/// reaches SYS_EXIT, and when the host contains or tears down a process.
/// `trap` is zero or the `WasmIndirectCallTrap` the engine reported. The
/// process remains as an Exited zombie until a parent wait consumes it; one
/// that already exited keeps its recorded status.
///
/// Returns 0, or `-EINVAL` for an unknown cause or trap.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_mark_process_failed(pid: u32, cause: u32, trap: u32) -> i32 {
    use abi::{HostProcessFailure, WasmIndirectCallTrap};
    let Some(cause) = HostProcessFailure::from_u32(cause) else {
        return -(Errno::EINVAL as i32);
    };
    let trap = match trap {
        0 => None,
        value if value == WasmIndirectCallTrap::SignatureMismatch as u32 => {
            Some(WasmIndirectCallTrap::SignatureMismatch)
        }
        value if value == WasmIndirectCallTrap::NullOrSignatureMismatch as u32 => {
            Some(WasmIndirectCallTrap::NullOrSignatureMismatch)
        }
        _ => return -(Errno::EINVAL as i32),
    };
    let signum = crate::host_process_failure::signal(cause, trap);
    let detail = Some(crate::host_process_failure::SignalDeathDetail::for_report(cause, trap));
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::SignalExit { pid, signum, detail },
    ) {
        Ok(LifecycleCompletion::Signaled) => 0,
        Ok(_) => unreachable!("signal exit lifecycle completion"),
        Err(error) => -(error as i32),
    }
}

/// Take in what the host saw of its programs and answer with what it does
/// now (`wasm_posix_shared::program_control`, `runtime_core::program_control`).
///
/// Both extents hold whole records. Returns the bytes written to `out_ptr`,
/// or a negative errno, in which case nothing was learned. When the result
/// fills the extent, an empty report (`facts_len` 0) returns the rest.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_program_report(
    facts_ptr: *const u8,
    facts_len: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    if facts_ptr.is_null() || out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    // The records are decoded before anything is written, but the two slices
    // exist at once, so the extents must not overlap.
    let (facts, out) = unsafe {
        (
            core::slice::from_raw_parts(facts_ptr, facts_len as usize),
            core::slice::from_raw_parts_mut(out_ptr, out_len as usize),
        )
    };
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.program_control().report_wire(facts, out) {
        Ok(written) => written as i32,
        Err(error) => -(error as i32),
    }
}

/// Reap an exited direct child after wait/waitid consumes it.
///
/// This keeps the parent/child/exited invariant in Rust instead of allowing
/// the host to remove arbitrary process-table entries during wait handling.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_reap_exited_child(parent_pid: u32, child_pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if !table.is_exited_child_of(parent_pid, child_pid) {
        return -(Errno::ECHILD as i32);
    }
    // Init reaps its children at once; the exchange agent is one of them,
    // and how it ended decides activation's next step.
    if parent_pid == crate::process_table::SYNTHETIC_INIT_PID {
        return reap_for_init_and_cleanup(child_pid);
    }
    reap_process_and_cleanup(child_pid)
}

/// Check whether SIGCHLD stop/continue notifications are suppressed.
/// SA_NOCLDSTOP never suppresses the wait status record itself.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_has_sa_nocldstop(pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => {
            let action = proc.signals.get_action(wasm_posix_shared::signal::SIGCHLD);
            i32::from(action.flags & wasm_posix_shared::signal::SA_NOCLDSTOP != 0)
        }
        None => -(Errno::ESRCH as i32),
    }
}

/// Find a thread of `pid` that currently has `signum` unblocked. Returns
/// a positive TID (the process PID for the main thread, allocated TIDs for
/// worker threads), 0 if no thread accepts it, or -ESRCH if the process
/// does not exist. The host uses this to choose which thread's channel to
/// wake when delivering a shared signal.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pick_signal_target_tid(pid: u32, signum: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => {
            if signum == 0 || signum >= 65 {
                return 0;
            }
            proc.pick_thread_for_shared_signal(signum)
                .map(|t| t as i32)
                .unwrap_or(0)
        }
        None => -(Errno::ESRCH as i32),
    }
}

/// Returns 1 iff thread `tid` of process `pid` has at least one deliverable
/// signal right now (i.e. pending-for-tid with the thread's own blocked
/// mask applied). Returns 0 otherwise, -ESRCH if the process does not
/// exist. The host uses this after queuing a signal to decide whether a
/// specific thread's channel should be woken from a blocking syscall.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_thread_has_deliverable(pid: u32, tid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => {
            if !proc.is_live_explicit_tid(tid) {
                return -(Errno::ESRCH as i32);
            }
            if proc.deliverable_for(tid) != 0 {
                1
            } else {
                0
            }
        }
        None => -(Errno::ESRCH as i32),
    }
}

/// Generate one process-directed signal from a host-owned asynchronous event.
///
/// WHY: alarm expiry and child lifecycle notification occur after the guest
/// syscall that armed or caused them has returned. Re-entering the target's
/// syscall channel as a synthetic `kill()` would compete with an exact blocked
/// retry owned by that task and can truthfully fail with EBUSY. This boundary
/// names the target explicitly, creates no caller task authority, and retains
/// the historical self-`kill()` SI_USER metadata until richer event-specific
/// siginfo is represented by the ABI.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_generate_host_signal(pid: u32, signum: u32) -> i32 {
    use wasm_posix_shared::signal::NSIG;

    if signum >= NSIG && signum != 0 {
        return -(Errno::EINVAL as i32);
    }

    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some((proc, advisory_locks)) = table.process_and_advisory_locks(pid)
    else {
        return -(Errno::ESRCH as i32);
    };
    if !proc.is_live_explicit_tid(proc.pid) {
        return -(Errno::ESRCH as i32);
    }
    if signum == 0 {
        return 0;
    }

    let sender_uid = proc.real_uid();
    proc.raise_signal_with_metadata(signum, 0, 0, pid, sender_uid);
    if let Some(target_tid) = proc.pick_thread_for_shared_signal(signum) {
        let mut host = WasmHostIO;
        let _ = deliver_pending_signals_for_tid_with_locks(
            proc,
            advisory_locks,
            &mut host,
            target_tid,
        );
    }
    0
}

/// Get the CWD for a specific process.
///
/// A zero capacity queries the complete byte length without dereferencing the
/// pointer. A positive short capacity returns `-ERANGE` without writing.
/// Otherwise this writes the complete CWD and returns its byte length.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_cwd(pid: u32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => unsafe {
            crate::complete_copy::copy_complete_bytes(&proc.cwd, buf_ptr, buf_len)
        },
        None => -(Errno::ESRCH as i32),
    }
}

/// Get the file path for an fd in a specific process.
/// Used by the host to resolve fexecve fd paths.
///
/// The zero-capacity query and complete-or-`ERANGE` copy contract matches
/// `kernel_get_cwd`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fd_path(pid: u32, fd: i32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    kernel_copy_fd_path(pid, fd, buf_ptr, buf_len, false)
}

/// Get the directory path for a dirfd in a specific process.
///
/// Relative `execveat` and *at-style host lookups must prove that their base
/// descriptor is a directory before joining its path. This has the same
/// zero-capacity query and complete-or-`ERANGE` copy contract as
/// `kernel_get_fd_path`, but returns `-ENOTDIR` for another file type.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_dirfd_path(
    pid: u32,
    fd: i32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    kernel_copy_fd_path(pid, fd, buf_ptr, buf_len, true)
}

fn kernel_copy_fd_path(
    pid: u32,
    fd: i32,
    buf_ptr: *mut u8,
    buf_len: u32,
    require_directory: bool,
) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => match proc.fd_table.get(fd) {
            Ok(entry) => {
                let ofd_idx = entry.ofd_ref.0;
                match proc.ofd_table.get(ofd_idx) {
                    Some(ofd) => {
                        if require_directory && ofd.file_type != FileType::Directory {
                            return -(Errno::ENOTDIR as i32);
                        }
                        if ofd.path.is_empty() {
                            return -(Errno::ENOENT as i32);
                        }
                        unsafe {
                            crate::complete_copy::copy_complete_bytes(
                                &ofd.path,
                                buf_ptr,
                                buf_len,
                            )
                        }
                    }
                    None => -(Errno::EBADF as i32),
                }
            }
            Err(e) => -(e as i32),
        },
        None => -(Errno::ESRCH as i32),
    }
}

/// Return 1 when `fd` names a live descriptor in `pid`, 0 when it does not,
/// and a negative errno when the process itself is absent.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fd_is_open(pid: u32, fd: i32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => i32::from(proc.fd_table.get(fd).is_ok()),
        None => -(Errno::ESRCH as i32),
    }
}

/// Return 1 when `fd` can back host-persisted MAP_SHARED writeback, 0 for an
/// unsupported or absent descriptor, and `-ESRCH` when `pid` is absent.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fd_supports_mmap_writeback(pid: u32, fd: i32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc) => i32::from(syscalls::fd_supports_mmap_writeback(proc, fd)),
        None => -(Errno::ESRCH as i32),
    }
}

/// Snapshot the process table for the host (Kandelo Inspector → Procs tab,
/// and any host that wants a `ps`-equivalent view without spawning a user
/// process). Walks every active pid and writes a compact, length-prefixed
/// binary record per process into the host-supplied scratch buffer.
///
/// Zombie (Exited) processes are omitted by default — the kandelo Inspector
/// wants a live-process view, including stopped processes, and the kernel
/// keeps zombies around for waitpid() reap semantics. Procfs still surfaces
/// them via /proc/[pid].
///
/// Wire format (all integers little-endian):
///
///   u32  count
///   for each process:
///     u32  pid
///     u32  ppid
///     u32  uid             -- effective uid for ps-style USER display
///     u32  gid             -- effective gid
///     u64  vsize_bytes    -- sum of mmap-region sizes
///     u32  state          -- 'R' (running) or 'T' (stopped) as ASCII
///     u32  comm_len
///     u32  cmdline_len
///     [comm_len bytes]    -- process_name(proc) — basename of argv[0]
///     [cmdline_len bytes] -- null-separated argv (same shape as /proc/<pid>/cmdline)
///
/// Returns total bytes written on success or -ENOSPC if the buffer is too
/// small (the host can retry with a larger scratch alloc).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_enum_procs(out_ptr: *mut u8, out_len: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };

    // First pass: compute total bytes we need to write so we can fail fast
    // on a too-small buffer rather than partial-writing. Skip zombies on
    // the count too so the size estimate matches what we actually emit.
    let mut need: usize = process_snapshot_wire::RECORDS_OFFSET;
    for proc in table.iter() {
        if matches!(
            proc.state,
            crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo
        ) {
            continue;
        }
        let cmdline_len = match crate::procfs::cmdline_len(proc) {
            Ok(length) => length,
            Err(error) => return -(error as i32),
        };
        let comm = process_name_bytes(proc);
        let record_bytes = match process_snapshot_record_bytes(comm.len(), cmdline_len) {
            Ok(bytes) => bytes,
            Err(errno) => return -(errno as i32),
        };
        need = match need.checked_add(record_bytes) {
            Some(size) => size,
            None => return -(Errno::EOVERFLOW as i32),
        };
    }
    if need > out_len as usize {
        return -(Errno::ENOSPC as i32);
    }
    if need > i32::MAX as usize {
        return -(Errno::EOVERFLOW as i32);
    }
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }

    let buf = unsafe { core::slice::from_raw_parts_mut(out_ptr, need) };
    let mut off = process_snapshot_wire::RECORDS_OFFSET;

    // count placeholder — patched after we finish walking.
    buf[process_snapshot_wire::COUNT_OFFSET
        ..process_snapshot_wire::COUNT_OFFSET + process_snapshot_wire::COUNT_BYTES]
        .copy_from_slice(&0_u32.to_le_bytes());
    let mut written: u32 = 0;

    for proc in table.iter() {
        // Drop zombies and reaped limbo identities, but retain stopped
        // processes in the live-process view.
        if matches!(
            proc.state,
            crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo
        ) {
            continue;
        }
        let cmdline = match crate::procfs::generate_cmdline(proc) {
            Ok(cmdline) => cmdline,
            Err(error) => return -(error as i32),
        };
        let comm = process_name_bytes(proc);
        let state: u32 = match proc.state {
            crate::process::ProcessState::Running => b'R' as u32,
            crate::process::ProcessState::Stopped => b'T' as u32,
            crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo => {
                unreachable!("non-live processes were filtered above")
            }
        };
        let vsize: u64 = proc.memory.mappings().iter().map(|r| r.len as u64).sum();

        let comm_len = match u32::try_from(comm.len()) {
            Ok(length) => length,
            Err(_) => return -(Errno::EOVERFLOW as i32),
        };
        let cmdline_len = match u32::try_from(cmdline.len()) {
            Ok(length) => length,
            Err(_) => return -(Errno::EOVERFLOW as i32),
        };
        if write_process_snapshot_record(
            buf,
            &mut off,
            &ProcessSnapshotHeader {
                pid: proc.pid,
                ppid: proc.ppid,
                uid: proc.effective_uid(),
                gid: proc.effective_gid(),
                vsize,
                state,
                comm_len,
                cmdline_len,
            },
            comm,
            &cmdline,
        )
        .is_err()
        {
            return -(Errno::EIO as i32);
        }
        written += 1;
    }
    // Patch the count.
    let count_bytes = written.to_le_bytes();
    buf[process_snapshot_wire::COUNT_OFFSET
        ..process_snapshot_wire::COUNT_OFFSET + process_snapshot_wire::COUNT_BYTES]
        .copy_from_slice(&count_bytes);
    off as i32
}

/// Write the contents of `/proc/<pid>/maps` (Linux-style smaps-ish text)
/// into the host buffer. Returns bytes written, or `-ENOSPC` if the buffer
/// is too small, `-ESRCH` if the pid doesn't exist.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_read_proc_maps(pid: u32, out_ptr: *mut u8, out_len: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = match table.get(pid) {
        Some(p) => p,
        None => return -(Errno::ESRCH as i32),
    };
    let maps = match crate::procfs::generate_maps(proc) {
        Ok(maps) => maps,
        Err(error) => return -(error as i32),
    };
    if maps.len() > out_len as usize {
        return -(Errno::ENOSPC as i32);
    }
    if maps.is_empty() { return 0; }
    if out_ptr.is_null() { return -(Errno::EFAULT as i32); }
    let buf = unsafe { core::slice::from_raw_parts_mut(out_ptr, maps.len()) };
    buf.copy_from_slice(&maps);
    maps.len() as i32
}

// Local helpers for kernel_enum_procs. Kept here (not in procfs.rs) because
// they're tied to the host-callable wire format, not the user-visible procfs
// text generators.

/// Process name (basename of argv[0], or "[kernel]" for an empty argv).
/// Mirrors `process_name(proc)` from procfs.rs but returns bytes directly so
/// we don't bounce through `&str` formatting.
fn process_name_bytes(proc: &crate::process::Process) -> &[u8] {
    if let Some(arg0) = proc.argv.first() {
        // Strip directory prefix to match `comm` semantics.
        match arg0.iter().rposition(|&b| b == b'/') {
            Some(index) => &arg0[index + 1..],
            None => arg0,
        }
    } else {
        b"[kernel]"
    }
}

/// Dequeue one pending Handler signal for an exact live task.
/// Writes the shared `kernel_scratch_wire` signal-delivery record to `out_ptr`.
/// Applies sa_mask | sig_bit(signum) to the process's blocked mask (POSIX).
/// Returns signum (>0) if a signal was dequeued, 0 if none pending.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_dequeue_signal(
    pid: u32,
    tid: u32,
    out_ptr: *mut u8,
    out_capacity: u32,
) -> i32 {
    if let Err(error) = crate::process_wire::validate_signal_delivery_output(out_ptr, out_capacity) {
        return -(error as i32);
    }
    // Default actions can exit the process. Apply the table-wide exit through
    // this same guard before any caller can publish a prepared signal.
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.memory_group_task(pid, tid).ok().flatten().is_some() {
        // Grouped caught-signal custody belongs to its retained completion.
        // The ordinary scratch dequeue may not consume a second signal.
        return -(Errno::EOPNOTSUPP as i32);
    }
    dequeue_signal_record(table, pid, tid, out_ptr)
}

/// The in-thread kernel's caught-signal handoff for a memory-group task: the
/// dequeue [`kernel_dequeue_signal`] performs, which refuses a group task
/// because its caught signal belongs to its channel's retained completion.
/// An in-thread call takes one only while that channel is idle
/// (`ProcessTable::group_channel_idle`), so no completion holds or will
/// take it: the thread returns to libc from this call, not from the channel.
/// `out_ptr` must hold `SIGNAL_DELIVERY_BYTES`.
pub(crate) fn direct_group_dequeue_signal(pid: u32, tid: u32, out_ptr: *mut u8) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.memory_group_task(pid, tid) {
        Ok(Some(admission)) if table.group_channel_idle(admission.record()) => {}
        Ok(Some(_)) => return -(Errno::EBUSY as i32),
        Ok(None) => return -(Errno::EINVAL as i32),
        Err(error) => return -(error as i32),
    }
    dequeue_signal_record(table, pid, tid, out_ptr)
}

/// Dequeue one caught signal for task `pid`/`tid` and write its delivery
/// record to `out_ptr` (`SIGNAL_DELIVERY_BYTES`, validated by the caller).
/// The caller holds the kernel lock guard.
fn dequeue_signal_record(table: &mut crate::process_table::ProcessTable, pid: u32, tid: u32, out_ptr: *mut u8) -> i32 {
    use wasm_posix_shared::kernel_scratch_wire as signal_wire;
    let (proc, locks) = match table.task_and_advisory_locks(pid, tid) {
        Some(pair) => pair, None => return -(Errno::ESRCH as i32),
    };
    match crate::signal::dequeue_caught_signal_for_task(proc, locks, &mut WasmHostIO, tid) {
        Ok(Some(record)) => {
            let encoded = crate::process_wire::encode_signal_delivery_record(record);
            unsafe { slice::from_raw_parts_mut(out_ptr, signal_wire::SIGNAL_DELIVERY_BYTES as usize) }
                .copy_from_slice(&encoded);
            record.signum as i32
        }
        Ok(None) => 0,
        Err(error) => -(error as i32),
    }
}

/// The operation `tid` was blocked in suppresses SA_RESTART for the caught
/// signal just dequeued for it: a timed wait, or a socket with a receive or
/// send timeout. The kernel's record of the handler frame then refuses the
/// restart when an image importing kandelo.syscall-submit.v2 returns from
/// the handler. Returns 1 when a frame changed, 0 when none applied, or a
/// negative errno for an unknown task.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_signal_suppress_restart(pid: u32, tid: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.get_mut(pid) {
        Some(proc) if proc.is_live_explicit_tid(tid) => proc.suppress_restart_for(tid) as i32,
        _ => -(Errno::ESRCH as i32),
    }
}

/// Report whether [`kernel_dequeue_signal`] has anything to do for a task.
///
/// Returns 0 only when that call would return 0 and change nothing: the
/// task is a live, ordinary (not memory-group) task with no stack fault and
/// no deliverable signal. Returns 1 in every other case, including the ones
/// where the dequeue reports an error, so the host still makes the full call
/// and sees its answer. The host asks this after each syscall and leases
/// scratch for the dequeue only on 1. Most syscalls find no signal, and the
/// lease and scoped export call cost far more than the Rust check.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_signal_dequeue_has_work(pid: u32, tid: u32) -> u32 {
    signal_dequeue_has_work(pid, tid, true)
}

/// [`kernel_signal_dequeue_has_work`]. `may_be_grouped` is false only for the
/// in-thread kernel, whose own dequeue serves memory-group tasks too
/// (`direct_group_dequeue_signal`), so it needs no membership lookup.
// Engines compile each Wasm function on its first call, so a separate
// function here adds a compile to the first syscall that reaches it.
// Inlined, it compiles with its two callers; the copy in the export is
// small.
#[inline(always)]
pub(crate) fn signal_dequeue_has_work(pid: u32, tid: u32, may_be_grouped: bool) -> u32 {
    // The dequeue this stands in for is a guarded scope, and entering and
    // leaving one applies queued process exits and drains private-mapping
    // releases. Keep that boundary here so skipping the dequeue does not
    // also delay that work to some later export.
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let ordinary = if may_be_grouped {
        // The kernel Worker asks on every call. The lookup is under 0.3% of
        // its time on a channel getuid (Node CPU profile, 2026-12-22), too
        // little for recording membership per channel to show.
        matches!(table.memory_group_task(pid, tid), Ok(None))
    } else {
        table.validate_task(pid, tid).is_ok()
    };
    if pid == crate::process_table::SYNTHETIC_INIT_PID || !ordinary {
        return 1;
    }
    match table.get(pid) {
        Some(proc) if proc.is_live_explicit_tid(tid) => {
            crate::signal::caught_signal_dequeue_has_work(proc, tid) as u32
        }
        _ => 1,
    }
}

/// Read and check what `execve` or `execveat` asks for (`exec_request`).
/// `path`, `argv` and `envp` are addresses in the caller's memory; `execve`
/// passes `AT_FDCWD` and no flags. Returns a token for the checked copy, which
/// `kernel_exec_request_end` releases, or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_begin(
    pid: u32,
    caller_tid: u32,
    dirfd: i32,
    path: u64,
    argv: u64,
    envp: u64,
    flags: u32,
) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    if !proc.is_live_explicit_tid(caller_tid) {
        return -(Errno::ESRCH as i32);
    }
    let arguments = crate::exec_request::ExecArguments { dirfd, path, argv, envp, flags };
    match crate::exec_request::ExecRequest::read(proc, &mut WasmHostIO, caller_tid, arguments) {
        Ok(request) => proc.exec_requests.insert(request) as i32,
        Err(error) => -(error as i32),
    }
}

/// Ask for the first program of a process the host made. It gets the arguments
/// and environment the process has. Returns a token as
/// `kernel_exec_request_begin` does.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_first(pid: u32, path_ptr: usize, path_len: usize) -> i32 {
    let path = match checked_exec_path(path_ptr, path_len) {
        Ok(path) => path,
        Err(error) => return -(error as i32),
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some(proc) = table.get_mut(pid) else {
        return -(Errno::ESRCH as i32);
    };
    let owner = crate::exec_request::process_owner(proc, pid);
    match crate::exec_request::ExecRequest::first_program(proc, owner, path) {
        Ok(request) => proc.exec_requests.insert(request) as i32,
        Err(error) => -(error as i32),
    }
}

/// The token of the request `kernel_spawn_process` made for its child's
/// program, or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_of_spawn(parent_pid: u32, child_pid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(child) = table.get(child_pid) else {
        return -(Errno::ESRCH as i32);
    };
    match child.exec_requests.of_spawn(parent_pid) {
        Ok(token) => token as i32,
        Err(error) => -(error as i32),
    }
}

/// Find and read the program one request asks for
/// (`ProcessTable::resolve_exec_request`). Returns its retained target.
/// `-EAGAIN` means that bytes are still arriving; the host waits and calls
/// again. After any other error the request says why if the errno does not,
/// and the host ends it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_resolve(pid: u32, token: u32, expected_abi: u32) -> i32 {
    // The program image is read from the file as mappings last published it;
    // see `fence_channel_storage`.
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.resolve_exec_request(&mut WasmHostIO, pid, token, expected_abi) {
        Ok(target) => target as i32,
        Err(error) => -(error as i32),
    }
}

/// Retain and read the file at `path`, a possible memory-group build of the
/// program one request found (`ProcessTable::resolve_exec_image`). Returns a
/// target the host cancels, or a negated errno; `-EAGAIN` as above.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_resolve_image(
    pid: u32,
    token: u32,
    path_ptr: usize,
    path_len: usize,
) -> i32 {
    let path = match checked_exec_path(path_ptr, path_len) {
        Ok(path) => path,
        Err(error) => return -(error as i32),
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.resolve_exec_image(&mut WasmHostIO, pid, token, path) {
        Ok(image) => image as i32,
        Err(error) => -(error as i32),
    }
}

/// Copy entry `index` of what `kind` (`process_metadata_contract`) names in
/// one exec request into `out`, complete or `-ERANGE` (a zero capacity queries
/// the length); `-EINVAL` past the last entry. A path or name is its pieces in
/// order.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_read(
    pid: u32,
    token: u32,
    kind: u32,
    index: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(pid) else {
        return -(Errno::ESRCH as i32);
    };
    match proc.exec_requests.get(token).and_then(|request| request.entry(kind, index as usize)) {
        Ok(Some(entry)) => unsafe {
            crate::complete_copy::copy_complete_bytes(entry, out_ptr, out_len)
        },
        Ok(None) => -(Errno::EINVAL as i32),
        Err(error) => -(error as i32),
    }
}

/// End an exec request that starts no program, and give up its files. A
/// committed or cancelled target has already ended its request.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_request_end(pid: u32, token: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.end_exec_request(&mut WasmHostIO, pid, token) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

fn checked_exec_path<'a>(path_ptr: usize, path_len: usize) -> Result<&'a [u8], Errno> {
    if path_len > wasm_posix_shared::platform_limits::PATH_MAX_BYTES {
        return Err(Errno::ENAMETOOLONG);
    }
    if path_len == 0 {
        return Ok(&[]);
    }
    if path_ptr == 0 || path_ptr.checked_add(path_len).is_none() {
        return Err(Errno::EFAULT);
    }
    Ok(unsafe { core::slice::from_raw_parts(path_ptr as *const u8, path_len) })
}

/// Attach the executable a host launched `pid` from, named by a path in that
/// process's namespace (`exec_target::attach_exe_path`). Returns 0 or a
/// negative errno.
///
/// A host calls this once, after it creates a process and before the process
/// runs, for a launch the kernel did not resolve itself; an exec and a
/// `posix_spawn` keep the target their commit already resolved.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_attach_exe_path(
    pid: u32,
    path_ptr: usize,
    path_len: usize,
) -> i32 {
    let path = match checked_exec_path(path_ptr, path_len) {
        Ok(path) => path,
        Err(error) => return -(error as i32),
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some((proc, advisory_locks)) = table.process_and_advisory_locks(pid) else {
        return -(Errno::ESRCH as i32);
    };
    let mut host = WasmHostIO;
    match crate::exec_target::attach_exe_path(proc, advisory_locks, &mut host, path) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Attach the executable a host launched `pid` from when the host supplied
/// the program's bytes and no file holds them: `handle` is a host file handle
/// onto those bytes (`exec_target::attach_exe_host_handle`), and the kernel
/// owns it from this call on -- a refusal closes it. `name_ptr`/`name_len` is
/// the name the host launched it under. Returns 0 or a negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_process_attach_exe_handle(
    pid: u32,
    handle: i64,
    name_ptr: usize,
    name_len: usize,
) -> i32 {
    let mut host = WasmHostIO;
    let name = match checked_exec_path(name_ptr, name_len) {
        Ok(name) => name,
        Err(error) => {
            if handle >= 0 {
                let _ = host.host_close(handle);
            }
            return -(error as i32);
        }
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let Some((proc, advisory_locks)) = table.process_and_advisory_locks(pid) else {
        if handle >= 0 {
            let _ = host.host_close(handle);
        }
        return -(Errno::ESRCH as i32);
    };
    match crate::exec_target::attach_exe_host_handle(proc, advisory_locks, &mut host, handle, name)
    {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_spawn_exec_target_prepare_handle(
    parent_pid: u32,
    child_pid: u32,
    handle: i64,
    name_ptr: usize,
    name_len: u32,
) -> i32 {
    let mut host = WasmHostIO;
    let name = match checked_exec_path(name_ptr, name_len as usize) {
        Ok(name) => name,
        Err(error) => {
            if handle >= 0 { let _ = host.host_close(handle); }
            return -(error as i32);
        }
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let parent_exists = table.get(parent_pid).is_some();
    let (child, locks) = match table.process_and_advisory_locks(child_pid) {
        Some(pair) if parent_exists && pair.0.ppid == parent_pid => pair,
        _ => {
            if handle >= 0 { let _ = host.host_close(handle); }
            return -(Errno::ESRCH as i32);
        }
    };
    let owner = crate::exec_target::PreparedExecOwner::Spawn {
        parent_pid, child_pid, launch: child.exec_generation,
    };
    match crate::exec_target::prepare_host_program(child, locks, &mut host, owner, handle, name) {
        Ok(token) => token as i32,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_target_size(owner_pid: u32, target: u32) -> i64 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(owner_pid) else {
        return -(Errno::ESRCH as i64);
    };
    match crate::exec_target::size(proc, owner_pid, target) {
        Ok(size) => size,
        Err(error) => -(error as i64),
    }
}

/// Write the identity of the prepared byte observation. Zero means no proof,
/// eight bytes carry a LE kernel-local file version, and 32 a portable archive key.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_target_content_identity(
    owner_pid: u32, target: u32, out_ptr: usize, out_len: usize,
) -> i32 {
    if out_ptr == 0 || out_len < 32 || out_ptr.checked_add(32).is_none() {
        return -(Errno::EFAULT as i32);
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(owner_pid) else {
        return -(Errno::ESRCH as i32);
    };
    use crate::exec_target::ExecContentIdentity;
    let identity = match crate::exec_target::content_identity(proc, owner_pid, target) {
        Ok(Some(identity)) => identity,
        Ok(None) => return 0,
        Err(error) => return -(error as i32),
    };
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as *mut u8, 32) };
    match identity {
        ExecContentIdentity::FileVersion(id) => {
            out[..8].copy_from_slice(&id.get().to_le_bytes());
            8
        }
        ExecContentIdentity::Archive(key) => {
            out.copy_from_slice(&key);
            32
        }
    }
}

/// Copy the bytes a resolved target holds, from `offset`, into `buffer`.
/// Returns their number, 0 at the end, or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_target_read(
    owner_pid: u32,
    target: u32,
    offset: u64,
    buffer_ptr: usize,
    buffer_len: usize,
) -> i32 {
    if buffer_ptr == 0 || buffer_ptr.checked_add(buffer_len).is_none() {
        return -(Errno::EFAULT as i32);
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(owner_pid) else {
        return -(Errno::ESRCH as i32);
    };
    let bytes = match crate::exec_target::artifact_bytes(proc, owner_pid, target) {
        Ok(bytes) => bytes,
        Err(error) => return -(error as i32),
    };
    let rest = usize::try_from(offset).ok().and_then(|offset| bytes.get(offset..)).unwrap_or(&[]);
    let count = rest.len().min(buffer_len).min(i32::MAX as usize);
    unsafe { core::ptr::copy_nonoverlapping(rest.as_ptr(), buffer_ptr as *mut u8, count) };
    count as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_target_cancel(owner_pid: u32, target: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let (proc, advisory_locks) = match table.process_and_advisory_locks(owner_pid) {
        Some(pair) => pair,
        None => return -(Errno::ESRCH as i32),
    };
    let mut host = WasmHostIO;
    match crate::exec_target::cancel(proc, advisory_locks, &mut host, owner_pid, target) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_exec_commit(pid: u32, caller_tid: u32, target: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::Exec {
            pid,
            tid: caller_tid,
            target,
        },
    ) {
        Ok(LifecycleCompletion::Exec) => 0,
        Ok(_) => unreachable!("exec lifecycle completion"),
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_initial_exec_commit(pid: u32, target: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.commit_initial_target(&mut WasmHostIO, pid, target) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_spawn_exec_commit(
    parent_pid: u32,
    child_pid: u32,
    target: u32,
) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::SpawnExec {
            parent: parent_pid,
            child: child_pid,
            target,
        },
    ) {
        Ok(LifecycleCompletion::Exec) => 0,
        Ok(_) => unreachable!("spawn exec lifecycle completion"),
        Err(error) => -(error as i32),
    }
}

/// Handle a syscall via the channel protocol.
///
/// Reads the channel layout from kernel Memory at `offset`:
///   - syscall number at offset+4
///   - args[0..6] at offset+8
///
/// `pid` identifies which process to service.
///
/// Given an EAGAIN result from mq_timedsend/mq_timedreceive, decide the errno
/// to surface based on the optional absolute-timeout pointer and the
/// descriptor's non-blocking flag. POSIX rules:
///   * NULL timeout → EAGAIN (host retries forever for blocking mode, returns
///     immediately for non-blocking mode via host_is_mq_nonblock check).
///   * Invalid tv_nsec (negative or >= 1e9) AND the call would have blocked
///     → EINVAL (checked only when queue is full/empty).
///   * Non-blocking descriptor → EAGAIN.
///   * Blocking descriptor + abs_timeout <= now (CLOCK_REALTIME) → ETIMEDOUT.
///   * Otherwise EAGAIN (host retries; subsequent calls re-check the deadline).
fn mq_timed_blocking_errno(timeout_ptr: usize, nonblock: bool) -> i32 {
    let eagain = -(Errno::EAGAIN as i32);
    if timeout_ptr == 0 {
        return eagain;
    }
    let tp = timeout_ptr as *const i64;
    let sec = unsafe { core::ptr::read_unaligned(tp) };
    let nsec = unsafe { core::ptr::read_unaligned(tp.offset(1)) };
    if nsec < 0 || nsec >= 1_000_000_000 {
        return -(Errno::EINVAL as i32);
    }
    if nonblock {
        return eagain;
    }
    let mut now_sec: i64 = 0;
    let mut now_nsec: i64 = 0;
    let rc = unsafe {
        host_clock_gettime(
            0, /* CLOCK_REALTIME */
            &mut now_sec as *mut i64,
            &mut now_nsec as *mut i64,
        )
    };
    if rc == 0 && (sec < now_sec || (sec == now_sec && nsec <= now_nsec)) {
        return -(Errno::ETIMEDOUT as i32);
    }
    eagain
}

fn activate_blocking_retry_for_current_task(
    syscall_nr: u32,
    retry_token: i64,
) -> Result<(), Errno> {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let tid = table.current_tid();
    let proc = table.current_process().ok_or(Errno::ESRCH)?;
    proc.blocked_retries
        .begin_host_dispatch(proc.pid, tid, syscall_nr, retry_token)
}

fn retain_blocking_retry_target(syscall_nr: u32, args: &[i64; 6]) -> Result<(), Errno> {
    let Ok(operation) = crate::blocked_retry::BlockingRetryOperation::from_syscall(syscall_nr)
    else {
        return Ok(());
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let tid = table.current_tid();
    let (proc, locks) = table
        .current_process_and_advisory_locks()
        .ok_or(Errno::ESRCH)?;
    let mut host = WasmHostIO;
    match operation {
        // A blocking advisory lock parks in the kernel and pins its own
        // target (`channel_fcntl_lock`, `channel_flock`); the EAGAIN that
        // reaches here is a non-blocking caller's answer, which no host
        // retries, so a pin taken now would never be released.
        crate::blocked_retry::BlockingRetryOperation::Fcntl
        | crate::blocked_retry::BlockingRetryOperation::Flock => {}
        crate::blocked_retry::BlockingRetryOperation::FileMetadata
        | crate::blocked_retry::BlockingRetryOperation::Read
        | crate::blocked_retry::BlockingRetryOperation::Write
        | crate::blocked_retry::BlockingRetryOperation::Pread
        | crate::blocked_retry::BlockingRetryOperation::Pwrite
        | crate::blocked_retry::BlockingRetryOperation::Accept
        | crate::blocked_retry::BlockingRetryOperation::Connect
        | crate::blocked_retry::BlockingRetryOperation::Send
        | crate::blocked_retry::BlockingRetryOperation::Recv
        | crate::blocked_retry::BlockingRetryOperation::Sendto
        | crate::blocked_retry::BlockingRetryOperation::Recvfrom
        | crate::blocked_retry::BlockingRetryOperation::Recvmsg => {
            syscalls::ensure_blocking_retry_ofd_binding(
                proc,
                locks,
                &mut host,
                tid,
                syscall_nr,
                args[0] as i32,
                None,
            )?;
        }
        crate::blocked_retry::BlockingRetryOperation::Sendfile => {
            syscalls::ensure_blocking_retry_ofd_pair_binding(
                proc,
                locks,
                &mut host,
                tid,
                syscall_nr,
                args[1] as i32,
                args[0] as i32,
            )?;
        }
        crate::blocked_retry::BlockingRetryOperation::CopyFileRange
        | crate::blocked_retry::BlockingRetryOperation::Splice => {
            syscalls::ensure_blocking_retry_ofd_pair_binding(
                proc,
                locks,
                &mut host,
                tid,
                syscall_nr,
                args[0] as i32,
                args[2] as i32,
            )?;
        }
        // kernel_sendmsg retains its SCM_RIGHTS template while the complete
        // canonical control wire is still available.
        crate::blocked_retry::BlockingRetryOperation::Sendmsg => return Ok(()),
        crate::blocked_retry::BlockingRetryOperation::MqSend
        | crate::blocked_retry::BlockingRetryOperation::MqReceive => {
            syscalls::ensure_blocking_retry_mqueue_binding(proc, tid, syscall_nr, args[0] as i32)?;
        }
        crate::blocked_retry::BlockingRetryOperation::MsgSend
        | crate::blocked_retry::BlockingRetryOperation::MsgReceive => {
            // A `msgsnd` that blocked has already bound itself, retaining the
            // exact bytes it copied out of the caller. `ensure_*` returns that
            // existing token untouched; a `msgrcv` has no caller input to
            // preserve and binds here.
            syscalls::ensure_blocking_retry_sysv_message_binding(
                proc,
                tid,
                syscall_nr,
                args[0] as i32,
                None,
            )?;
        }
        crate::blocked_retry::BlockingRetryOperation::Semop => {
            syscalls::ensure_blocking_retry_sysv_semaphore_binding(
                proc,
                tid,
                syscall_nr,
                args[0] as i32,
            )?;
        }
    }
    Ok(())
}

/// How the host delivered one channel request's arguments.
///
/// WHY an explicit transport, not the record magic: the magic is ordinary
/// bytes at the start of the data region. On the raw path that region holds
/// whatever the host staged there (a `write` payload, a path) or whatever an
/// earlier request left behind in the reused kernel scratch, so sniffing it
/// let user data that happened to begin with a record header redirect a raw
/// syscall -- and every later scalar-only syscall of any process that reused
/// the scratch -- to the syscall named in those bytes. The guest's request
/// flag says which transport it chose; the host turns that into the export it
/// calls, and the kernel decodes a record only on the record transport.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChannelTransport {
    /// Raw argument words and host-staged pointer payloads. Never decoded as
    /// a record, whatever the data region contains.
    Raw,
    /// The data region must hold a well-formed record for the syscall named
    /// in the header. Anything else is `EINVAL` to the calling syscall.
    Record,
}

fn finish_channel_dispatch(has_task_binding: bool) {
    if has_task_binding {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        if let Some(proc) = table.current_process() {
            proc.blocked_retries.clear_active();
            proc.blocked_retries.clear_dispatch();
        }
    }
    // Consume ambient task authority before cleanup can invoke a host close
    // callback. Cleanup needs no process identity, and a callback trap must
    // not leave a stale binding available to a later dispatch.
    unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
    // WHY: queue mutation cannot re-enter global resource tables while those
    // tables are borrowed. This conditional outer boundary makes every
    // channel syscall fail-safe against a newly introduced ancillary drop,
    // while the ordinary hot path pays only an empty-queue check.
    finish_machine_scm_rights_cleanup_if_pending();
    release_orphaned_ofd_locks();
    // A blocking KMS commit parks its caller (EAGAIN) without a wake-event
    // drain after it, so the display records it noted are queued, and the
    // host kicked, before this entry returns (`kgpu_queue_noted_display`).
    queue_noted_kgpu_display();
}

/// Run one decoded request of the task `kernel_set_current_tid` bound, and
/// consume that binding: the part of a syscall every transport shares. The
/// host transports decode a channel allocation first
/// ([`handle_owned_channel_allocation`]); the in-thread kernel, which already
/// holds the request, calls this directly.
///
/// `scratch_region` is all the kernel memory a rewritten pointer argument may
/// name. `GUEST_IO` selects the private guest-address transport at compile
/// time; raw and record requests keep their scratch interpretation and
/// parking decisions.
fn dispatch_request<const GUEST_IO: bool>(
    pid: u32,
    syscall_nr: u32,
    args: &[i64; 6],
    scratch_region: ChannelScratchRegion,
    retry_token: i64,
) -> ChannelDispatchOutcome {
    // Every request consumes an explicit kernel-validated task binding
    // installed by kernel_set_current_tid. Missing or stale ambient state must
    // not silently become main-thread authority.
    let has_task_binding = unsafe { &*PROCESS_TABLE.0.get() }.has_current_tid_binding(pid);
    let activation = if has_task_binding {
        activate_blocking_retry_for_current_task(syscall_nr, retry_token)
    } else {
        Err(Errno::ESRCH)
    };
    // Descriptor fence: before the kernel reads or writes the content of a
    // file it owns, every `MAP_SHARED` mapping of that file publishes, so the
    // descriptor operation observes (or lands after) stores already made
    // through a mapping. Runs before any `&mut Process` borrow, because the
    // mapping table reads other processes' memory. See
    // `runtime_core::memory::DescriptorFence`.
    let activation = activation.and_then(|()| fence_channel_storage(syscall_nr, args));
    let mut outcome = if let Err(error) = activation {
        ChannelDispatchOutcome::narrow(-(error as i32))
    } else if GUEST_IO {
        channel_guest_io(syscall_nr, args)
    } else {
        dispatch_channel_result(syscall_nr, args, scratch_region)
    };
    // A blocking transfer on a kernel pipe that would block parks here, after
    // the first attempt ran on the host-staged buffer (the hot path is
    // unchanged); see `park_blocked_transfer`.
    if has_task_binding
        && !GUEST_IO
        && retry_token == 0
        && outcome.channel_errno == Errno::EAGAIN as u32
        && matches!(
            syscall_nr,
            crate::wait_retry::SYS_READ
                | crate::wait_retry::SYS_WRITE
                | crate::wait_retry::SYS_SEND
                | crate::wait_retry::SYS_RECV
                | crate::wait_retry::SYS_SENDTO
                | crate::wait_retry::SYS_RECVFROM
        )
    {
        if let Some(result) = park_blocked_transfer(syscall_nr, args) {
            outcome = ChannelDispatchOutcome::narrow(result);
        }
    }
    // A kernel-owned park answers `ret = generation, errno = PARKED_ERRNO`
    // (see `wasm_posix_shared::wait_completion_wire`). Always consume the
    // cell so a generation can never leak into a later entry's result.
    let parked_generation = crate::wait_park::take_parked_result();
    // A non-blocking call's EAGAIN is its answer, not a park the host
    // retries (`wait_park::note_eagain_final`); consumed every entry, as
    // the park generation is.
    if crate::wait_park::take_eagain_final() && outcome.channel_errno == Errno::EAGAIN as u32 {
        outcome.channel_errno = wasm_posix_shared::wait_completion_wire::FINAL_EAGAIN_ERRNO;
    }
    if outcome.channel_errno == wasm_posix_shared::wait_completion_wire::PARKED_ERRNO {
        match parked_generation.and_then(|g| i64::try_from(g).ok()) {
            Some(generation) => outcome.channel_result = generation,
            None => outcome = ChannelDispatchOutcome::narrow(-(Errno::EIO as i32)),
        }
    }
    if crate::blocked_retry::result_needs_target(syscall_nr, outcome.channel_errno) {
        // connect(2) exposes EINPROGRESS/EALREADY while a host TCP handshake
        // is pending instead of leaking HostIO's internal EAGAIN sentinel.
        // Pin before returning to JavaScript anyway: the host may sleep and
        // retry a blocking socket, and close+reuse must not redirect it.
        if let Err(error) = retain_blocking_retry_target(syscall_nr, args) {
            outcome = ChannelDispatchOutcome::narrow(-(error as i32));
        }
    }
    finish_channel_dispatch(has_task_binding);
    outcome
}

/// Dispatch one already-owned widened-channel allocation.
///
/// `allocation_capacity` covers the header and the complete initialized data
/// area. The ordinary public export keeps its exact fixed-capacity ABI below;
/// the tokenized large-channel export can call this same implementation with a
/// larger Rust-owned allocation without weakening that public boundary.
fn handle_owned_channel_allocation<const GUEST_IO: bool>(
    offset: usize,
    allocation_capacity: usize,
    pid: u32,
    retry_token: i64,
    transport: ChannelTransport,
) -> i32 {
    use wasm_posix_shared::channel::*;

    // A partial successful transfer (or a privileged host mutation) can leave
    // a tail request behind. Only this attempt's EAGAIN may ask the host to
    // compact; otherwise an unrelated pipe/socket EAGAIN could inherit it.
    let _ = crate::rootfs::take_compaction_request();

    if offset == 0 || allocation_capacity < MIN_CHANNEL_SIZE {
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        return -(if offset == 0 {
            Errno::EFAULT
        } else {
            Errno::EINVAL
        } as i32);
    }
    let scratch_start = match offset.checked_add(DATA_OFFSET) {
        Some(start) => start,
        None => {
            unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
            return -(Errno::EFAULT as i32);
        }
    };
    let scratch_region =
        match ChannelScratchRegion::new(scratch_start, allocation_capacity - DATA_OFFSET) {
            Ok(region) => region,
            Err(error) => {
                unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
                return -(error as i32);
            }
        };

    // Read syscall number and args from kernel memory
    let base = offset;

    let header_syscall = {
        let mem = unsafe { core::slice::from_raw_parts(base as *const u8, DATA_OFFSET) };
        u32::from_le_bytes([
            mem[SYSCALL_OFFSET],
            mem[SYSCALL_OFFSET + 1],
            mem[SYSCALL_OFFSET + 2],
            mem[SYSCALL_OFFSET + 3],
        ])
    };

    // Record transport: decode the record kernel-side and reconstruct the
    // exact scratch layout + rewritten arg words the legacy host copy-in
    // produces. The raw transport never looks for a record.
    let prepared = match transport {
        ChannelTransport::Record => {
            Some(unsafe {
                crate::channel_scratch::prepare_record_transport(scratch_region, header_syscall)
            })
        }
        ChannelTransport::Raw => None,
    };
    // A record request dispatches against `prep.dispatch_region`, which is the
    // record (plus zeroed fixed select slots), not the whole allocation: the
    // host copied only the record, so the rest holds earlier requests' bytes.
    let (syscall_nr, args, record_copy_back, scratch_region): (
        u32,
        [i64; ARGS_COUNT],
        Option<crate::channel_scratch::ChannelRecordCopyBackPlan>,
        ChannelScratchRegion,
    ) = match prepared {
            Some(Ok(prep)) => (
                prep.syscall_nr,
                prep.args,
                Some(prep.copy_back),
                prep.dispatch_region,
            ),
            Some(Err(errno)) => {
                unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
                let out = unsafe {
                    let ptr = base as *mut u8;
                    core::slice::from_raw_parts_mut(ptr, DATA_OFFSET)
                };
                out[RETURN_OFFSET..RETURN_OFFSET + 8].copy_from_slice(&(-1i64).to_le_bytes());
                out[ERRNO_OFFSET..ERRNO_OFFSET + 4]
                    .copy_from_slice(&(errno as u32).to_le_bytes());
                return -(errno as i32);
            }
            None => {
                // Keep this immutable view scoped to header decoding. Dispatch
                // can mutate the same channel allocation through rewritten
                // pointer args.
                let mem = unsafe {
                    let ptr = base as *const u8;
                    core::slice::from_raw_parts(ptr, DATA_OFFSET)
                };
                let syscall_nr = header_syscall;

                // Read i64 args (each arg is 8 bytes in the widened channel
                // layout)
                let mut args = [0i64; ARGS_COUNT];
                for (i, arg) in args.iter_mut().enumerate() {
                    let off = ARGS_OFFSET + i * ARG_SIZE;
                    *arg = i64::from_le_bytes([
                        mem[off],
                        mem[off + 1],
                        mem[off + 2],
                        mem[off + 3],
                        mem[off + 4],
                        mem[off + 5],
                        mem[off + 6],
                        mem[off + 7],
                    ]);
                }
                (syscall_nr, args, None, scratch_region)
            }
        };

    // Pointer args in the channel reference kernel memory (JS copies data
    // into the data buffer at offset + DATA_OFFSET). Convert relative
    // data-buffer references: if an arg points to offset 0 of the data
    // buffer in the channel, it should be `base + DATA_OFFSET` in absolute
    // kernel memory terms. The JS layer sets pointer args as absolute
    // kernel-memory addresses, so we pass them through unchanged.

    let outcome = dispatch_request::<GUEST_IO>(pid, syscall_nr, &args, scratch_region, retry_token);

    // Write result back to channel
    let out = unsafe {
        let ptr = base as *mut u8;
        core::slice::from_raw_parts_mut(ptr, DATA_OFFSET)
    };

    out[RETURN_OFFSET..RETURN_OFFSET + 8].copy_from_slice(&outcome.channel_result.to_le_bytes());
    out[ERRNO_OFFSET..ERRNO_OFFSET + 4].copy_from_slice(&outcome.channel_errno.to_le_bytes());

    // Record-path outputs: mirror the host copy-out by moving each Out/InOut
    // result from the contiguous scratch layout back to the span's original
    // record offset. Read every result first, then write, so overlapping
    // scratch/record ranges cannot clobber a not-yet-copied source.
    if let Some(plan) = record_copy_back {
        unsafe { plan.apply(); }
    }

    outcome.export_result
}

/// Dispatches to the appropriate kernel function, then writes:
///   - return value (i64) at offset+56
///   - errno (i32) at offset+64
///
/// Returns the legacy i32 syscall mirror. The channel is authoritative for
/// results wider than i32.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_handle_channel(
    scratch_ptr: usize,
    capacity: u32,
    pid: u32,
    retry_token: i64,
) -> i32 {
    use wasm_posix_shared::channel::MIN_CHANNEL_SIZE;

    if capacity as usize != MIN_CHANNEL_SIZE {
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        return -(Errno::EINVAL as i32);
    }
    handle_owned_channel_allocation::<false>(
        scratch_ptr,
        capacity as usize,
        pid,
        retry_token,
        ChannelTransport::Raw,
    )
}

/// Dispatch large scalar I/O using the original guest address and length.
/// Only this private transport interprets these pointer slots as guest memory;
/// ordinary raw/record channels retain their existing scratch interpretation.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_handle_guest_io(scratch_ptr: usize, capacity: u32,
    pid: u32, retry_token: i64) -> i32 {
    if capacity as usize != wasm_posix_shared::channel::MIN_CHANNEL_SIZE {
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        return -(Errno::EINVAL as i32);
    }
    handle_owned_channel_allocation::<true>(scratch_ptr, capacity as usize, pid,
        retry_token, ChannelTransport::Raw)
}

fn guest_io_result(result: Result<syscalls::GuestIoOutcome, Errno>) -> ChannelDispatchOutcome {
    match result {
        Ok(syscalls::GuestIoOutcome::Complete(n)) => ChannelDispatchOutcome::narrow(n as i32),
        Ok(syscalls::GuestIoOutcome::EntropyPending(token)) => ChannelDispatchOutcome {
            channel_result: token,
            channel_errno: crate::entropy_read::ENTROPY_READ_PENDING as u32,
            export_result: crate::entropy_read::ENTROPY_READ_PENDING,
        },
        Err(error) => ChannelDispatchOutcome::narrow(-(error as i32)),
    }
}

fn channel_guest_io(syscall: u32, args: &[i64; 6]) -> ChannelDispatchOutcome {
    #[cfg(feature = "direct-entry")]
    if syscall == wasm_posix_shared::abi::extended_syscalls::SYS_EPOLL_PWAIT {
        return ChannelDispatchOutcome::narrow(direct_epoll_wait(args));
    }
    let (_gkl, tid, proc, locks) = unsafe { get_process_tid_and_advisory_locks() };
    let random = syscall == wasm_posix_shared::abi::extended_syscalls::SYS_GETRANDOM;
    // Normalize C unsigned values to the caller's width, independently of the
    // kernel's address model. Cross-memory imports prove the actual range.
    let unsigned = |value: i64| if proc.pointer_width == 4 { value as u32 as u64 } else { value as u64 };
    let address = unsigned(args[if random { 0 } else { 1 }]);
    let length = unsigned(args[if random { 1 } else { 2 }]);
    let mut host = WasmHostIO;
    let result = syscalls::sys_guest_io(proc, &mut host, locks, tid,
        syscall, args[0] as i32, address, length, args[3]);
    syscalls::drain_deferred_scm_rights_releases(locks, &mut host);
    let _ = deliver_pending_signals_for_tid_with_locks(proc, locks, &mut host, tid);
    guest_io_result(result)
}

/// Dispatch one request whose guest set `REQUEST_FLAG_OPAQUE_RECORD`.
///
/// Same channel layout and result contract as [`kernel_handle_channel`], but
/// the data region must hold a record for the syscall named in the header
/// (see [`ChannelTransport`]). A missing, malformed, or contradictory record
/// completes the calling syscall with `EINVAL` and dispatches nothing. A
/// record request never resumes a parked request, so it takes no retry token.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_handle_channel_record(
    scratch_ptr: usize,
    capacity: u32,
    pid: u32,
) -> i32 {
    use wasm_posix_shared::channel::MIN_CHANNEL_SIZE;

    if capacity as usize != MIN_CHANNEL_SIZE {
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        return -(Errno::EINVAL as i32);
    }
    handle_owned_channel_allocation::<false>(
        scratch_ptr,
        capacity as usize,
        pid,
        0,
        ChannelTransport::Record,
    )
}

/// Run one opaque request and prepare its signal handoff without leaving the
/// kernel. The host still owns channel publication and may retain an earlier
/// prepared signal by using the ordinary record export.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_handle_channel_record_complete(
    scratch_ptr: usize,
    capacity: u32,
    pid: u32,
    tid: u32,
    deliver: u32,
) -> i32 {
    use wasm_posix_shared::{channel, kernel_scratch_wire};
    use wasm_posix_shared::abi::RECORD_COMPLETION_EXIT;

    if capacity as usize != channel::MIN_CHANNEL_SIZE || deliver > 1 {
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        return -(Errno::EINVAL as i32);
    }
    if scratch_ptr == 0 || scratch_ptr.checked_add(capacity as usize).is_none() {
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        return -(Errno::EFAULT as i32);
    }
    let bind = kernel_set_current_tid(pid, tid);
    if bind < 0 {
        return bind;
    }
    // The ordinary export writes syscall failures to the response header and
    // consumes task binding, including when record validation fails.
    let syscall = unsafe { ((scratch_ptr + channel::SYSCALL_OFFSET) as *const u32).read_unaligned() };
    let capture = syscalls::stat_lease::begin(u32::from_le(syscall), deliver);
    kernel_handle_channel_record(scratch_ptr, capacity, pid);
    drop(capture);
    let exit = kernel_get_process_exit_signal(pid);
    if exit > 0 {
        return RECORD_COMPLETION_EXIT + exit;
    }
    if deliver == 0 {
        return 0;
    }
    kernel_dequeue_signal(
        pid,
        tid,
        (scratch_ptr + channel::SIG_BASE) as *mut u8,
        kernel_scratch_wire::SIGNAL_DELIVERY_BYTES,
    )
}

/// Convert a raw widened-channel pointer without first narrowing it through
/// `i32`.
///
/// WHY: the channel stores all arguments as signed `i64`, including pointer
/// bit patterns. A valid wasm64 pointer with bit 63 set therefore arrives as a
/// negative `i64`; interpreting the value as signed, or routing it through the
/// scalar `a1..a6` aliases below, would either reject it or discard its upper
/// 32 bits. Reinterpreting the bits as `u64` first preserves the pointer, while
/// the checked `usize` conversion rejects values that cannot fit the kernel
/// Wasm target (notably a wasm64 value presented to a wasm32 kernel).
fn checked_channel_pointer_bits(raw: i64, pointer_bits: u32) -> Result<u64, Errno> {
    channel_scalar::process_size_for_pointer_bits(raw as u64, pointer_bits).ok_or(Errno::EFAULT)
}

fn checked_channel_pointer(raw: i64) -> Result<usize, Errno> {
    let pointer = checked_channel_pointer_bits(raw, usize::BITS)?;
    usize::try_from(pointer).map_err(|_| Errno::EFAULT)
}

fn checked_channel_process_address(
    syscall_number: u32,
    args: &[i64; 6],
    index: usize,
) -> Result<usize, Errno> {
    checked_channel_pointer(channel_scalar::process_address_argument(
        syscall_number,
        args,
        index,
    ))
}

/// Zero-extend a scalar u32 count/length into the kernel target's `usize`.
///
/// Pointer fields must never use this helper.
fn channel_u32_scalar_usize(value: i32) -> usize {
    usize::try_from(value as u32).expect("all supported kernel targets represent u32")
}

fn checked_process_size_bits(raw: u64, pointer_bits: u32) -> Result<u64, Errno> {
    channel_scalar::process_size_for_pointer_bits(raw, pointer_bits).ok_or(Errno::EINVAL)
}

fn checked_channel_process_size(
    syscall_number: u32,
    args: &[i64; 6],
    index: usize,
) -> Result<usize, Errno> {
    // WHY: getBigInt64/setBigInt64 transports the physical 64 bits through a
    // signed i64. Reinterpret before the width check so a valid wasm64 size_t
    // with bit 63 set is not mistaken for a negative length.
    let raw = channel_scalar::process_size_argument(syscall_number, args, index);
    let value = checked_process_size_bits(raw, usize::BITS)?;
    usize::try_from(value).map_err(|_| Errno::EINVAL)
}

fn reportable_channel_transfer_count(requested: usize) -> usize {
    channel_scalar::reportable_transfer_count(requested as u64) as usize
}

fn dispatch_channel_lseek(args: &[i64; 6], scratch_region: ChannelScratchRegion) -> i64 {
    let pointer_width = match current_caller_pointer_width() {
        Ok(width) => width,
        Err(error) => return -(error as i64),
    };
    if let Err(error) =
        unsafe { validate_channel_scratch_arguments(5, args, scratch_region, pointer_width) }
    {
        return -(error as i64);
    }
    kernel_lseek(
        args[0] as i32,
        channel_scalar::split_i64_low_argument(5, args, 1),
        channel_scalar::split_i64_high_argument(5, args, 2),
        args[3] as u32,
    )
}

fn dispatch_channel_mmap(
    args: &[i64; 6],
    scratch_region: ChannelScratchRegion,
) -> Result<usize, Errno> {
    unsafe {
        validate_channel_scratch_arguments(46, args, scratch_region, current_caller_pointer_width()?)
    }?;
    let byte_offset = checked_mmap_byte_offset(channel_scalar::i64_argument(46, args, 5))?;
    let address = checked_channel_process_address(46, args, 0)?;
    let length = checked_channel_process_size(46, args, 1)?;
    let protection = args[2] as u32;
    let flags = args[3] as u32;
    let descriptor = args[4] as i32;
    {
        let _gkl = GklGuard::acquire();
        let source = {
            let processes = unsafe { &*PROCESS_TABLE.0.get() };
            let pid = processes.current_pid();
            let process = processes.get(pid).ok_or(Errno::ESRCH)?;
            if flags & wasm_posix_shared::mmap::MAP_SHARED != 0 && flags & wasm_posix_shared::mmap::MAP_ANONYMOUS == 0 {
                let entry = process.fd_table.get(descriptor)?;
                let description = process.ofd_table.get(entry.ofd_ref.0).ok_or(Errno::EBADF)?;
                if description.is_path_only() { return Err(Errno::EBADF); }
                if let Some(handle) = runtime_core::kernel_file_mapping::mapping_handle_for(description.file_type, description.host_handle) {
                    let access = description.status_flags() & wasm_posix_shared::flags::O_ACCMODE;
                    if access == wasm_posix_shared::flags::O_WRONLY || (protection & 2 != 0 && access != wasm_posix_shared::flags::O_RDWR) {
                        return Err(Errno::EACCES);
                    }
                    Some((pid, handle, access == wasm_posix_shared::flags::O_RDWR))
                } else {
                    None
                }
            } else { None }
        };
        if let Some((pid, handle, write_allowed)) = source {
            if let Some(key) = runtime_core::kernel_file_mapping::identity_key(handle) {
                let mappings = unsafe { crate::memory::global_shared_mapping_table() };
                let mut io = WasmSharedMappingIo::for_table(mappings);
                mappings.prepare_kernel_file_mapping(pid, descriptor, &key, handle, byte_offset as u64, length, protection & 2 != 0, write_allowed, &mut io)?;
            }
        }
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = syscalls::sys_mmap(
        proc, &mut host, address, length, protection, flags, descriptor, byte_offset,
    );
    if let Ok(mapped_address) = result {
        unsafe { crate::memory::global_shared_mapping_table() }
            .bind_kernel_file_mapping(proc.pid, mapped_address as u64).expect("mmap preparation changed before address binding");
    }
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    if result.is_err() {
        let mappings = unsafe { crate::memory::global_shared_mapping_table() };
        let mut io = WasmSharedMappingIo::for_table(mappings);
        mappings.cancel_kernel_file_mapping(&mut io);
    }
    result
}

fn dispatch_channel_mremap(
    args: &[i64; 6],
    scratch_region: ChannelScratchRegion,
) -> Result<usize, Errno> {
    unsafe {
        validate_channel_scratch_arguments(
            126,
            args,
            scratch_region,
            current_caller_pointer_width()?,
        )
    }?;
    let old_address = checked_channel_process_address(126, args, 0)?;
    let old_length = checked_channel_process_size(126, args, 1)?;
    let new_length = checked_channel_process_size(126, args, 2)?;
    let flags = args[3] as u32;
    // MREMAP_FIXED's destination is the fifth argument. The host validated
    // and canonicalized it to the caller's pointer width; without the flag
    // the slot carries no meaning and is ignored, as on Linux.
    let new_address = if flags & 2 != 0 {
        let bits = u32::from(current_caller_pointer_width()?) * 8;
        let raw = checked_channel_pointer_bits(args[4], bits)?;
        usize::try_from(raw).map_err(|_| Errno::EINVAL)?
    } else {
        0
    };
    {
        let _gkl = GklGuard::acquire();
        let pid = unsafe { &*PROCESS_TABLE.0.get() }.current_pid();
        let mappings = unsafe { crate::memory::global_shared_mapping_table() };
        let mut io = WasmSharedMappingIo::for_table(mappings);
        mappings.prepare_remap_mapping(pid, old_address as u64, new_length, &mut io)?;
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = syscalls::sys_mremap(
        proc, &mut host, old_address, old_length, new_length, flags, new_address,
    );
    if result.is_err() {
        unsafe { crate::memory::global_shared_mapping_table() }.cancel_remap_mapping();
    }
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

fn dispatch_channel_result(
    nr: u32,
    args: &[i64; 6],
    scratch_region: ChannelScratchRegion,
) -> ChannelDispatchOutcome {
    match (nr, channel_scalar::result_kind(nr)) {
        // Keep the continuation token in this read's typed result. No global
        // pending-marker scan or second process-table lookup is needed.
        (82, ChannelResultKind::I32) => {
            let width = match current_caller_pointer_width().and_then(|width| {
                unsafe { validate_channel_scratch_arguments(nr, args, scratch_region, width) }
                    .map(|_| width)
            }) {
                Ok(width) => width,
                Err(error) => return ChannelDispatchOutcome::narrow(-(error as i32)),
            };
            channel_vector_io(nr, args[0] as i32,
                channel_scalar::process_address_argument(nr, args, 1) as u64,
                crate::msghdr::caller_iovec_count(args[2] as i32), u32::from(width),
                syscalls::VectorIoKind::Read)
        }
        (_, ChannelResultKind::I32) => {
            ChannelDispatchOutcome::narrow(dispatch_channel_syscall(nr, args, scratch_region))
        }
        (5, ChannelResultKind::I64) => {
            ChannelDispatchOutcome::exact(dispatch_channel_lseek(args, scratch_region))
        }
        (66, ChannelResultKind::I64) => ChannelDispatchOutcome::exact(kernel_time()),
        (46, ChannelResultKind::ProcessAddress) => {
            ChannelDispatchOutcome::process_address(dispatch_channel_mmap(args, scratch_region))
        }
        (48, ChannelResultKind::ProcessAddress) => {
            let result = current_caller_pointer_width()
                .and_then(|pointer_width| unsafe {
                    validate_channel_scratch_arguments(48, args, scratch_region, pointer_width)
                })
                .and_then(|_| checked_channel_process_address(48, args, 0))
                .map(|address| kernel_brk(address));
            ChannelDispatchOutcome::process_address(result)
        }
        (126, ChannelResultKind::ProcessAddress) => {
            ChannelDispatchOutcome::process_address(dispatch_channel_mremap(args, scratch_region))
        }
        (_, kind) => {
            unreachable!("channel {kind:?} result lacks a dedicated dispatcher for syscall {nr}")
        }
    }
}

// WHY: these exports gained explicit capacities together. Keep their exact
// ABI-visible signatures compile-checked beside the channel dispatcher so a
// future pointer-only call or partial signature migration cannot compile.
const _: extern "C" fn(u32, *mut i32, u32) -> i32 = kernel_pipe2;
const _: extern "C" fn(u32, u32, u32, *mut i32, u32) -> i32 = kernel_socketpair;
const _: extern "C" fn(i32, u32, u32, *mut u8, u32, *mut u32, u32) -> i32 = kernel_getsockopt;
const _: extern "C" fn(*mut u8, u32, u32, i32) -> i32 = kernel_poll;
const _: extern "C" fn(i32, *mut u8, u32, *mut u8, u32, *mut u8, u32, i32) -> i32 = kernel_select;

/// Refuse syscall `nr`, which has no implementation, with `ENOSYS`, and record
/// the refusal in the kernel log (`/dev/kmsg`, `klogctl`) so the gap is
/// visible to whoever is assembling an image or porting software.
///
/// Only the dispatcher arms that have no implementation call this. An
/// implemented syscall that returns `ENOSYS` for an argument it rejects does
/// not, and neither do `execve`/`fork` below: the host answers those before
/// they reach the kernel, so the `ENOSYS` there is a guard and not a gap.
/// The log call is on this refusal path only, never on a path that succeeds.
fn refuse_unimplemented_syscall(nr: u32) -> i32 {
    let mut host = WasmHostIO;
    let pid = unsafe { &*PROCESS_TABLE.0.get() }.current_pid();
    crate::kmsg::klog_unimplemented_syscall(&mut host, pid, nr);
    -(Errno::ENOSYS as i32)
}

/// [`refuse_unimplemented_syscall`] for a number the dispatcher has no arm
/// for at all. A guest picks the number, so these share one rate-limit slot
/// instead of one apiece: a sweep of distinct numbers must not write enough
/// records to push the boot log out of the ring.
fn refuse_unknown_syscall(nr: u32) -> i32 {
    let mut host = WasmHostIO;
    let pid = unsafe { &*PROCESS_TABLE.0.get() }.current_pid();
    crate::kmsg::klog_unknown_syscall(&mut host, pid, nr);
    -(Errno::ENOSYS as i32)
}

/// Dispatch a syscall by number with raw musl arguments.
///
/// IMPORTANT: The args are in musl's raw format, NOT the kernel_* export format.
/// For path syscalls, musl passes null-terminated string pointers without
/// explicit lengths. This function computes bounded, terminated string
/// lengths because the JS layer has already copied the strings into kernel
/// memory.
///
/// Returns the raw kernel result (negative = -errno, non-negative = success value).
fn dispatch_channel_syscall(nr: u32, args: &[i64; 6], scratch_region: ChannelScratchRegion) -> i32 {
    // Read the caller's data model once. Every caller-native layout decision
    // below -- scratch sizing and the `caller_pointer_width!()` arms alike --
    // uses this one value, so no argument slot carries it.
    let caller_pointer_width = match current_caller_pointer_width() {
        Ok(width) => width,
        Err(error) => return -(error as i32),
    };
    let validated_scratch = match unsafe {
        validate_channel_scratch_arguments(nr, args, scratch_region, caller_pointer_width)
    } {
        Ok(validated) => validated,
        Err(error) => return -(error as i32),
    };

    // Scalar arguments retain the syscall ABI's existing i32 interpretation.
    // Pointer and process-size arguments must instead use the checked macros
    // below so wasm64 high bits are never lost through these scalar aliases.
    let a1 = args[0] as i32;
    let a2 = args[1] as i32;
    let a3 = args[2] as i32;
    let a4 = args[3] as i32;
    let a5 = args[4] as i32;
    let a6 = args[5] as i32;

    // Raw pointers below are process-space addresses or signal-handler values,
    // never kernel scratch. Scratch dereferences must use the validated
    // const/mut macros so allocation capacity remains part of their proof.
    macro_rules! process_address {
        ($index:literal) => {
            match checked_channel_process_address(nr, args, $index) {
                Ok(pointer) => pointer,
                Err(error) => return -(error as i32),
            }
        };
    }
    // A KERNEL-DEREFERENCED argument: a raw guest address the kernel passes
    // straight to the cross-memory primitives. It must NOT be narrowed to the
    // kernel's own `usize` the way `process_address!` does — the kernel never
    // dereferences it locally, so a wasm64 caller's address above 4 GiB is
    // perfectly valid even when the kernel itself is wasm32.
    macro_rules! guest_address {
        ($index:literal) => {
            channel_scalar::process_address_argument(nr, args, $index) as u64
        };
    }
    macro_rules! caller_pointer_width {
        () => {
            u32::from(caller_pointer_width)
        };
    }
    macro_rules! conditional_process_address {
        ($index:literal) => {
            match checked_channel_pointer(args[$index]) {
                Ok(pointer) => pointer,
                Err(error) => return -(error as i32),
            }
        };
    }
    macro_rules! process_size {
        ($index:literal) => {
            match checked_channel_process_size(nr, args, $index) {
                Ok(size) => size,
                Err(error) => return -(error as i32),
            }
        };
    }
    macro_rules! process_size_u32 {
        ($index:literal) => {
            match u32::try_from(process_size!($index)) {
                Ok(size) => size,
                Err(_) => return -(Errno::EINVAL as i32),
            }
        };
    }
    macro_rules! channel_const_ptr {
        ($index:literal, $pointee:ty) => {
            match validated_scratch.pointer($index) {
                Ok(pointer) => pointer as *const $pointee,
                Err(error) => return -(error as i32),
            }
        };
    }
    macro_rules! channel_mut_ptr {
        ($index:literal, $pointee:ty) => {
            match validated_scratch.pointer($index) {
                Ok(pointer) => pointer as *mut $pointee,
                Err(error) => return -(error as i32),
            }
        };
    }
    macro_rules! channel_const_slice {
        ($index:literal, $length:expr) => {{
            let pointer = match validated_scratch.pointer($index) {
                Ok(pointer) => pointer,
                Err(error) => return -(error as i32),
            };
            let length: usize = $length;
            if let Err(error) = scratch_region.checked_range(pointer, length) {
                return -(error as i32);
            }
            // The argument validator and this allocation-capacity check both
            // run before the private slice-based syscall adapter can observe
            // the bytes.
            if length == 0 {
                // WHY: Rust requires a non-null, aligned pointer even for an
                // empty raw slice. Keep that language invariant automatic for
                // every channel transfer instead of relying on each syscall
                // to remember its own zero-length special case.
                &[]
            } else {
                unsafe { slice::from_raw_parts(pointer as *const u8, length) }
            }
        }};
    }
    macro_rules! channel_mut_slice {
        ($index:literal, $length:expr) => {{
            let pointer = match validated_scratch.pointer($index) {
                Ok(pointer) => pointer,
                Err(error) => return -(error as i32),
            };
            let length: usize = $length;
            if let Err(error) = scratch_region.checked_range(pointer, length) {
                return -(error as i32);
            }
            // WHY: a Rust slice, rather than a bare exported pointer, carries
            // the exact live channel extent into the scalar I/O adapter.
            if length == 0 {
                // See channel_const_slice: an ignored zero-length pointer must
                // never be used to construct a raw Rust slice.
                &mut []
            } else {
                unsafe { slice::from_raw_parts_mut(pointer as *mut u8, length) }
            }
        }};
    }
    macro_rules! channel_cstr_len {
        ($pointer:expr) => {{
            let pointer = $pointer;
            match unsafe { checked_cstr_len(pointer, scratch_region) } {
                Ok(length) => length,
                Err(error) => return -(error as i32),
            }
        }};
    }

    // Syscall number constants (must match libc/glue/syscall_glue.c)
    match nr {
        // Process info (0-arg)
        28 => kernel_getpid(),         // SYS_GETPID
        29 => kernel_getppid(),        // SYS_GETPPID
        30 => kernel_getuid() as i32,  // SYS_GETUID
        31 => kernel_geteuid() as i32, // SYS_GETEUID
        32 => kernel_getgid() as i32,  // SYS_GETGID
        33 => kernel_getegid() as i32, // SYS_GETEGID
        89 => kernel_getpgrp() as i32, // SYS_GETPGRP
        92 => kernel_setsid() as i32,  // SYS_SETSID
        214 => {
            // SYS_GETPGID
            let _gkl = GklGuard::acquire();
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            let pid = a1 as u32;
            let effective_pid = if pid == 0 { table.current_pid() } else { pid };
            match table.get(effective_pid) {
                Some(target) => target.pgid as i32,
                None => -(Errno::ESRCH as i32),
            }
        }

        // File operations — musl: (path, flags, mode)
        1 => {
            // SYS_OPEN
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_open(p, len, a2 as u32, a3 as u32)
        }
        2 => {
            // SYS_CLOSE
            // Check if this is a mqueue descriptor
            let mq_table = unsafe { crate::mqueue::global_mqueue_table() };
            if mq_table.is_mqd(a1 as u32) {
                match mq_table.mq_close(a1 as u32) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            } else {
                kernel_close(a1)
            }
        }
        3 => channel_read(a1, channel_mut_slice!(1, process_size!(2))), // SYS_READ: (fd, buf, count)
        4 => channel_write(a1, channel_const_slice!(1, process_size!(2))), // SYS_WRITE: (fd, buf, count)
        119 => {
            // SYS__LLSEEK: (fd, off_hi, off_lo, result_ptr, whence)
            let result = kernel_lseek(
                a1,
                channel_scalar::split_i64_low_argument(119, args, 2),
                channel_scalar::split_i64_high_argument(119, args, 1),
                a5 as u32,
            );
            if result < 0 {
                result as i32
            } else {
                // Write 64-bit result to result_ptr
                let ptr = channel_mut_ptr!(3, u8);
                unsafe {
                    let bytes = result.to_le_bytes();
                    for i in 0..8 {
                        *ptr.add(i) = bytes[i];
                    }
                }
                0
            }
        }
        6 => {
            let stat_pointer = channel_mut_ptr!(1, u8);
            kernel_fstat(a1, stat_pointer)
        }
        64 => channel_pread(
            a1,
            channel_mut_slice!(1, process_size!(2)),
            channel_scalar::i64_argument(64, args, 3),
        ), // SYS_PREAD: (fd, buf, count, offset)
        65 => channel_pwrite(
            a1,
            channel_const_slice!(1, process_size!(2)),
            channel_scalar::i64_argument(65, args, 3),
        ), // SYS_PWRITE: (fd, buf, count, offset)

        // FD operations
        7 => kernel_dup(a1),                        // SYS_DUP
        8 => kernel_dup2(a1, a2),                   // SYS_DUP2
        77 => kernel_dup3(a1, a2, a3 as u32),       // SYS_DUP3
        9 => kernel_pipe(channel_mut_ptr!(0, i32)), // SYS_PIPE: (pipefd_ptr)
        78 => kernel_pipe2(
            a2 as u32,
            channel_mut_ptr!(0, i32),
            wasm_posix_shared::kernel_scratch_wire::FD_PAIR_BYTES,
        ), // SYS_PIPE2: (pipefd_ptr, flags) → kernel wants (flags, pipefd_ptr, capacity)
        10 => {
            // SYS_FCNTL: (fd, cmd, arg)
            match a2 as u32 {
                // Lock commands: arg is a pointer to struct flock
                // POSIX: 5=F_GETLK, 6=F_SETLK, 7=F_SETLKW; 12-14=64-bit variants
                // OFD:   36=F_OFD_GETLK, 37=F_OFD_SETLK, 38=F_OFD_SETLKW
                // The kernel owns a blocking lock request (see
                // `channel_fcntl_lock`); `arg` is the caller's own address.
                5 | 6 | 7 | 12 | 13 | 14 | 36 | 37 | 38 => {
                    {
                        // `arg` is the caller's own address (no host stages
                        // the flock any more). It travels as the caller's
                        // `long`, so a wasm32 address may arrive
                        // sign-extended; keep its low 32 bits, as
                        // `channel_futex` does for its pointer slots.
                        let raw = args[2] as u64;
                        let flock_addr = if caller_pointer_width!() == 4 {
                            raw as u32 as u64
                        } else {
                            raw
                        };
                        channel_fcntl_lock(a1, a2 as u32, flock_addr)
                    }
                }
                _ => kernel_fcntl(a1, a2 as u32, a3 as u32),
            }
        }
        121 => channel_flock(a1, a2 as u32), // SYS_FLOCK

        // Stat — musl: (path, stat_buf) / (path, stat_buf) / (dirfd, path, stat_buf, flags)
        11 => {
            // SYS_STAT
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            let stat_pointer = channel_mut_ptr!(1, u8);
            kernel_stat(p, len, stat_pointer)
        }
        12 => {
            // SYS_LSTAT
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            let stat_pointer = channel_mut_ptr!(1, u8);
            kernel_lstat(p, len, stat_pointer)
        }
        93 => {
            // SYS_FSTATAT: (dirfd, path, stat_buf, flags)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            let stat_pointer = channel_mut_ptr!(2, u8);
            kernel_fstatat(a1, p, len, stat_pointer, a4 as u32)
        }

        // Directory operations — musl passes null-terminated paths
        13 => {
            // SYS_MKDIR: (path, mode)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_mkdir(p, len, a2 as u32)
        }
        14 => {
            // SYS_RMDIR: (path)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_rmdir(p, len)
        }
        15 => {
            // SYS_UNLINK: (path)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_unlink(p, len)
        }
        16 => {
            // SYS_RENAME: (old_path, new_path)
            let old = channel_const_ptr!(0, u8);
            let new = channel_const_ptr!(1, u8);
            kernel_rename(old, channel_cstr_len!(old), new, channel_cstr_len!(new))
        }
        17 => {
            // SYS_LINK: (old_path, new_path)
            let old = channel_const_ptr!(0, u8);
            let new = channel_const_ptr!(1, u8);
            kernel_link(old, channel_cstr_len!(old), new, channel_cstr_len!(new))
        }
        18 => {
            // SYS_SYMLINK: (target, linkpath)
            let tgt = channel_const_ptr!(0, u8);
            let lnk = channel_const_ptr!(1, u8);
            kernel_symlink(tgt, channel_cstr_len!(tgt), lnk, channel_cstr_len!(lnk))
        }
        19 => {
            // SYS_READLINK: (path, buf, bufsiz)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_readlink(p, len, channel_mut_ptr!(1, u8), process_size_u32!(2))
        }
        20 => {
            // SYS_CHMOD: (path, mode)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_chmod(p, len, a2 as u32)
        }
        21 => {
            // SYS_CHOWN: (path, uid, gid)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_chown(p, len, a2 as u32, a3 as u32)
        }
        22 => {
            // SYS_ACCESS: (path, mode)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_access(p, len, a2 as u32)
        }
        23 => kernel_getcwd(channel_mut_ptr!(0, u8), process_size_u32!(1)), // SYS_GETCWD: (buf, size)
        24 => {
            // SYS_CHDIR: (path)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_chdir(p, len)
        }
        127 => kernel_fchdir(a1), // SYS_FCHDIR
        25 => {
            // SYS_OPENDIR: (path)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_opendir(p, len)
        }
        26 => kernel_readdir(
            a1,
            channel_mut_ptr!(1, u8),
            channel_mut_ptr!(2, u8),
            process_size_u32!(3),
        ), // SYS_READDIR
        27 => kernel_closedir(a1), // SYS_CLOSEDIR
        122 => kernel_getdents64(a1, channel_mut_ptr!(1, u8), process_size_u32!(2)), // SYS_GETDENTS64

        // Process control
        // Both RETURN once the exit is committed: a channel request is never
        // allowed to end in a trap. See `dispatch_channel_exit`.
        34 => dispatch_channel_exit(a1), // SYS_EXIT (thread exit)
        387 => dispatch_channel_exit(a1), // SYS_EXIT_GROUP (process exit)
        35 => kernel_kill(a1, a2 as u32), // SYS_KILL
        38 => kernel_raise(a1 as u32),    // SYS_RAISE

        // Signals
        36 => kernel_sigaction(
            a1 as u32,
            channel_const_ptr!(1, u8),
            channel_mut_ptr!(2, u8),
        ), // SYS_SIGACTION
        37 => {
            // SYS_SIGPROCMASK: (how, set_ptr, oldset_ptr, sigsetsize)
            // musl passes pointers to sigset_t (8 bytes). Read set from pointer,
            // call kernel, write old set to output pointer.
            // POSIX: if set is NULL, the signal mask is not changed (query only).
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            if args[1] != 0 {
                let ptr = channel_const_ptr!(1, u32);
                let (set_lo, set_hi) = unsafe { (*ptr, *ptr.add(1)) };
                let set = ((set_hi as u64) << 32) | (set_lo as u64);
                // Call sys_sigprocmask directly — kernel_sigprocmask returns
                // old mask as i64 which is negative when bit 63 (signal 64) is
                // set, causing the old `if result < 0` check to misfire.
                let old_mask = match syscalls::sys_sigprocmask(proc, a1 as u32, set) {
                    Ok(old) => old,
                    Err(e) => return -(e as i32),
                };
                proc.acknowledge_caught_handler_mask_restore_for(
                    syscalls::current_tid_for_process(proc),
                );
                if args[2] != 0 {
                    let ptr = channel_mut_ptr!(2, u8);
                    unsafe {
                        let bytes = old_mask.to_le_bytes();
                        for i in 0..8 {
                            *ptr.add(i) = bytes[i];
                        }
                    }
                }
                let mut host = WasmHostIO;
                deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
                0
            } else {
                // set is NULL: just read the current mask without modifying
                if args[2] != 0 {
                    let tid = syscalls::current_tid_for_process(proc);
                    let ptr = channel_mut_ptr!(2, u8);
                    unsafe {
                        let bytes = proc.blocked_for(tid).to_le_bytes();
                        for i in 0..8 {
                            *ptr.add(i) = bytes[i];
                        }
                    }
                }
                0
            }
        }
        73 => {
            let handler = match channel_scalar::exact_u32_argument(73, args, 1) {
                Some(handler) => handler,
                None => return -(Errno::EINVAL as i32),
            };
            kernel_signal(a1 as u32, handler)
        } // SYS_SIGNAL
        39 => kernel_alarm(a1 as u32), // SYS_ALARM
        110 => {
            // SYS_SIGSUSPEND: (mask_ptr, sigsetsize)
            let (mask_lo, mask_hi) = if args[0] != 0 {
                let ptr = channel_const_ptr!(0, u32);
                unsafe { (*ptr, *ptr.add(1)) }
            } else {
                (0u32, 0u32)
            };
            kernel_sigsuspend(mask_lo, mask_hi)
        }
        111 => kernel_pause(), // SYS_PAUSE
        206 => {
            // SYS_RT_SIGPENDING: (set_ptr, sigsetsize)
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            if args[0] != 0 {
                let ptr = channel_mut_ptr!(0, u8);
                unsafe {
                    let bytes = proc
                        .pending_for(syscalls::current_tid_for_process(proc))
                        .to_le_bytes();
                    for i in 0..8 {
                        *ptr.add(i) = bytes[i];
                    }
                }
            }
            0
        }
        // SYS_RT_SIGTIMEDWAIT: (set, info, timeout, sigsetsize). The kernel
        // owns the wait (see `channel_sigtimedwait`); all three pointers are
        // caller addresses, and `info` is written when the wait is decided.
        207 => channel_sigtimedwait(guest_address!(0), guest_address!(1), guest_address!(2)),

        // Time
        40 => kernel_clock_gettime(a1 as u32, channel_mut_ptr!(1, u8)), // SYS_CLOCK_GETTIME
        // Sleeps park in the kernel (see `channel_sleep`). Both timespecs
        // are guest addresses the kernel reads and, for `rem`, writes
        // through the cross-memory primitive when the decision is drained.
        41 => channel_sleep(|host, task| {
            syscalls::sys_nanosleep(host, task, guest_address!(0), guest_address!(1))
        }), // SYS_NANOSLEEP
        123 => kernel_clock_getres(a1 as u32, channel_mut_ptr!(1, u8)), // SYS_CLOCK_GETRES
        124 => channel_sleep(|host, task| {
            syscalls::sys_clock_nanosleep(
                host,
                task,
                a1 as u32,
                a2 as u32,
                guest_address!(2),
                guest_address!(3),
            )
        }), // SYS_CLOCK_NANOSLEEP
        125 => {
            // SYS_UTIMENSAT: (dirfd, path, times, flags)
            // path can be NULL (0) for futimens(fd, times) → utimensat(fd, NULL, times, 0)
            let (p, len) = if args[1] == 0 {
                (core::ptr::null(), 0u32)
            } else {
                let p = channel_const_ptr!(1, u8);
                (p, channel_cstr_len!(p))
            };
            kernel_utimensat(a1, p, len, channel_const_ptr!(2, u8), a4 as u32)
        }
        68 => channel_sleep(|host, task| syscalls::sys_usleep(host, task, a1 as u32)), // SYS_USLEEP

        // Memory
        47 => kernel_munmap(process_address!(0), process_size!(1)), // SYS_MUNMAP
        49 => kernel_mprotect(process_address!(0), process_size!(1), a3 as u32), // SYS_MPROTECT
        128 => kernel_madvise(process_address!(0), process_size!(1), a3 as u32), // SYS_MADVISE

        // Environment — musl: name/value are null-terminated strings
        42 => kernel_isatty(a1), // SYS_ISATTY
        43 => {
            // SYS_GETENV: (name, buf, buf_len)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_getenv(p, len, channel_mut_ptr!(1, u8), process_size_u32!(2))
        }
        44 => {
            // SYS_SETENV: (name, value, overwrite)
            let n = channel_const_ptr!(0, u8);
            let v = channel_const_ptr!(1, u8);
            kernel_setenv(n, channel_cstr_len!(n), v, channel_cstr_len!(v), a3 as u32)
        }
        45 => {
            // SYS_UNSETENV: (name)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_unsetenv(p, len)
        }
        74 => kernel_umask(a1 as u32) as i32, // SYS_UMASK
        75 => kernel_uname(channel_mut_ptr!(0, u8), 390), // SYS_UNAME (musl passes 1 arg; struct utsname = 6x65 = 390)
        76 => kernel_sysconf(a1) as i32,                  // SYS_SYSCONF
        // `kandelo.klog.v1` (klogctl(action, buf, len)), issued by the process
        // worker for a program that imports the extension. The buffer is
        // nullable: the size and clear actions pass none. Musl's own
        // SYS_SYSLOG (304) is not a base syscall and reaches the
        // unimplemented arm, which answers ENOSYS.
        wasm_posix_shared::extension_requests::KLOG_V1 => {
            kernel_syslog(a1 as i32, channel_mut_ptr!(1, u8), a3 as i32)
        }
        wasm_posix_shared::extension_requests::PSYNC_V1 => channel_psync(args),
        wasm_posix_shared::extension_requests::STACK_FAULT_V1 => {
            let (_gkl, proc, locks) = unsafe { get_process_and_advisory_locks() };
            let tid = syscalls::current_tid_for_process(proc);
            crate::signal::request_stack_fault(proc, locks, &mut WasmHostIO, tid, args[0] as u64, a2 == 1);
            0
        }
        // `kandelo.kgpu.v2` (`__kandelo_kgpu_v2(arg, size, op)`), issued by
        // the process worker on the calling thread's own channel. The kernel
        // stages `arg` through the request's InOut descriptor, sized by
        // `size`; see `channel_kgpu`. Request 604, v1's, is retired and
        // answers ENOSYS like any unassigned request.
        wasm_posix_shared::extension_requests::KGPU_V2 => {
            channel_kgpu(channel_mut_ptr!(0, u8), a2, a3)
        }
        // `kandelo.memgroup.v1` (`__kandelo_memgroup_v1(arg, size, op)`),
        // issued by the process worker on the calling thread's own channel.
        // The kernel stages `arg` through the request's InOut descriptor,
        // sized by `size`; see `channel_memgroup`.
        wasm_posix_shared::extension_requests::MEMGROUP_V1 => {
            channel_memgroup(channel_mut_ptr!(0, u8), a2, a3)
        }
        // Grouped `dlopen`: admit the translated variant read from `fd`
        // (`runtime_core::side_module_variant`), issued by the process worker.
        wasm_posix_shared::extension_requests::GROUPED_SIDE_MODULE_V1 => {
            kernel_admit_side_module_variant(a1 as i32, channel_const_ptr!(1, u8), channel_mut_ptr!(2, u8))
        }
        120 => kernel_getrandom(channel_mut_ptr!(0, u8), process_size_u32!(1), a3 as u32), // SYS_GETRANDOM
        109 => {
            // SYS_REALPATH: (path, buf, buf_len)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_realpath(p, len, channel_mut_ptr!(1, u8), process_size_u32!(2))
        }

        // Sockets
        50 => kernel_socket(a1 as u32, a2 as u32, a3 as u32), // SYS_SOCKET
        61 => kernel_socketpair(
            a1 as u32,
            a2 as u32,
            a3 as u32,
            channel_mut_ptr!(3, i32),
            wasm_posix_shared::kernel_scratch_wire::FD_PAIR_BYTES,
        ), // SYS_SOCKETPAIR
        51 => kernel_bind(
            a1,
            channel_const_ptr!(1, u8),
            channel_scalar::u32_argument(51, args, 2),
        ), // SYS_BIND
        52 => kernel_listen(a1, a2 as u32),                   // SYS_LISTEN
        53 => kernel_accept4(a1, channel_mut_ptr!(1, u8), channel_mut_ptr!(2, u8), 0), // SYS_ACCEPT
        384 => kernel_accept4(
            a1,
            channel_mut_ptr!(1, u8),
            channel_mut_ptr!(2, u8),
            a4 as u32,
        ), // SYS_ACCEPT4
        54 => kernel_connect(
            a1,
            channel_const_ptr!(1, u8),
            channel_scalar::u32_argument(54, args, 2),
        ), // SYS_CONNECT
        55 => kernel_send(
            a1,
            channel_const_ptr!(1, u8),
            process_size_u32!(2),
            a4 as u32,
        ), // SYS_SEND
        56 => kernel_recv(a1, channel_mut_ptr!(1, u8), process_size_u32!(2), a4 as u32), // SYS_RECV
        57 => kernel_shutdown(a1, a2 as u32),                 // SYS_SHUTDOWN
        58 => {
            let optval_pointer = channel_mut_ptr!(3, u8);
            let optlen_pointer = channel_mut_ptr!(4, u32);
            let optval_capacity = if optval_pointer.is_null() || optlen_pointer.is_null() {
                0
            } else {
                // The descriptor validator proved this exact four-byte slot
                // before the staged value is used as a destination capacity.
                unsafe { core::ptr::read_unaligned(optlen_pointer) }
            };
            kernel_getsockopt(
                a1,
                a2 as u32,
                a3 as u32,
                optval_pointer,
                optval_capacity,
                optlen_pointer,
                if optlen_pointer.is_null() {
                    0
                } else {
                    wasm_posix_shared::kernel_scratch_wire::SOCKLEN_BYTES
                },
            )
        } // SYS_GETSOCKOPT
        // WHY NOT `a6`: setsockopt takes five arguments, so the sixth channel
        // word is always the 0 musl pads with -- never a pointer width. Passing
        // it to the width-checked entry made EVERY setsockopt fail EINVAL at
        // the width guard, before any fd, level or optname was examined.
        59 => kernel_setsockopt_for_process_width(
            a1,
            a2 as u32,
            a3 as u32,
            channel_const_ptr!(3, u8),
            channel_scalar::u32_argument(59, args, 4),
            caller_pointer_width!(),
        ), // SYS_SETSOCKOPT
        114 => kernel_getsockname(a1, channel_mut_ptr!(1, u8), channel_mut_ptr!(2, u32)), // SYS_GETSOCKNAME
        115 => kernel_getpeername(a1, channel_mut_ptr!(1, u8), channel_mut_ptr!(2, u32)), // SYS_GETPEERNAME
        140 => {
            // SYS_GETADDRINFO: (name, result_buf)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_getaddrinfo(p, len, channel_mut_ptr!(1, u8))
        }
        // SYS_SENDMSG / SYS_RECVMSG: `msghdr` is a raw guest address. The
        // kernel walks the caller's header, iovec table and CMSG chain
        // itself, in the caller's data model, which the private sixth
        // channel slot names.
        137 => kernel_sendmsg(
            a1,
            guest_address!(1) as i64,
            a3 as u32,
            caller_pointer_width!(),
            0,
        ),
        138 => kernel_recvmsg(
            a1,
            guest_address!(1) as i64,
            a3 as u32,
            caller_pointer_width!(),
            0,
        ),
        62 => kernel_sendto(
            a1,
            channel_const_ptr!(1, u8),
            process_size_u32!(2),
            a4 as u32,
            channel_const_ptr!(4, u8),
            channel_scalar::u32_argument(62, args, 5),
        ), // SYS_SENDTO
        63 => kernel_recvfrom(
            a1,
            channel_mut_ptr!(1, u8),
            process_size_u32!(2),
            a4 as u32,
            channel_mut_ptr!(4, u8),
            channel_mut_ptr!(5, u32),
        ), // SYS_RECVFROM

        // Poll/select
        60 => {
            let count = process_size_u32!(1);
            let Some(capacity) =
                count.checked_mul(core::mem::size_of::<wasm_posix_shared::WasmPollFd>() as u32)
            else {
                return -(Errno::EOVERFLOW as i32);
            };
            kernel_poll(channel_mut_ptr!(0, u8), capacity, count, a3)
        } // SYS_POLL
        251 => kernel_ppoll(
            channel_mut_ptr!(0, u8),
            process_size_u32!(1),
            a3,
            a4 as u32,
            a5 as u32,
            a6 as u32,
        ), // SYS_PPOLL
        103 => {
            let read_pointer = channel_mut_ptr!(1, u8);
            let write_pointer = channel_mut_ptr!(2, u8);
            let except_pointer = channel_mut_ptr!(3, u8);
            let Ok(slot_bytes) = wasm_posix_shared::select::slot_bytes(args[0]) else {
                return -(Errno::EINVAL as i32);
            };
            let fd_set_capacity = |pointer: *mut u8| {
                if pointer.is_null() {
                    0
                } else {
                    slot_bytes as u32
                }
            };
            kernel_select(
                a1,
                read_pointer,
                fd_set_capacity(read_pointer),
                write_pointer,
                fd_set_capacity(write_pointer),
                except_pointer,
                fd_set_capacity(except_pointer),
                a5 as i32,
            )
        } // SYS_SELECT

        // Terminal
        70 => kernel_tcgetattr(
            a1,
            channel_mut_ptr!(1, u8),
            wasm_posix_shared::ioctl_contract::TERMIOS_SIZE,
        ), // SYS_TCGETATTR
        71 => kernel_tcsetattr(
            a1,
            a2 as u32,
            channel_const_ptr!(2, u8),
            wasm_posix_shared::ioctl_contract::TERMIOS_SIZE,
        ), // SYS_TCSETATTR
        72 => {
            let request = a2 as u32;
            let argument = match wasm_posix_shared::ioctl_contract::request_contract(request)
                .map(|contract| contract.arg_kind)
            {
                Some(wasm_posix_shared::ioctl_contract::IoctlArgKind::Pointer) => {
                    channel_mut_ptr!(2, u8)
                }
                // WHY: scalar ioctl values share the pointer slot. The
                // host normalizes them to their low i32 bits, and None or
                // unknown requests carry zero. Pointer validation here
                // would misclassify a negative scalar as an address.
                _ => channel_u32_scalar_usize(a3) as *mut u8,
            };
            // WHY NOT `a6`: ioctl takes three arguments, so the sixth
            // channel word is always 0, never a pointer width. Passing it to
            // the width-checked entry failed EVERY ioctl whose request is in
            // the contract table with EINVAL, before the fd was examined --
            // while requests absent from the table skipped the guard and
            // answered ENOTTY correctly, which is what made the failure look
            // interface-specific. `caller_pointer_width` is the process's own
            // recorded width and is already the authority this dispatch uses
            // for scratch sizing.
            kernel_ioctl(a1, request, argument, a4 as u32, caller_pointer_width!())
        } // SYS_IOCTL

        // File system
        79 => kernel_ftruncate(a1, channel_scalar::i64_argument(79, args, 1)), // SYS_FTRUNCATE: (fd, length)
        80 => kernel_fsync(a1),                                                // SYS_FSYNC
        85 => {
            // SYS_TRUNCATE: (path, length)
            let p = channel_const_ptr!(0, u8);
            let plen = channel_cstr_len!(p);
            kernel_truncate(p, plen, channel_scalar::i64_argument(85, args, 1))
        }
        86 => kernel_fdatasync(a1),                    // SYS_FDATASYNC
        87 => kernel_fchmod(a1, a2 as u32),            // SYS_FCHMOD
        88 => kernel_fchown(a1, a2 as u32, a3 as u32), // SYS_FCHOWN
        129 => {
            // SYS_STATFS64: (path, sizeof, statfs_buf)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            let output = channel_mut_ptr!(2, u8);
            kernel_statfs(p, len, output, i64::from(caller_pointer_width))
        }
        130 => {
            // SYS_FSTATFS64: (fd, sizeof, buf)
            let output = channel_mut_ptr!(2, u8);
            kernel_fstatfs(a1, output, i64::from(caller_pointer_width))
        }
        // SYS_WRITEV / SYS_READV: the `struct iovec` table is a raw guest
        // address. The kernel walks it in the caller's data model, taken from
        // the calling process's registered pointer width.
        81 => channel_writev(
            a1,
            guest_address!(1),
            crate::msghdr::caller_iovec_count(a3),
            caller_pointer_width!(),
        ),
        82 => channel_readv(
            a1,
            guest_address!(1),
            crate::msghdr::caller_iovec_count(a3),
            caller_pointer_width!(),
        ),
        295 => channel_preadv(
            295,
            a1,
            guest_address!(1),
            crate::msghdr::caller_iovec_count(a3),
            channel_scalar::split_i64_low_argument(295, args, 3),
            channel_scalar::split_i64_high_argument(295, args, 4),
            caller_pointer_width!(),
        ), // SYS_PREADV
        296 => channel_pwritev(
            296,
            a1,
            guest_address!(1),
            crate::msghdr::caller_iovec_count(a3),
            channel_scalar::split_i64_low_argument(296, args, 3),
            channel_scalar::split_i64_high_argument(296, args, 4),
            caller_pointer_width!(),
        ), // SYS_PWRITEV
        294 => kernel_sendfile_with_count(
            a1,
            a2,
            channel_mut_ptr!(2, u8),
            reportable_channel_transfer_count(process_size!(3)),
        ), // SYS_SENDFILE

        // *at variants — musl: (dirfd, path, ...) without explicit path_len
        69 => {
            // SYS_OPENAT: (dirfd, path, flags, mode)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_openat(a1, p, len, a3 as u32, a4 as u32)
        }
        94 => {
            // SYS_UNLINKAT: (dirfd, path, flags)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_unlinkat(a1, p, len, a3 as u32)
        }
        95 => {
            // SYS_MKDIRAT: (dirfd, path, mode)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_mkdirat(a1, p, len, a3 as u32)
        }
        96 => {
            // SYS_RENAMEAT: (olddirfd, oldpath, newdirfd, newpath)
            let old = channel_const_ptr!(1, u8);
            let new = channel_const_ptr!(3, u8);
            kernel_renameat(
                a1,
                old,
                channel_cstr_len!(old),
                a3,
                new,
                channel_cstr_len!(new),
            )
        }
        97 => {
            // SYS_FACCESSAT: (dirfd, path, mode, flags)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_faccessat(a1, p, len, a3 as u32, a4 as u32)
        }
        98 => {
            // SYS_FCHMODAT: (dirfd, path, mode, flags)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_fchmodat(a1, p, len, a3 as u32, a4 as u32)
        }
        99 => {
            // SYS_FCHOWNAT: (dirfd, path, uid, gid, flags)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_fchownat(a1, p, len, a3 as u32, a4 as u32, a5 as u32)
        }
        100 => {
            // SYS_LINKAT: (olddirfd, oldpath, newdirfd, newpath, flags)
            let old = channel_const_ptr!(1, u8);
            let new = channel_const_ptr!(3, u8);
            kernel_linkat(
                a1,
                old,
                channel_cstr_len!(old),
                a3,
                new,
                channel_cstr_len!(new),
                a5 as u32,
            )
        }
        101 => {
            // SYS_SYMLINKAT: (target, newdirfd, linkpath)
            let tgt = channel_const_ptr!(0, u8);
            let lnk = channel_const_ptr!(2, u8);
            kernel_symlinkat(tgt, channel_cstr_len!(tgt), a2, lnk, channel_cstr_len!(lnk))
        }
        102 => {
            // SYS_READLINKAT: (dirfd, path, buf, bufsiz)
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_readlinkat(a1, p, len, channel_mut_ptr!(2, u8), process_size_u32!(3))
        }

        // Resource limits
        83 => kernel_getrlimit(a1 as u32, channel_mut_ptr!(1, u8)), // SYS_GETRLIMIT
        84 => kernel_setrlimit(a1 as u32, channel_const_ptr!(1, u8)), // SYS_SETRLIMIT
        250 => {
            // SYS_PRLIMIT64: (pid, resource, new_rlim_ptr, old_rlim_ptr)
            // Get old limits first, then set new
            let mut ret = 0i32;
            if args[3] != 0 {
                ret = kernel_getrlimit(a2 as u32, channel_mut_ptr!(3, u8));
            }
            if ret >= 0 && args[2] != 0 {
                ret = kernel_setrlimit(a2 as u32, channel_const_ptr!(2, u8));
            }
            ret
        }

        // UID/GID
        90 => kernel_setpgid(a1 as u32, a2 as u32), // SYS_SETPGID
        91 => {
            // SYS_GETSID
            let _gkl = GklGuard::acquire();
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            let pid = a1 as u32;
            let effective_pid = if pid == 0 { table.current_pid() } else { pid };
            match table.get(effective_pid) {
                Some(target) => target.sid as i32,
                None => -(Errno::ESRCH as i32),
            }
        }
        104 => kernel_setuid(a1 as u32),  // SYS_SETUID
        105 => kernel_setgid(a1 as u32),  // SYS_SETGID
        106 => kernel_seteuid(a1 as u32), // SYS_SETEUID
        107 => kernel_setegid(a1 as u32), // SYS_SETEGID
        108 => kernel_getrusage(
            a1,
            channel_mut_ptr!(1, u8),
            wasm_posix_shared::WASM_RUSAGE_WIRE_SIZE,
        ), // SYS_GETRUSAGE (musl passes 2 args)
        131 => kernel_setresuid(a1 as u32, a2 as u32, a3 as u32), // SYS_SETRESUID
        132 => kernel_getresuid(
            channel_mut_ptr!(0, u32),
            channel_mut_ptr!(1, u32),
            channel_mut_ptr!(2, u32),
        ), // SYS_GETRESUID
        133 => kernel_setresgid(a1 as u32, a2 as u32, a3 as u32), // SYS_SETRESGID
        134 => kernel_getresgid(
            channel_mut_ptr!(0, u32),
            channel_mut_ptr!(1, u32),
            channel_mut_ptr!(2, u32),
        ), // SYS_GETRESGID
        135 => {
            let size = process_size_u32!(0);
            let (list_pointer, capacity) = if size == 0 {
                (core::ptr::null_mut(), 0)
            } else {
                // The host lends at most NGROUPS_MAX entries and forwards the
                // caller's count unchanged (see `descriptor_size`).
                match validated_scratch.len(1) {
                    Ok(capacity) => (channel_mut_ptr!(1, u32), capacity as u32),
                    Err(error) => return -(error as i32),
                }
            };
            getgroups_into(size, list_pointer, capacity)
        } // SYS_GETGROUPS
        136 => kernel_setgroups(process_size_u32!(0), channel_const_ptr!(1, u32)), // SYS_SETGROUPS

        // Wait. The kernel owns both (see `wait_child`): the output pointers
        // are caller addresses written when the wait is decided, which for a
        // parked caller is after any per-call staging is gone.
        139 => channel_wait_child(crate::wait_child::ChildWait::wait4(
            a1,
            guest_address!(1),
            a3 as u32,
            guest_address!(3),
        )), // SYS_WAIT4
        288 => channel_wait_child(crate::wait_child::ChildWait::waitid(
            a1 as u32,
            // `id_t` is a 32-bit unsigned type on both widths.
            i64::from(a2 as u32),
            args[3] as u32,
            guest_address!(2),
            guest_address!(4),
        )), // SYS_WAITID

        // Fork/exec/clone
        // Exec launch is a host-orchestrated exact-target transaction. Direct
        // channel dispatch has neither a retained object token nor authority
        // to replace a worker, so it must not revive pathname-only exec.
        211 | 386 => -(Errno::ENOSYS as i32), // SYS_EXECVE / SYS_EXECVEAT
        // The centralized host must intercept fork and ask ProcessTable to
        // allocate the child identity. A direct dispatch cannot create a
        // worker without bypassing that authority, so fail truthfully.
        212 | 213 => -(Errno::ENOSYS as i32), // SYS_FORK / SYS_VFORK
        // Likewise a thread needs a Worker: `kernel_thread_create`.
        201 => -(Errno::ENOSYS as i32), // SYS_CLONE

        // Futex
        // All three pointers are guest addresses the kernel reads through the
        // cross-memory primitive; none is borrowed as kernel memory. Slots 3
        // and 4 are raw bits because their meaning is per-command (slot 3 is
        // the REQUEUE count, not a pointer); `channel_futex` narrows them to
        // the caller's width.
        200 => channel_futex(
            guest_address!(0),
            a2 as u32,
            a3 as u32,
            args[3] as u64,
            args[4] as u64,
            a6 as u32,
        ), // SYS_FUTEX

        // Thread
        202 => kernel_gettid(),                             // SYS_GETTID
        203 => kernel_set_tid_address(process_address!(0)), // SYS_SET_TID_ADDRESS
        261 => kernel_set_robust_list(process_address!(0), process_size!(1)), // SYS_SET_ROBUST_LIST
        262 => kernel_get_robust_list(a1 as u32, process_address!(1), process_address!(2)), // SYS_GET_ROBUST_LIST

        // prctl
        223 => {
            let option = a1 as u32;
            let arg2 = if option == 15 || option == 16 {
                channel_mut_ptr!(1, u8) as usize
            } else {
                channel_u32_scalar_usize(a2)
            };
            kernel_prctl_from_channel(option, arg2, core::ptr::null_mut(), a4 as u32)
        } // SYS_PRCTL

        // pathconf
        112 => {
            // SYS_PATHCONF
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_pathconf(p, len as u32, a2, channel_mut_ptr!(2, i64))
        }
        113 => kernel_fpathconf(a1, a2, channel_mut_ptr!(2, i64)), // SYS_FPATHCONF

        215 => kernel_setreuid(a1 as u32, a2 as u32), // SYS_SETREUID
        216 => kernel_setregid(a1 as u32, a2 as u32), // SYS_SETREGID

        // Timer
        225 => {
            let new_pointer = channel_const_ptr!(1, u8);
            let old_pointer = channel_mut_ptr!(2, u8);
            kernel_setitimer(a1 as u32, new_pointer, old_pointer, i64::from(caller_pointer_width))
        }
        224 => {
            let current_pointer = channel_mut_ptr!(1, u8);
            kernel_getitimer(a1 as u32, current_pointer, i64::from(caller_pointer_width))
        }
        // clock_settime — always return EPERM (cannot set clock in Wasm sandbox)
        226 => -(Errno::EPERM as i32), // SYS_CLOCK_SETTIME
        // sched_yield — a legitimate no-op: POSIX only asks for 0 on success, and
        // each process thread is its own host Worker, so the host scheduler
        // already interleaves them. Audited as honest; see docs/posix-status.md.
        229 => 0, // SYS_SCHED_YIELD

        // statx — musl: (dirfd, path, flags, mask, statxbuf)
        260 => {
            let p = channel_const_ptr!(1, u8);
            let len = channel_cstr_len!(p);
            kernel_statx(a1, p, len, a3 as u32, a4 as u32, channel_mut_ptr!(4, u8))
        }

        // SysV IPC — handled by kernel IpcTable
        337 => {
            // SYS_MSGGET: (key, flags)
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            match ipc.msgget(a1, a2 as u32, pid, uid, gid) {
                Ok(id) => id,
                Err(e) => -(e as i32),
            }
        }
        338 => {
            // SYS_MSGRCV: (qid, msgp, msgsz, msgtyp, flags)
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let task = unsafe { &*PROCESS_TABLE.0.get() };
            let tid = task.current_tid();
            let active_pin = match task.get(pid).ok_or(Errno::ESRCH).and_then(|proc| {
                proc.blocked_retries.active_sysv_message(
                    tid,
                    crate::blocked_retry::BlockingRetryOperation::MsgReceive,
                )
            }) {
                Ok(pin) => pin,
                Err(error) => return -(error as i32),
            };
            let pointer_width = caller_pointer_width!();
            // A raw guest address: `struct msgbuf` opens with a caller-native
            // `long mtype`, so the kernel writes the reply into the caller's
            // memory itself rather than through a fixed-width scratch wire.
            let msgp = guest_address!(1);
            if msgp == 0 {
                return -(Errno::EFAULT as i32);
            }
            let msgsz = process_size_u32!(2);
            let max_output_mtype = if pointer_width == 4 {
                i32::MAX as i64
            } else {
                i64::MAX
            };
            // WHY: the channel scalar contract requires one exact decode per
            // consumed argument. Retry selection must not duplicate the
            // signed-i64 interpretation of msgtyp.
            let msgtyp = channel_scalar::i64_argument(338, args, 3);
            // `msgrcv` retains nothing across a retry: it has no caller input
            // to preserve, only a destination it writes on success.
            let receive = if let Some((pin, _no_retained_input)) = active_pin {
                ipc.msgrcv_pinned_with_mtype_max(
                    pin,
                    msgsz,
                    msgtyp,
                    max_output_mtype,
                    args[4] as u32,
                    pid,
                    uid,
                    gid,
                )
            } else {
                ipc.msgrcv_with_mtype_max(
                    a1,
                    msgsz,
                    msgtyp,
                    max_output_mtype,
                    args[4] as u32,
                    pid,
                    uid,
                    gid,
                )
            };
            match receive {
                // The message has already left the queue at this point, so a
                // failed copy-back loses it. `max_output_mtype` above is what
                // prevents that for the one case a wasm32 caller could hit:
                // an `mtype` that will not fit its `long` is refused BEFORE
                // the receive consumes anything. What remains here is a plain
                // unreadable-buffer EFAULT, which Linux reports the same way.
                Ok(result) => {
                    let mut host = WasmHostIO;
                    match crate::ipc_wire::write_sysv_msgbuf_to_guest(
                        &mut host,
                        pid as i32,
                        msgp,
                        result.mtype,
                        &result.data,
                        pointer_width,
                    ) {
                        Ok(()) => result.data.len() as i32,
                        Err(error) => -(error as i32),
                    }
                }
                Err(e) => -(e as i32),
            }
        }
        339 => {
            // SYS_MSGSND: (qid, msgp, msgsz, flags)
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let pointer_width = caller_pointer_width!();
            let msgp = guest_address!(1);
            if msgp == 0 {
                return -(Errno::EFAULT as i32);
            }
            let msgsz = process_size!(2);
            let task = unsafe { &mut *PROCESS_TABLE.0.get() };
            let tid = task.current_tid();
            let active = match task.get(pid).ok_or(Errno::ESRCH).and_then(|proc| {
                proc.blocked_retries
                    .active_sysv_message(tid, crate::blocked_retry::BlockingRetryOperation::MsgSend)
            }) {
                Ok(active) => active,
                Err(error) => return -(error as i32),
            };
            // WHY a retry must NOT re-read the caller's buffer: Linux's
            // `do_msgsnd` calls `load_msg()` before it enters the wait loop, so
            // a blocked `msgsnd` delivers the bytes the caller had at entry.
            // The kernel now reads `struct msgbuf` out of caller memory
            // directly, which would otherwise turn that into copy-at-success —
            // a peer thread rewriting the buffer while this one blocks would
            // change what eventually arrives on the queue.
            let send = match active {
                Some((pin, Some(pending))) => ipc.msgsnd_pinned(
                    pin,
                    pending.mtype,
                    &pending.data,
                    args[3] as u32,
                    pid,
                    uid,
                    gid,
                ),
                other => {
                    let mut host = WasmHostIO;
                    // Copy the caller's `struct msgbuf` once and parse the
                    // copy: the `mtype` prefix and the text must be the same
                    // snapshot, or a peer thread could change the type between
                    // the two reads.
                    let (mtype, data) = match crate::ipc_wire::read_sysv_msgbuf_from_guest(
                        &mut host,
                        pid as i32,
                        msgp,
                        msgsz,
                        pointer_width,
                    ) {
                        Ok(message) => message,
                        Err(error) => return -(error as i32),
                    };
                    let result = match other {
                        // A binding exists but carries no retained message.
                        // That happens only when the host's retry preflight
                        // created it, so this dispatch is the first to hold
                        // the bytes; sending this copy is still copy-at-entry.
                        // A binding that DOES carry one is handled by the
                        // outer arm and never reaches here.
                        Some((pin, _)) => ipc.msgsnd_pinned(
                            pin,
                            mtype,
                            &data,
                            args[3] as u32,
                            pid,
                            uid,
                            gid,
                        ),
                        None => ipc.msgsnd(a1, mtype, &data, args[3] as u32, pid, uid, gid),
                    };
                    if result == Err(Errno::EAGAIN) && (args[3] as u32 & 0o4000) == 0 {
                        // Bind before returning EAGAIN so the copy this
                        // dispatch made — not a later re-read — is what every
                        // retry sends. IPC_NOWAIT (04000) forbids a retry, so
                        // it needs no binding.
                        if let Some(proc) = task.get_mut(pid) {
                            if let Err(error) = syscalls::ensure_blocking_retry_sysv_message_binding(
                                proc,
                                tid,
                                339,
                                a1,
                                Some(crate::blocked_retry::PendingSysvMessage { mtype, data }),
                            ) { return -(error as i32); }
                        }
                    }
                    result
                }
            };
            match send {
                Ok(()) => 0,
                Err(e) => -(e as i32),
            }
        }
        340 => {
            // SYS_MSGCTL: (qid, cmd, buf_ptr)
            //
            // `buf_ptr` is a raw guest address. The argument's direction and
            // size both depend on `cmd`, so no static descriptor describes it
            // and the host stages nothing; the kernel reads and writes the
            // caller's `struct msqid_ds` itself, in the caller's data model.
            // That model is the calling process's registered pointer width,
            // because one kernel instance serves wasm32 and wasm64 processes.
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let cmd = a2 & !0x100; // strip IPC_64
            let buf_addr = guest_address!(2);
            let mut host = WasmHostIO;
            if cmd == 1 {
                let pointer_width = caller_pointer_width!();
                let fields = match crate::ipc_wire::read_msqid_ds_set_fields_from_guest(
                    &mut host,
                    pid as i32,
                    buf_addr,
                    pointer_width,
                ) {
                    Ok(fields) => fields,
                    Err(error) => return -(error as i32),
                };
                return match ipc.msgctl_set(
                    a1,
                    fields.uid,
                    fields.gid,
                    fields.mode,
                    fields.qbytes,
                    uid,
                ) {
                    Ok(()) => 0,
                    Err(error) => -(error as i32),
                };
            }
            match ipc.msgctl(a1, cmd, pid, uid, gid) {
                Ok(Some(info)) => {
                    let pointer_width = caller_pointer_width!();
                    match crate::ipc_wire::write_msqid_ds_to_guest(
                        &mut host,
                        pid as i32,
                        buf_addr,
                        &info,
                        pointer_width,
                    ) {
                        Ok(()) => 0,
                        Err(error) => -(error as i32),
                    }
                }
                Ok(None) => 0,
                Err(e) => -(e as i32),
            }
        }
        341 => {
            // SYS_SEMGET: (key, nsems, flags)
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            match ipc.semget(a1, a2 as u32, a3 as u32, pid, uid, gid) {
                Ok(id) => id,
                Err(e) => -(e as i32),
            }
        }
        342 => {
            // SYS_SEMOP: (semid, sops_ptr, nsops)
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let nsops = process_size!(2);
            let bytes_len = match nsops.checked_mul(6) {
                Some(length) => length,
                None => return -(Errno::EINVAL as i32),
            };
            let bytes = channel_const_slice!(1, bytes_len);
            let mut sops = match crate::IoBuffer::try_with_capacity(nsops) {
                Ok(sops) => sops,
                Err(error) => return -(error as i32),
            };
            for i in 0..nsops {
                let base = i * 6;
                let num = u16::from_le_bytes([bytes[base], bytes[base + 1]]);
                let op = i16::from_le_bytes([bytes[base + 2], bytes[base + 3]]);
                let flg = u16::from_le_bytes([bytes[base + 4], bytes[base + 5]]);
                sops.push(crate::ipc::SemOp { num, op, flg });
            }
            let task = unsafe { &*PROCESS_TABLE.0.get() };
            let tid = task.current_tid();
            let active_pin = match task
                .get(pid)
                .ok_or(Errno::ESRCH)
                .and_then(|proc| proc.blocked_retries.active_sysv_semaphore(tid))
            {
                Ok(pin) => pin,
                Err(error) => return -(error as i32),
            };
            let operation = if let Some(pin) = active_pin {
                ipc.semop_pinned(pin, &sops, pid, uid, gid)
            } else {
                ipc.semop(a1, &sops, pid, uid, gid)
            };
            match operation {
                Ok(()) => 0,
                Err(e) => -(e as i32),
            }
        }
        343 => {
            // SYS_SEMCTL: (semid, semnum, cmd, arg)
            //
            // `arg` is a `union semun`: an `int` for SETVAL, a
            // `struct semid_ds *` for IPC_STAT/IPC_SET, and an
            // `unsigned short *` array for GETALL/SETALL. The array's length
            // is the set's own `nsems` — the caller supplies no length at all
            // — which is exactly why no static size rule can describe this
            // argument, and why the kernel reads and writes it directly.
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let cmd = a3 & !0x100; // strip IPC_64
            let arg_addr = guest_address!(3);
            let mut host = WasmHostIO;
            // SETALL (17)
            if cmd == 17 {
                // WHY the byte count comes first: SETALL requires only write
                // permission. Discovering the length through IPC_STAT would
                // add a read-permission requirement POSIX does not impose, so
                // `semctl_array_bytes` applies SETALL's own check.
                let bytes = match ipc.semctl_array_bytes(a1, 17, uid, gid) {
                    Ok(bytes) => bytes,
                    Err(error) => return -(error as i32),
                };
                let values = match crate::guest_ptr::read_guest_bytes(
                    &mut host,
                    pid as i32,
                    arg_addr,
                    bytes,
                    bytes,
                ) {
                    Ok(values) => values,
                    Err(error) => return -(error as i32),
                };
                match ipc.semctl_set_all_bytes(a1, &values, uid, gid) {
                    Ok(()) => 0,
                    Err(error) => -(error as i32),
                }
            } else {
                match ipc.semctl(a1, a2, cmd, pid, a4, uid, gid) {
                    Ok(crate::ipc::SemCtlResult::Ok) => 0,
                    Ok(crate::ipc::SemCtlResult::Value(v)) => v,
                    Ok(crate::ipc::SemCtlResult::Stat(info)) => {
                        let pointer_width = caller_pointer_width!();
                        match crate::ipc_wire::write_semid_ds_to_guest(
                            &mut host,
                            pid as i32,
                            arg_addr,
                            &info,
                            pointer_width,
                        ) {
                            Ok(()) => 0,
                            Err(error) => -(error as i32),
                        }
                    }
                    Ok(crate::ipc::SemCtlResult::All(vals)) => {
                        match crate::ipc_wire::write_sem_values_to_guest(
                            &mut host,
                            pid as i32,
                            arg_addr,
                            &vals,
                        ) {
                            Ok(()) => 0,
                            Err(error) => -(error as i32),
                        }
                    }
                    Err(e) => -(e as i32),
                }
            }
        }
        344 => {
            // SYS_SHMGET: (key, size, flags)
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let size = match u32::try_from(process_size!(1)) {
                Ok(size) => size,
                Err(_) => return -(Errno::EINVAL as i32),
            };
            match ipc.shmget(a1, size, a3 as u32, pid, uid, gid) {
                Ok(id) => id,
                Err(e) => -(e as i32),
            }
        }
        // SYS_SHMAT (345): the host allocates and populates the guest range.
        345 => {
            // The current kernel implementation ignores the requested attach
            // address, but still validate the complete raw pointer so a future
            // implementation cannot inherit the old i32 truncation.
            let _shmaddr = conditional_process_address!(1);
            kernel_ipc_shmat(a1, a2, a3)
        }
        346 => {
            let shmaddr = conditional_process_address!(0);
            kernel_ipc_shmdt_addr(shmaddr)
        }
        347 => {
            // SYS_SHMCTL: (shmid, cmd, buf_ptr) — same shape as SYS_MSGCTL
            // above: a raw guest address whose direction and size follow `cmd`.
            let ipc = unsafe { crate::ipc::global_ipc_table() };
            let (pid, uid, gid) = current_pid_eids();
            let cmd = a2 & !0x100; // strip IPC_64
            let buf_addr = guest_address!(2);
            let mut host = WasmHostIO;
            if cmd == 1 {
                let pointer_width = caller_pointer_width!();
                let fields = match crate::ipc_wire::read_shmid_ds_set_fields_from_guest(
                    &mut host,
                    pid as i32,
                    buf_addr,
                    pointer_width,
                ) {
                    Ok(fields) => fields,
                    Err(error) => return -(error as i32),
                };
                return match ipc.shmctl_set(a1, fields.uid, fields.gid, fields.mode, uid) {
                    Ok(()) => 0,
                    Err(error) => -(error as i32),
                };
            }
            match ipc.shmctl(a1, cmd, pid, uid, gid) {
                Ok(Some(info)) => {
                    let pointer_width = caller_pointer_width!();
                    match crate::ipc_wire::write_shmid_ds_to_guest(
                        &mut host,
                        pid as i32,
                        buf_addr,
                        &info,
                        pointer_width,
                    ) {
                        Ok(()) => 0,
                        Err(error) => -(error as i32),
                    }
                }
                Ok(None) => 0,
                Err(e) => -(e as i32),
            }
        }

        // epoll
        239 => kernel_epoll_create1(a1 as u32), // SYS_EPOLL_CREATE1: (flags)
        378 => {
            if a1 <= 0 {
                -(Errno::EINVAL as i32)
            } else {
                kernel_epoll_create1(0)
            }
        } // SYS_EPOLL_CREATE: (size) — flags=0
        240 => {
            let event_ptr = channel_const_ptr!(3, u8);
            kernel_epoll_ctl(a1, a2, a3, event_ptr)
        }
        241 => channel_epoll_pwait(a1, args[1] as u64, a3, a4, args[4] as u64, args[5] as u64),
        379 => channel_epoll_pwait(a1, args[1] as u64, a3, a4, 0, 0),

        // eventfd
        242 => kernel_eventfd2(a1 as u32, a2 as u32), // SYS_EVENTFD2: (initval, flags)
        380 => kernel_eventfd2(a1 as u32, 0),         // SYS_EVENTFD: (initval) — no flags

        // timerfd
        243 => kernel_timerfd_create(a1 as u32, a2 as u32), // SYS_TIMERFD_CREATE: (clockid, flags)
        244 => kernel_timerfd_settime(
            a1,
            a2 as u32,
            channel_const_ptr!(2, u8),
            channel_mut_ptr!(3, u8),
        ), // SYS_TIMERFD_SETTIME
        245 => kernel_timerfd_gettime(a1, channel_mut_ptr!(1, u8)), // SYS_TIMERFD_GETTIME

        // signalfd
        246 => kernel_signalfd4(a1, channel_const_ptr!(1, u8), process_size!(2), a4 as u32), // SYS_SIGNALFD4: (fd, mask_ptr, sigsetsize, flags)
        377 => kernel_signalfd4(a1, channel_const_ptr!(1, u8), process_size!(2), 0), // SYS_SIGNALFD: (fd, mask_ptr, sigsetsize)

        // tkill — directed (per-thread) signal delivery. (wasm32 musl
        // uses __NR_tkill for pthread_kill too; __NR_tgkill isn't wired up.)
        204 => kernel_tkill(a1 as u32, a2 as u32), // SYS_TKILL (tid, sig)

        // SYS_RT_SIGQUEUEINFO: send signal with si_value (sigqueue).
        // The complete siginfo_t is staged by a generated process-layout
        // descriptor because LP64 alignment moves the common fields.
        205 => {
            let model = match crate::process_wire::ProcessDataModel::from_width(i64::from(caller_pointer_width)) {
                Ok(model) => model,
                Err(error) => return -(error as i32),
            };
            let info_pointer = channel_const_ptr!(2, u8);
            if info_pointer.is_null() {
                return -(Errno::EFAULT as i32);
            }
            let info_bytes = unsafe { slice::from_raw_parts(info_pointer, model.siginfo_size()) };
            let info = match crate::process_wire::read_rt_sigqueueinfo(info_bytes, model) {
                Ok(info) => info,
                Err(error) => return -(error as i32),
            };
            // WHY: si_pid/si_uid are parsed to keep the native layout honest,
            // but caller-provided credentials are never authority. The signal
            // path derives sender identity from the current kernel process.
            kernel_kill_with_metadata(a1, a2 as u32, info.value_bits, -1)
        }

        // SYS_RT_SIGRETURN: a caught handler's frame ended. It leaves the
        // frame's alternate stack. A nonzero first argument is a program
        // following kandelo.syscall-submit.v2, for which the kernel also
        // restores the handler's mask and decides SA_RESTART
        // (program_extensions::syscall_submit_v2). Zero is version 1's
        // rt_sigreturn, after which libc restores the mask itself.
        208 => {
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            let tid = syscalls::current_tid_for_process(proc);
            use wasm_posix_shared::program_extensions::syscall_submit_v2 as submit;
            if a1 as u32 == submit::SIGRETURN_V1 {
                proc.return_from_caught_handler_for(tid);
                return 0;
            }
            let ending = match a1 as u32 {
                submit::SIGRETURN_RETURNED => runtime_core::signal::HandlerEnding::Returned(None),
                submit::SIGRETURN_ABANDONED => runtime_core::signal::HandlerEnding::Abandoned,
                submit::SIGRETURN_INTERRUPTED => runtime_core::signal::HandlerEnding::Returned(Some(
                    runtime_core::syscall_restart::InterruptedCall {
                        nr: args[1] as u32,
                        a1: args[2],
                        a2: args[3],
                        a4_nonzero: args[4] != 0,
                    },
                )),
                _ => return -(Errno::EINVAL as i32),
            };
            let restart = proc.end_caught_handler_for(tid, ending);
            // The restored mask can unblock a pending signal whose default
            // action applies now; a caught one is delivered on this return.
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            if restart { submit::SIGRETURN_RESTART as i32 } else { 0 }
        }

        // SYS_SIGALTSTACK: store/retrieve alternate stack state
        209 => {
            let stack_pointer = channel_const_ptr!(0, u8);
            let old_stack_pointer = channel_mut_ptr!(1, u8);
            kernel_sigaltstack(stack_pointer, old_stack_pointer, i64::from(caller_pointer_width))
        }

        // SYS_SCHED_GET_PRIORITY_MAX: POSIX requires at least 32 levels for SCHED_RR/SCHED_FIFO
        234 => match a1 {
            0 => 0, // SCHED_OTHER has one static priority.
            1 | 2 => 32,
            _ => -(Errno::EINVAL as i32),
        },
        // SYS_SCHED_GET_PRIORITY_MIN
        235 => match a1 {
            0 => 0,
            1 | 2 => 1,
            _ => -(Errno::EINVAL as i32),
        },

        // Scheduler parameters use the complete native 48-byte structure.
        230 => {
            let param_pointer = channel_mut_ptr!(1, u8);
            kernel_sched_getparam(a1, param_pointer)
        }
        231 => {
            let param_pointer = channel_const_ptr!(1, u8);
            kernel_sched_setparam(a1, param_pointer)
        }
        // SYS_SCHED_GETSCHEDULER: always SCHED_OTHER (0) for valid PIDs
        232 => kernel_sched_validate_pid(a1),
        233 => {
            let param_pointer = channel_const_ptr!(2, u8);
            kernel_sched_setscheduler(a1, a2, param_pointer)
        }

        // SYS_SCHED_RR_GET_INTERVAL: (pid, timespec_ptr)
        236 => {
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            let pid = a1 as u32;
            if pid != 0 && pid != proc.pid {
                -(Errno::ESRCH as i32)
            } else if args[1] == 0 {
                -(Errno::EFAULT as i32)
            } else {
                // Write a reasonable RR interval: 100ms
                let p = channel_mut_ptr!(1, u8);
                let sec: i64 = 0;
                let nsec: i64 = 100_000_000; // 100ms
                unsafe {
                    let sec_bytes = sec.to_le_bytes();
                    let nsec_bytes = nsec.to_le_bytes();
                    for i in 0..8 {
                        *p.add(i) = sec_bytes[i];
                    }
                    for i in 0..8 {
                        *p.add(8 + i) = nsec_bytes[i];
                    }
                }
                0
            }
        }

        // mlock/munlock: no-op in Wasm (all memory is "locked")
        // Return ENOMEM for addresses beyond Wasm memory bounds
        279 | 280 => {
            // mlock, mlock2: (addr, len, ...)
            let addr = process_address!(0);
            let len = process_size!(1);
            if addr
                .checked_add(len)
                .map_or(true, |end| end > 1_073_741_824)
            {
                -(Errno::ENOMEM as i32)
            } else {
                0
            }
        }
        281 => {
            // munlock: (addr, len)
            let addr = process_address!(0);
            let len = process_size!(1);
            if addr
                .checked_add(len)
                .map_or(true, |end| end > 1_073_741_824)
            {
                -(Errno::ENOMEM as i32)
            } else {
                0
            }
        }
        282 | 283 => 0, // mlockall, munlockall: success
        // SYS_GETPRIORITY
        285 => {
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            match syscalls::sys_getpriority(proc, a1, a2 as u32) {
                Ok(v) => v,
                Err(e) => -(e as i32),
            }
        }
        286 => {
            // SYS_SETPRIORITY
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            match syscalls::sys_setpriority(proc, a1, a2 as u32, a3) {
                Ok(()) => 0,
                Err(e) => -(e as i32),
            }
        }

        252 => {
            // SYS_PSELECT6_TIME64: (nfds, readfds, writefds, exceptfds, timeout_ms, mask_ptr)
            // Args pre-decoded by host: timeout → ms, mask stored at mask_ptr (8 bytes: lo+hi)
            let mask_ptr = channel_const_ptr!(5, u8);
            let (has_mask, mask_lo, mask_hi) = if mask_ptr.is_null() {
                (0u32, 0u32, 0u32)
            } else {
                let mb = unsafe { core::slice::from_raw_parts(mask_ptr, 8) };
                (
                    1u32,
                    u32::from_le_bytes([mb[0], mb[1], mb[2], mb[3]]),
                    u32::from_le_bytes([mb[4], mb[5], mb[6], mb[7]]),
                )
            };
            kernel_pselect6(
                a1,
                channel_mut_ptr!(1, u8),
                channel_mut_ptr!(2, u8),
                channel_mut_ptr!(3, u8),
                a5,
                has_mask,
                mask_lo,
                mask_hi,
            )
        }
        299 => {
            // SYS_LCHOWN: (path, uid, gid)
            let p = channel_const_ptr!(0, u8);
            let len = channel_cstr_len!(p);
            kernel_lchown(p, len, a2 as u32, a3 as u32)
        }
        // posix_fadvise advice "may be ignored entirely" (POSIX), so succeeding
        // without acting on it is the correct implementation, not a stub.
        // Audited as honest; see docs/posix-status.md.
        307 => 0, // SYS_FADVISE64: advice is permitted to be ignored

        // POSIX timers
        326 => kernel_timer_create(
            a1 as u32,
            channel_const_ptr!(1, u8),
            channel_mut_ptr!(2, i32),
            i64::from(caller_pointer_width),
        ), // SYS_TIMER_CREATE
        327 => kernel_timer_settime(a1, a2, channel_const_ptr!(2, u8), channel_mut_ptr!(3, u8)), // SYS_TIMER_SETTIME
        328 => kernel_timer_gettime(a1, channel_mut_ptr!(1, u8)), // SYS_TIMER_GETTIME
        329 => kernel_timer_getoverrun(a1 as i32),                // SYS_TIMER_GETOVERRUN
        330 => kernel_timer_delete(a1 as i32),                    // SYS_TIMER_DELETE

        269 => {
            // SYS_SYSINFO
            let model = match crate::process_wire::ProcessDataModel::from_width(i64::from(caller_pointer_width)) {
                Ok(model) => model,
                Err(error) => return -(error as i32),
            };
            let output_pointer = channel_mut_ptr!(0, u8);
            if output_pointer.is_null() {
                return -(Errno::EFAULT as i32);
            }
            let mut host = WasmHostIO;
            let uptime_seconds = crate::kmsg::machine_uptime_nsec(&mut host).unwrap_or(0) / 1_000_000_000;
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            // Linux counts tasks: each process's main thread and its others.
            let tasks = table.iter().map(|process| 1 + process.threads.len()).sum();
            let info = match syscalls::sys_sysinfo(uptime_seconds, tasks) {
                Ok(info) => info,
                Err(error) => return -(error as i32),
            };
            let mut encoded = alloc::vec![0; model.sysinfo_size()];
            if let Err(error) = crate::process_wire::write_sysinfo(&mut encoded, &info, model) {
                return -(error as i32);
            }
            // WHY: the host allocated and checked exactly this caller-native
            // record. A fixed wasm32 length would truncate wasm64 sysinfo and
            // leave its tail as stale scratch bytes. Serializing first also
            // prevents a narrowing error from publishing a partial record.
            let output =
                unsafe { core::slice::from_raw_parts_mut(output_pointer, model.sysinfo_size()) };
            output.copy_from_slice(&encoded);
            0
        }

        256 => {
            // SYS_MEMFD_CREATE: (name, flags)
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            let name_ptr = channel_const_ptr!(0, u8);
            let name_len = channel_cstr_len!(name_ptr) as usize;
            let name = if name_ptr.is_null() || name_len == 0 {
                &[]
            } else {
                unsafe { slice::from_raw_parts(name_ptr, name_len) }
            };
            match syscalls::sys_memfd_create(proc, name, a2 as u32) {
                Ok(fd) => fd,
                Err(e) => -(e as i32),
            }
        }
        290 => {
            // SYS_COPY_FILE_RANGE: (fd_in, off_in*, fd_out, off_out*, len, flags)
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            let mut host = WasmHostIO;
            let off_in_ptr = channel_mut_ptr!(1, u8);
            let off_out_ptr = channel_mut_ptr!(3, u8);
            let off_in = if off_in_ptr.is_null() {
                None
            } else {
                let bytes = unsafe { slice::from_raw_parts(off_in_ptr, 8) };
                Some(i64::from_le_bytes(bytes.try_into().unwrap()))
            };
            let off_out = if off_out_ptr.is_null() {
                None
            } else {
                let bytes = unsafe { slice::from_raw_parts(off_out_ptr, 8) };
                Some(i64::from_le_bytes(bytes.try_into().unwrap()))
            };
            let result = match syscalls::sys_copy_file_range(
                proc,
                &mut host,
                a1,
                off_in,
                a3,
                off_out,
                reportable_channel_transfer_count(process_size!(4)),
            ) {
                Ok(n) => {
                    let advanced_offsets = off_in
                        .map(|offset| syscalls::checked_offset_advance(offset, n))
                        .transpose()
                        .and_then(|advanced_in| {
                            off_out
                                .map(|offset| syscalls::checked_offset_advance(offset, n))
                                .transpose()
                                .map(|advanced_out| (advanced_in, advanced_out))
                        });
                    match advanced_offsets {
                        Ok((advanced_in, advanced_out)) => {
                            // Compute both values before publishing either so
                            // an overflow cannot leave the caller's pair only
                            // partially updated.
                            if let Some(new_off) = advanced_in {
                                let buf = unsafe { slice::from_raw_parts_mut(off_in_ptr, 8) };
                                buf.copy_from_slice(&new_off.to_le_bytes());
                            }
                            if let Some(new_off) = advanced_out {
                                let buf = unsafe { slice::from_raw_parts_mut(off_out_ptr, 8) };
                                buf.copy_from_slice(&new_off.to_le_bytes());
                            }
                            n as i32
                        }
                        Err(error) => -(error as i32),
                    }
                }
                Err(e) => -(e as i32),
            };
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            result
        }

        291 => {
            // SYS_SPLICE: (fd_in, off_in*, fd_out, off_out*, len, flags)
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            let mut host = WasmHostIO;
            let off_in_ptr = channel_mut_ptr!(1, u8);
            let off_out_ptr = channel_mut_ptr!(3, u8);
            let off_in = if off_in_ptr.is_null() {
                None
            } else {
                let bytes = unsafe { slice::from_raw_parts(off_in_ptr, 8) };
                Some(i64::from_le_bytes(bytes.try_into().unwrap()))
            };
            let off_out = if off_out_ptr.is_null() {
                None
            } else {
                let bytes = unsafe { slice::from_raw_parts(off_out_ptr, 8) };
                Some(i64::from_le_bytes(bytes.try_into().unwrap()))
            };
            let result = match syscalls::sys_splice(
                proc,
                &mut host,
                a1,
                off_in,
                a3,
                off_out,
                reportable_channel_transfer_count(process_size!(4)),
                a6 as u32,
            ) {
                Ok(n) => {
                    let advanced_offsets = off_in
                        .map(|offset| syscalls::checked_offset_advance(offset, n))
                        .transpose()
                        .and_then(|advanced_in| {
                            off_out
                                .map(|offset| syscalls::checked_offset_advance(offset, n))
                                .transpose()
                                .map(|advanced_out| (advanced_in, advanced_out))
                        });
                    match advanced_offsets {
                        Ok((advanced_in, advanced_out)) => {
                            if let Some(new_off) = advanced_in {
                                let buf = unsafe { slice::from_raw_parts_mut(off_in_ptr, 8) };
                                buf.copy_from_slice(&new_off.to_le_bytes());
                            }
                            if let Some(new_off) = advanced_out {
                                let buf = unsafe { slice::from_raw_parts_mut(off_out_ptr, 8) };
                                buf.copy_from_slice(&new_off.to_le_bytes());
                            }
                            n as i32
                        }
                        Err(error) => -(error as i32),
                    }
                }
                Err(e) => -(e as i32),
            };
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            result
        }
        293 => {
            let _count = process_size!(2);
            0
        } // SYS_READAHEAD: advisory, always succeed
        // SYS_PREADV2 / SYS_PWRITEV2: Linux extensions whose sixth argument is
        // `flags`. It reaches the kernel intact now that the caller's pointer
        // width is registered per process instead of occupying this slot.
        //
        // `RWF_NOWAIT` is implemented: it suppresses the blocking retry a
        // would-block transfer parks on. Every other RWF_* bit names behaviour
        // this kernel does not provide, so it is refused rather than ignored.
        297 => {
            if let Err(error) = checked_rwf_flags(297, args) {
                return -(error as i32);
            }
            channel_preadv(
                297,
                a1,
                guest_address!(1),
                crate::msghdr::caller_iovec_count(a3),
                channel_scalar::split_i64_low_argument(297, args, 3),
                channel_scalar::split_i64_high_argument(297, args, 4),
                caller_pointer_width!(),
            )
        }
        298 => {
            if let Err(error) = checked_rwf_flags(298, args) {
                return -(error as i32);
            }
            channel_pwritev(
                298,
                a1,
                guest_address!(1),
                crate::msghdr::caller_iovec_count(a3),
                channel_scalar::split_i64_low_argument(298, args, 3),
                channel_scalar::split_i64_high_argument(298, args, 4),
                caller_pointer_width!(),
            )
        }

        // -- Scheduling stubs (single-CPU Wasm) --
        237 => {
            let _cpusetsize = channel_scalar::u32_argument(237, args, 1);
            0
        } // SYS_SCHED_SETAFFINITY: no-op (single CPU)
        238 => kernel_sched_getaffinity(
            a1,
            channel_scalar::u32_argument(238, args, 1),
            channel_mut_ptr!(2, u8),
        ),

        // -- Memory/sync stubs --
        // membarrier: QUERY reports an empty command mask and every barrier
        // command is EINVAL. Threads are real Workers over one shared memory, so
        // the old "single-threaded" no-op was false, and answering 0 also hid the
        // failure musl's signal-based fallback keys on. See sys_membarrier and
        // docs/posix-status.md.
        257 => match syscalls::sys_membarrier(a1 as i32, a2 as i32) {
            Ok(mask) => mask,
            Err(e) => -(e as i32),
        }, // SYS_MEMBARRIER
        273 => match sync_rootfs_mappings_and_persistence() {
            Ok(()) => 0,
            Err(error) => -(error as i32),
        },
        274 => {
            let targets_rootfs = {
                let (_gkl, proc) = unsafe { get_process() };
                syscalls::syncfs_targets_rootfs(proc, a1)
            };
            let result = match targets_rootfs {
                Ok(true) => sync_rootfs_mappings_and_persistence(),
                Ok(false) => Ok(()),
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => 0,
                Err(error) => -(error as i32),
            }
        }
        278 => {
            let address = process_address!(0);
            let length = process_size!(1);
            // The host publishes and persists the range after this returns.
            // A writeback of a kernel-owned mapped file that failed since
            // these mappings last reported one is answered here, once, as
            // Linux's msync reports its file's writeback error.
            let table = unsafe { crate::memory::global_shared_mapping_table() };
            let pid = crate::process_table::current_pid();
            if table.take_writeback_error(pid, address as u64, length as u64) {
                -(Errno::EIO as i32)
            } else {
                0
            }
        } // SYS_MSYNC

        // -- Process stubs --
        // personality(2) is Linux-only and absent from POSIX. Kandelo has no
        // execution-domain concept to report, and answering 0 would assert
        // PER_LINUX, a compatibility claim this platform does not make.
        287 => refuse_unimplemented_syscall(nr), // SYS_PERSONALITY

        // -- Filesystem --
        306 => {
            // SYS_RENAMEAT2: (olddirfd, oldpath, newdirfd, newpath, flags)
            // Ignore flags (RENAME_NOREPLACE, RENAME_EXCHANGE) — delegate to renameat
            let old = channel_const_ptr!(1, u8);
            let new = channel_const_ptr!(3, u8);
            kernel_renameat(
                a1,
                old,
                channel_cstr_len!(old),
                a3,
                new,
                channel_cstr_len!(new),
            )
        }
        308 => {
            // SYS_FALLOCATE: (fd, mode, offset, len)
            let mode = a2 as u32;
            if mode != 0 {
                -(Errno::EOPNOTSUPP as i32)
            } else {
                let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
                let mut host = WasmHostIO;
                let offset = channel_scalar::i64_argument(308, args, 2);
                let len = channel_scalar::i64_argument(308, args, 3);
                let result = match syscalls::sys_fallocate(proc, &mut host, a1, offset, len) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                };
                deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
                result
            }
        }
        // sync_file_range carries durability semantics (a caller told 0 believes
        // the range reached storage), so unlike fadvise it cannot be ignored.
        // Syncing the whole file is a correct, conservative implementation of
        // syncing a range: fsync provides at least what the range call promises.
        // The (offset, nbytes, flags) arguments are deliberately not interpreted,
        // so no marshalling is added; the cost is over-syncing and not rejecting
        // flag bits Linux would call EINVAL.
        323 => kernel_fsync(a1), // SYS_SYNC_FILE_RANGE: (fd, offset, nbytes, flags)
        325 => {
            // SYS_GETCPU: (cpu*, node*, unused)
            let cpu_ptr = channel_mut_ptr!(0, u32);
            let node_ptr = channel_mut_ptr!(1, u32);
            if !cpu_ptr.is_null() {
                unsafe {
                    *cpu_ptr = 0;
                }
            }
            if !node_ptr.is_null() {
                unsafe {
                    *node_ptr = 0;
                }
            }
            0
        }

        // --- Extended attributes (crate::xattr) ---
        // Path calls: (path, name, value, size[, flags]) / (path, list, size).
        // Descriptor calls take the fd in place of the path.
        350 => {
            // SYS_FGETXATTR: (fd, name, value, size)
            let name = channel_const_ptr!(1, u8);
            let name_len = channel_cstr_len!(name);
            let value = channel_mut_slice!(2, process_size!(3));
            kernel_xattr(KernelXattrOp::Get(value), None, a1, Some((name, name_len)))
        }
        351 => {
            // SYS_FLISTXATTR: (fd, list, size)
            let list = channel_mut_slice!(1, process_size!(2));
            kernel_xattr(KernelXattrOp::List(list), None, a1, None)
        }
        352 => {
            // SYS_FREMOVEXATTR: (fd, name)
            let name = channel_const_ptr!(1, u8);
            let name_len = channel_cstr_len!(name);
            kernel_xattr(KernelXattrOp::Remove, None, a1, Some((name, name_len)))
        }
        353 => {
            // SYS_FSETXATTR: (fd, name, value, size, flags)
            let name = channel_const_ptr!(1, u8);
            let name_len = channel_cstr_len!(name);
            let value = channel_const_slice!(2, process_size!(3));
            let op = KernelXattrOp::Set { value, flags: a5 as u32 };
            kernel_xattr(op, None, a1, Some((name, name_len)))
        }
        354 | 356 => {
            // SYS_GETXATTR / SYS_LGETXATTR: (path, name, value, size)
            let path = channel_const_ptr!(0, u8);
            let path_len = channel_cstr_len!(path);
            let name = channel_const_ptr!(1, u8);
            let name_len = channel_cstr_len!(name);
            let value = channel_mut_slice!(2, process_size!(3));
            let follow = nr == 354;
            kernel_xattr(
                KernelXattrOp::Get(value),
                Some((path, path_len, follow)),
                -1,
                Some((name, name_len)),
            )
        }
        355 | 357 => {
            // SYS_LISTXATTR / SYS_LLISTXATTR: (path, list, size)
            let path = channel_const_ptr!(0, u8);
            let path_len = channel_cstr_len!(path);
            let list = channel_mut_slice!(1, process_size!(2));
            let follow = nr == 355;
            kernel_xattr(KernelXattrOp::List(list), Some((path, path_len, follow)), -1, None)
        }
        358 | 360 => {
            // SYS_LREMOVEXATTR / SYS_REMOVEXATTR: (path, name)
            let path = channel_const_ptr!(0, u8);
            let path_len = channel_cstr_len!(path);
            let name = channel_const_ptr!(1, u8);
            let name_len = channel_cstr_len!(name);
            let follow = nr == 360;
            kernel_xattr(
                KernelXattrOp::Remove,
                Some((path, path_len, follow)),
                -1,
                Some((name, name_len)),
            )
        }
        359 | 361 => {
            // SYS_LSETXATTR / SYS_SETXATTR: (path, name, value, size, flags)
            let path = channel_const_ptr!(0, u8);
            let path_len = channel_cstr_len!(path);
            let name = channel_const_ptr!(1, u8);
            let name_len = channel_cstr_len!(name);
            let value = channel_const_slice!(2, process_size!(3));
            let op = KernelXattrOp::Set { value, flags: a5 as u32 };
            let follow = nr == 361;
            kernel_xattr(op, Some((path, path_len, follow)), -1, Some((name, name_len)))
        }

        // --- setfsuid/setfsgid: return previous fsuid/fsgid (we mirror euid/egid) ---
        370 => {
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            proc.effective_uid() as i32
        }
        371 => {
            let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
            proc.effective_gid() as i32
        }

        // --- faccessat2/fchmodat2: delegate to existing implementations ---
        382 => {
            // SYS_FACCESSAT2: (dirfd, path, mode, flags)
            let path = channel_const_ptr!(1, u8);
            kernel_faccessat(a1, path, channel_cstr_len!(path), a3 as u32, a4 as u32)
        }
        383 => {
            // SYS_FCHMODAT2: (dirfd, path, mode, flags)
            let path = channel_const_ptr!(1, u8);
            kernel_fchmodat(a1, path, channel_cstr_len!(path), a3 as u32, a4 as u32)
        }

        // --- inotify: unimplemented. A fake-success fd never delivers
        // events, which defeats the polling fallback in Qt's
        // QFileSystemWatcher and glib's GFileMonitor — both only fall
        // back when inotify_init fails. ---
        // Each is reported to the kernel log (`dmesg`) as it is refused.
        247..=249 | 381 => refuse_unimplemented_syscall(nr), // SYS_INOTIFY_INIT1 / ADD_WATCH / RM_WATCH / INIT

        // --- mknod/mknodat: create regular files and FIFOs ---
        // S_IFIFO nodes are real named pipes (see `crate::fifo`); other node
        // types fall through to a regular-file marker.
        271 => {
            // SYS_MKNOD: (path, mode, dev)
            let path = channel_const_ptr!(0, u8);
            let mode = a2 as u32;
            let file_type = mode & 0o170000;
            if file_type == 0o010000 {
                kernel_mkfifo(path, channel_cstr_len!(path), mode & 0o7777)
            } else if file_type != 0 && file_type != 0o100000 {
                -(Errno::EPERM as i32)
            } else {
                kernel_mknod(path, channel_cstr_len!(path), mode & 0o7777)
            }
        }
        272 => {
            // SYS_MKNODAT: (dirfd, path, mode, dev)
            let path = channel_const_ptr!(1, u8);
            let mode = a3 as u32;
            let file_type = mode & 0o170000;
            if file_type == 0o010000 {
                kernel_mkfifoat(a1, path, channel_cstr_len!(path), mode & 0o7777)
            } else if file_type != 0 && file_type != 0o100000 {
                -(Errno::EPERM as i32)
            } else {
                kernel_mknodat(a1, path, channel_cstr_len!(path), mode & 0o7777)
            }
        }

        // POSIX message queues
        331 => {
            // SYS_MQ_OPEN: (name_ptr, flags, mode, attr_ptr)
            let model = match crate::process_wire::ProcessDataModel::from_width(i64::from(caller_pointer_width)) {
                Ok(model) => model,
                Err(error) => return -(error as i32),
            };
            let p = channel_const_ptr!(0, u8);
            let name_len = channel_cstr_len!(p);
            let name = unsafe {
                core::str::from_utf8_unchecked(core::slice::from_raw_parts(p, name_len as usize))
            };
            let flags = a2 as u32;
            let mode = a3 as u32;
            let has_attr = args[3] != 0 && (flags & 0o100) != 0; // O_CREAT
            let attr_pointer = if has_attr {
                channel_const_ptr!(3, u8)
            } else {
                core::ptr::null()
            };
            let (maxmsg, msgsize) = if has_attr {
                // SAFETY: the generated process-layout descriptor copied this
                // exact caller-native structure into capacity-checked scratch.
                let input =
                    unsafe { core::slice::from_raw_parts(attr_pointer, model.mq_attr_size()) };
                let attr = match crate::process_wire::read_mq_attr(input, model) {
                    Ok(attr) => attr,
                    Err(error) => return -(error as i32),
                };
                (attr.maxmsg, attr.msgsize)
            } else {
                (0, 0)
            };
            let table = unsafe { crate::mqueue::global_mqueue_table() };
            match table.mq_open(name, flags, mode, maxmsg, msgsize, has_attr) {
                Ok(mqd) => mqd as i32,
                Err(e) => -(e as i32),
            }
        }
        332 => {
            // SYS_MQ_UNLINK: (name_ptr)
            let p = channel_const_ptr!(0, u8);
            let name_len = channel_cstr_len!(p);
            let name = unsafe {
                core::str::from_utf8_unchecked(core::slice::from_raw_parts(p, name_len as usize))
            };
            let table = unsafe { crate::mqueue::global_mqueue_table() };
            match table.mq_unlink(name) {
                Ok(()) => 0,
                Err(e) => -(e as i32),
            }
        }
        333 => {
            // SYS_MQ_TIMEDSEND: (mqd, msg_ptr, msg_len, priority, timeout_ptr)
            //
            // `msg_ptr` is a raw guest address. POSIX requires EMSGSIZE when
            // `msg_len` exceeds this descriptor's `mq_msgsize`, and only the
            // kernel holds that attribute — so the kernel must resolve the
            // queue BEFORE it reads or reserves anything for the caller's
            // bytes. Sizing a buffer from `msg_len` first would let an
            // oversized request fail as ENOMEM instead.
            let data_len = process_size!(2);
            let table = unsafe { crate::mqueue::global_mqueue_table() };
            let process_table = unsafe { &*PROCESS_TABLE.0.get() };
            let pid = process_table.current_pid();
            let tid = process_table.current_tid();
            let pin = match process_table.get(pid).ok_or(Errno::ESRCH).and_then(|proc| {
                proc.blocked_retries
                    .active_mqueue(tid, crate::blocked_retry::BlockingRetryOperation::MqSend)
            }) {
                Ok(pin) => pin,
                Err(error) => return -(error as i32),
            };
            let msgsize = match match pin {
                Some(pin) => table.pinned_descriptor_msgsize(pin),
                None => table.descriptor_msgsize(a1 as u32),
            } {
                Ok(msgsize) => msgsize as usize,
                Err(error) => return -(error as i32),
            };
            if data_len > msgsize {
                return -(Errno::EMSGSIZE as i32);
            }
            let mut host = WasmHostIO;
            let data = match crate::guest_ptr::read_guest_bytes(
                &mut host,
                pid as i32,
                guest_address!(1),
                data_len,
                msgsize,
            ) {
                Ok(data) => data,
                Err(error) => return -(error as i32),
            };
            let data = data.as_slice();
            let (send, nonblock) = match pin {
                Some(pin) => {
                    let nonblock = match table.pinned_is_nonblock(pin) {
                        Ok(nonblock) => nonblock,
                        Err(error) => return -(error as i32),
                    };
                    (table.mq_send_pinned(pin, data, a4 as u32), nonblock)
                }
                None => (
                    table.mq_send(a1 as u32, data, a4 as u32),
                    table.is_nonblock(a1 as u32).unwrap_or(false),
                ),
            };
            match send {
                Ok(result) => {
                    if let Some(notif) = result.notification {
                        let process_table = unsafe { &mut *PROCESS_TABLE.0.get() };
                        let sender_pid = process_table.current_pid();
                        let sender_uid = process_table
                            .get(sender_pid)
                            .map(Process::real_uid)
                            .unwrap_or(0);
                        if queue_mqueue_signal_notification(
                            process_table,
                            notif,
                            sender_pid,
                            sender_uid,
                        ) {
                            // The host consumes only detached pid/signo wake
                            // metadata. Rust already owns the SI_MESGQ queue
                            // entry and its full-width sigval.
                            table.set_pending_notification(notif);
                        }
                    }
                    0
                }
                Err(Errno::EAGAIN) => {
                    mq_timed_blocking_errno(channel_const_ptr!(4, u8) as usize, nonblock)
                }
                Err(e) => -(e as i32),
            }
        }
        334 => {
            // SYS_MQ_TIMEDRECEIVE: (mqd, msg_ptr, msg_len, prio_ptr, timeout_ptr)
            let capacity = process_size_u32!(2);
            let table = unsafe { crate::mqueue::global_mqueue_table() };
            let process_table = unsafe { &*PROCESS_TABLE.0.get() };
            let pid = process_table.current_pid();
            let tid = process_table.current_tid();
            let (receive, nonblock) =
                match process_table.get(pid).ok_or(Errno::ESRCH).and_then(|proc| {
                    proc.blocked_retries
                        .active_mqueue(tid, crate::blocked_retry::BlockingRetryOperation::MqReceive)
                }) {
                    Ok(Some(pin)) => {
                        let nonblock = match table.pinned_is_nonblock(pin) {
                            Ok(nonblock) => nonblock,
                            Err(error) => return -(error as i32),
                        };
                        (table.mq_receive_pinned(pin, capacity), nonblock)
                    }
                    Ok(None) => (
                        table.mq_receive(a1 as u32, capacity),
                        table.is_nonblock(a1 as u32).unwrap_or(false),
                    ),
                    Err(error) => return -(error as i32),
                };
            match receive {
                Ok(result) => {
                    // WHY: a queued zero-length message has no destination
                    // bytes, so do not make an ignored pointer satisfy the
                    // cross-memory primitive's non-empty precondition.
                    if !result.data.is_empty() {
                        // `mq_receive` has already proved the message fits the
                        // caller's capacity, and that capacity is at least
                        // `mq_msgsize` — POSIX requires EMSGSIZE otherwise.
                        let mut host = WasmHostIO;
                        if let Err(error) = crate::guest_ptr::write_guest_bytes(
                            &mut host,
                            pid as i32,
                            guest_address!(1),
                            &result.data,
                        ) {
                            return -(error as i32);
                        }
                    }
                    // Write priority if pointer provided
                    if args[3] != 0 {
                        let prio_ptr = channel_mut_ptr!(3, u8);
                        let prio_bytes = result.priority.to_le_bytes();
                        unsafe {
                            *prio_ptr = prio_bytes[0];
                            *prio_ptr.add(1) = prio_bytes[1];
                            *prio_ptr.add(2) = prio_bytes[2];
                            *prio_ptr.add(3) = prio_bytes[3];
                        }
                    }
                    match i32::try_from(result.data.len()) {
                        Ok(length) => length,
                        Err(_) => return -(Errno::EOVERFLOW as i32),
                    }
                }
                Err(Errno::EAGAIN) => {
                    mq_timed_blocking_errno(channel_const_ptr!(4, u8) as usize, nonblock)
                }
                Err(e) => -(e as i32),
            }
        }
        335 => {
            // SYS_MQ_NOTIFY: (mqd, sev_ptr)
            let table = unsafe { crate::mqueue::global_mqueue_table() };
            let pid = unsafe { &*PROCESS_TABLE.0.get() }.current_pid();
            let event_pointer = channel_const_ptr!(1, u8);
            if event_pointer.is_null() {
                // NULL sigevent = unregister
                match table.mq_notify(a1 as u32, pid, None, 0, 0) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            } else {
                let model = match crate::process_wire::ProcessDataModel::from_width(i64::from(caller_pointer_width)) {
                    Ok(model) => model,
                    Err(error) => return -(error as i32),
                };
                // SAFETY: the host stages the complete native sigevent under
                // the generated pointer-width-dependent descriptor.
                let input =
                    unsafe { core::slice::from_raw_parts(event_pointer, model.sigevent_size()) };
                let event = match crate::process_wire::read_sigevent(input, model) {
                    Ok(event) => event,
                    Err(error) => return -(error as i32),
                };
                match table.mq_notify(
                    a1 as u32,
                    pid,
                    Some(event.notify),
                    event.signo,
                    event.value_bits,
                ) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            }
        }
        336 => {
            // SYS_MQ_GETSETATTR: (mqd, new_attr_ptr, old_attr_ptr)
            let model = match crate::process_wire::ProcessDataModel::from_width(i64::from(caller_pointer_width)) {
                Ok(model) => model,
                Err(error) => return -(error as i32),
            };
            let table = unsafe { crate::mqueue::global_mqueue_table() };
            let new_pointer = channel_const_ptr!(1, u8);
            let old_pointer = channel_mut_ptr!(2, u8);
            let new_flags = if !new_pointer.is_null() {
                // SAFETY: generated host metadata copied the exact native
                // mq_attr size into this checked scratch allocation.
                let input =
                    unsafe { core::slice::from_raw_parts(new_pointer, model.mq_attr_size()) };
                let attr = match crate::process_wire::read_mq_attr(input, model) {
                    Ok(attr) => attr,
                    Err(error) => return -(error as i32),
                };
                Some(attr.flags)
            } else {
                None
            };
            match table.mq_getsetattr(a1 as u32, new_flags) {
                Ok(attr) => {
                    if !old_pointer.is_null() {
                        // SAFETY: the host reserved exactly this caller-native
                        // output size in its checked scratch lease.
                        let output = unsafe {
                            core::slice::from_raw_parts_mut(old_pointer, model.mq_attr_size())
                        };
                        let native = crate::process_wire::NativeMqAttr {
                            flags: attr.flags,
                            maxmsg: attr.maxmsg,
                            msgsize: attr.msgsize,
                            curmsgs: attr.curmsgs,
                        };
                        if let Err(error) =
                            crate::process_wire::write_mq_attr(output, native, model)
                        {
                            return -(error as i32);
                        }
                    }
                    0
                }
                Err(e) => -(e as i32),
            }
        }

        // ───── PTHREAD_PROCESS_SHARED objects of ABI-56 programs ─────
        // Recorded in abi/snapshot.json (`program_legacy_requests`). A call
        // that must block parks in the kernel (`wait_retry::RetryOp::Pshared`).
        wasm_posix_shared::legacy_pshared::MUTEX_INIT
            ..=wasm_posix_shared::legacy_pshared::COND_WAIT_ABORT => {
            channel_legacy_pshared(nr, a1 as u32, a2 as u32)
        }
        syscall_numbers::SYS_THREAD_CANCEL => {
            // SYS_THREAD_CANCEL: (target_tid). Host-owned wait state is woken
            // in kernel-worker.ts; release FIFO reservations and restore a
            // ppoll/pselect temporary mask before the interrupted target can
            // leave kernel-owned state behind.
            let (_gkl, proc) = unsafe { get_process() };
            let Ok(target_tid) = u32::try_from(a1) else {
                return -(Errno::ESRCH as i32);
            };
            match syscalls::cancel_host_owned_wait_for_live_tid(proc, target_tid) {
                Ok(()) => 0,
                Err(error) => -(error as i32),
            }
        }

        253..=254
        | 265..=268
        | 289
        | 292
        | 301..=303
        | 305
        | 309..=322
        | 324
        | 348..=349
        | 362..=369
        | 373..=376 => {
            // Remaining stubs: return ENOSYS, and say so in the kernel log.
            refuse_unimplemented_syscall(nr)
        }

        // A number with no handler and no entry in any table: reported, but
        // through one shared rate-limit slot (see `refuse_unknown_syscall`).
        _ => refuse_unknown_syscall(nr),
    }
}

#[cfg(test)]
mod channel_pointer_tests {
    use super::*;

    #[test]
    fn host_transfer_counts_are_lossless_and_capacity_bounded() {
        assert_eq!(checked_host_buffer_len(u32::MAX as usize), Ok(u32::MAX));
        if let Some(too_large) = (u32::MAX as usize).checked_add(1) {
            assert_eq!(checked_host_buffer_len(too_large), Err(Errno::EOVERFLOW),);
        }
        assert_eq!(checked_host_transfer_result(4, 4), Ok(4));
        assert_eq!(checked_host_transfer_result(5, 4), Err(Errno::EIO));
        assert_eq!(
            checked_host_transfer_result(-(Errno::EAGAIN as i32), 4),
            Err(Errno::EAGAIN),
        );
        assert_eq!(checked_host_transfer_result(i32::MIN, 4), Err(Errno::EIO),);
        assert_eq!(checked_host_i64_result(17), Ok(17));
        assert_eq!(
            checked_host_i64_result(-(Errno::EAGAIN as i64)),
            Err(Errno::EAGAIN),
        );
        assert_eq!(checked_host_i64_result(i64::MIN), Err(Errno::EIO));
        assert_eq!(
            checked_host_i64_result(-((u32::MAX as i64) + 1)),
            Err(Errno::EIO),
        );
    }

    #[test]
    fn split_i64_words_preserves_offsets_beyond_javascript_number_precision() {
        for offset in [0, (1i64 << 53) + 0x1234_5678, i64::MAX, i64::MIN, -1] {
            let (lo, hi) = split_i64_words(offset);
            let reconstructed = ((hi as i64) << 32) | i64::from(lo);
            assert_eq!(reconstructed, offset);
        }
    }

    #[test]
    fn raw_pointer_conversion_models_both_wasm_widths_without_signed_narrowing() {
        assert_eq!(checked_channel_pointer_bits(0, 32), Ok(0));
        assert_eq!(
            checked_channel_pointer_bits(u32::MAX as i64, 32),
            Ok(u32::MAX as u64)
        );
        assert_eq!(
            checked_channel_pointer_bits((u32::MAX as i64) + 1, 32),
            Err(Errno::EFAULT)
        );
        assert_eq!(checked_channel_pointer_bits(i64::MIN, 64), Ok(1u64 << 63));
        assert_eq!(checked_channel_pointer_bits(-1, 64), Ok(u64::MAX));
        assert_eq!(checked_channel_pointer_bits(0, 16), Err(Errno::EFAULT));
    }

    #[test]
    fn process_size_conversion_is_unsigned_and_exact_or_rejected() {
        let four_gib_plus_page = 0x1_0000_1000u64;
        assert_eq!(checked_process_size_bits(0, 32), Ok(0));
        assert_eq!(
            checked_process_size_bits(u32::MAX as u64, 32),
            Ok(u32::MAX as u64)
        );
        assert_eq!(
            checked_process_size_bits(four_gib_plus_page, 32),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            checked_process_size_bits(four_gib_plus_page, 64),
            Ok(four_gib_plus_page)
        );
        assert_eq!(checked_process_size_bits(1u64 << 63, 64), Ok(1u64 << 63));
        assert_eq!(checked_process_size_bits(u64::MAX, 64), Ok(u64::MAX));
        assert_eq!(checked_process_size_bits(0, 16), Err(Errno::EINVAL));
    }

    #[test]
    fn typed_process_size_reader_preserves_the_physical_channel_bits() {
        let mut mmap_args = [0i64; 6];
        mmap_args[1] = i64::MIN;
        assert_eq!(
            channel_scalar::process_size_argument(46, &mmap_args, 1),
            1u64 << 63
        );

        let mut sendfile_args = [0i64; 6];
        sendfile_args[3] = -1;
        assert_eq!(
            channel_scalar::process_size_argument(294, &sendfile_args, 3),
            u64::MAX
        );
    }

    #[test]
    fn target_pointer_conversion_is_lossless_or_rejected() {
        assert_eq!(checked_channel_pointer(0), Ok(0));
        assert_eq!(
            checked_channel_pointer(u32::MAX as i64),
            Ok(u32::MAX as usize)
        );

        #[cfg(target_pointer_width = "32")]
        assert_eq!(
            checked_channel_pointer((u32::MAX as i64) + 1),
            Err(Errno::EFAULT)
        );

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(
                checked_channel_pointer((u32::MAX as i64) + 1),
                Ok((u32::MAX as usize) + 1)
            );
            assert_eq!(checked_channel_pointer(-1), Ok(usize::MAX));
        }
    }

    #[test]
    fn channel_dispatch_refuses_a_caller_with_no_registered_data_model() {
        // The dispatcher reads the calling process's registered pointer width
        // before it sizes anything, because a caller-native structure cannot
        // be measured without it. This fixture drives the dispatcher with no
        // process table entry at all, so that lookup is what fails, ahead of
        // the C-string scan these arguments would otherwise reach.
        //
        // Real dispatch cannot take this path.
        // `handle_owned_channel_allocation` refuses with ESRCH unless
        // `has_current_tid_binding(pid)` holds for the channel's own pid,
        // which is exactly what makes this lookup resolve to that process.
        let unterminated = b"unterminated";
        let region =
            ChannelScratchRegion::new(unterminated.as_ptr() as usize, unterminated.len()).unwrap();
        let mut args = [0i64; 6];
        args[0] = unterminated.as_ptr() as usize as i64;
        assert_eq!(
            dispatch_channel_syscall(43, &args, region),
            -(Errno::EINVAL as i32),
        );

        args[0] = 0;
        assert_eq!(
            dispatch_channel_syscall(43, &args, region),
            -(Errno::EINVAL as i32),
        );
    }
}

// ---------------------------------------------------------------------------
// SysV IPC kernel exports
// ---------------------------------------------------------------------------

/// Bind the current kernel/libc thread id for exactly the next
/// `kernel_handle_channel` call. Signal syscalls dispatched by that call use
/// the same validated task context.
///
/// The host tracks `(pid, channelOffset) -> tid` in its own map (`channelTids`)
/// and must call this *before* dispatching a thread-originated syscall. The
/// ProcessTable rejects a TID that it did not allocate for `pid`, so the host
/// mapping remains transport metadata rather than an identity authority.
///
/// This is ambient dispatch context for today's serialized host/kernel entry
/// model. If a single kernel instance ever services channels concurrently or
/// reentrantly, the TID should move into the syscall header or be passed as a
/// `kernel_handle_channel` argument. The main thread uses its explicit leader
/// TID, equal to `pid`. Zero is reserved for kernel-internal unit-test dispatch
/// state and is rejected here.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_current_tid(pid: u32, tid: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.bind_current_tid(pid, tid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Return the retry authority created by the task's first blocking result.
///
/// The syscall number is normalized to its scalar execution family, so a
/// host-flattened readv/writev request finds the read/write binding Rust
/// created before returning control to JavaScript. A positive value is an
/// opaque stable-target token. Zero means this syscall has no Rust target
/// class and uses only a host-owned immutable request snapshot. A mapped
/// operation with no binding fails instead of silently becoming host-only.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_blocking_retry_token(pid: u32, tid: u32, syscall_nr: u32) -> i64 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Err(error) = table.validate_task(pid, tid) {
        return -(error as i64);
    }
    match table
        .get(pid)
        .ok_or(Errno::ESRCH)
        .and_then(|proc| proc.blocked_retries.token_for_syscall(tid, syscall_nr))
    {
        Ok(token) => token,
        Err(error) => -(error as i64),
    }
}

/// Optional for legacy hosts; required when using the additive e7 MMAP.
/// The host still owns the original entry lease. Sealing success before
/// growth/zero/initial prime would expose an unconstructed mapping to guests.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_owned_mapping_finish(
    pid: u32,
    tid: u32,
    token: u32,
    transaction: u64,
    errno: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.finish_owned_mapping(&mut WasmHostIO, pid, tid, token, transaction, errno) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Consume one exact blocked-retry target and its kernel-owned references.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_blocking_retry_release(pid: u32, tid: u32, token: i64) -> i32 {
    if token <= 0 {
        return -(Errno::EINVAL as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match lifecycle::run(
        table,
        &mut WasmHostIO,
        LifecycleRequest::ReleaseRetry { pid, tid, token },
    ) {
        Ok(LifecycleCompletion::RetryReleased) => 0,
        Ok(_) => unreachable!("retry lifecycle completion"),
        Err(error) => -(error as i32),
    }
}

/// Validate a host channel's exact task identity without installing a
/// one-shot dispatch binding.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_validate_task(pid: u32, tid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.validate_task(pid, tid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Attach to shared memory segment. Returns segment size, or negative errno.
/// Host uses this + kernel_ipc_shm_read_chunk to transfer data to process memory.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmat(shmid: i32, shmaddr: i32, flags: i32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let pid = table.current_pid();
    if !table.has_current_tid_binding(pid) {
        return -(Errno::ESRCH as i32);
    }
    kernel_ipc_shmat_for_process(pid, shmid, shmaddr, flags)
}

/// Host-side SysV attachment with an explicit kernel-owned process identity.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmat_for_process(
    pid: u32,
    shmid: i32,
    _shmaddr: i32,
    flags: i32,
) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let (uid, gid) = match table.get(pid) {
        Some(proc)
            if pid != crate::process_table::SYNTHETIC_INIT_PID
                && matches!(proc.state, ProcessState::Running | ProcessState::Stopped) =>
        {
            (proc.effective_uid(), proc.effective_gid())
        }
        _ => return -(Errno::ESRCH as i32),
    };
    // A grouped participant must not enter the host's ordinary synthetic-mmap
    // and byte-mirror attachment path. Refuse before ipc.shmat charges nattch.
    if let Err(error) = table.validate_legacy_mapping_backend(pid) {
        return -(error as i32);
    }
    let ipc = unsafe { crate::ipc::global_ipc_table() };
    match ipc.shmat(shmid, pid, flags as u32, uid, gid) {
        Ok(size) => match i32::try_from(size) {
            Ok(size) => size,
            Err(_) => {
                let _ = ipc.shmdt(shmid, pid);
                -(Errno::EOVERFLOW as i32)
            }
        },
        Err(e) => -(e as i32),
    }
}

/// Guest-originated SysV attachment for an exact live calling task.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmat_for_task(
    pid: u32,
    tid: u32,
    shmid: i32,
    shmaddr: i32,
    flags: i32,
) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if table.validate_task(pid, tid).is_err() {
        return -(Errno::ESRCH as i32);
    }
    kernel_ipc_shmat_for_process(pid, shmid, shmaddr, flags)
}

fn ipc_record_shm_mapping(
    pid: u32,
    addr: usize,
    shmid: i32,
    size: u32,
    require_live_process: bool,
) -> Result<(), Errno> {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let proc = table.get_mut(pid).ok_or(Errno::ESRCH)?;
    if proc.state == ProcessState::Limbo
        || (require_live_process
            && !matches!(proc.state, ProcessState::Running | ProcessState::Stopped))
    {
        return Err(Errno::ESRCH);
    }
    proc.record_shm_mapping(addr, shmid, size as usize)
}

/// Record one host-materialized attachment for a retained process.
///
/// This process form is used while a fork child exists in Rust but has no
/// running guest task yet. The host byte mirror is not authoritative for
/// attachment identity or lifetime.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shm_record_mapping_for_process(
    pid: u32,
    addr: usize,
    shmid: i32,
    size: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    match ipc_record_shm_mapping(pid, addr, shmid, size, true) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Record one host-materialized attachment for an exact live calling task.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shm_record_mapping_for_task(
    pid: u32,
    tid: u32,
    addr: usize,
    shmid: i32,
    size: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Err(e) = table.validate_task(pid, tid) {
        return -(e as i32);
    }
    match ipc_record_shm_mapping(pid, addr, shmid, size, true) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Look up an attachment owned by an exact live task.
///
/// The nonnegative result packs the byte size in the upper 32 bits and the
/// shmid in the lower 32 bits. Sizes are capped when recorded so every valid
/// result remains distinguishable from a negative errno without borrowing the
/// shared scratch channel.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shm_lookup_mapping_for_task(
    pid: u32,
    tid: u32,
    addr: usize,
) -> i64 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Err(e) = table.validate_task(pid, tid) {
        return -(e as i64);
    }
    let mapping = match table.get(pid).and_then(|proc| proc.shm_mapping_at(addr)) {
        Some(mapping) => mapping,
        None => return -(Errno::EINVAL as i64),
    };
    let size = match u32::try_from(mapping.size) {
        Ok(size) if size <= i32::MAX as u32 => size,
        _ => return -(Errno::EOVERFLOW as i64),
    };
    ((size as i64) << 32) | i64::from(mapping.shmid as u32)
}

fn ipc_shmdt_addr(pid: u32, addr: usize, require_live_process: bool) -> Result<(), Errno> {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mapping = {
        let proc = table.get(pid).ok_or(Errno::ESRCH)?;
        if pid == crate::process_table::SYNTHETIC_INIT_PID
            || proc.state == ProcessState::Limbo
            || (require_live_process
                && !matches!(proc.state, ProcessState::Running | ProcessState::Stopped))
        {
            return Err(Errno::ESRCH);
        }
        proc.shm_mapping_at(addr).ok_or(Errno::EINVAL)?
    };

    // Remove metadata only after nattch was released. A failed detach leaves
    // the exact record available for teardown or a truthful retry.
    unsafe { crate::ipc::global_ipc_table() }.shmdt(mapping.shmid, pid)?;
    match table.get_mut(pid).and_then(|proc| proc.remove_shm_mapping(addr)) {
        Some(removed) if removed == mapping => Ok(()),
        _ => Err(Errno::EIO),
    }
}

/// Detach the attachment at an exact address for a retained process.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmdt_addr_for_process(pid: u32, addr: usize) -> i32 {
    let _gkl = GklGuard::acquire();
    match ipc_shmdt_addr(pid, addr, false) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Detach the attachment at an exact address for a live calling task.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmdt_addr_for_task(pid: u32, tid: u32, addr: usize) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Err(e) = table.validate_task(pid, tid) {
        return -(e as i32);
    }
    match ipc_shmdt_addr(pid, addr, true) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Dispatch-bound shmdt wrapper used by the scalar syscall path.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmdt_addr(addr: usize) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_shmdt(proc, &mut WasmHostIO, addr);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut WasmHostIO);
    match result {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Host-side SysV detach with an explicit retained process identity. Exited
/// zombies remain eligible so teardown can release attachments after death.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmdt_for_process(pid: u32, shmid: i32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    match table.get(pid) {
        Some(proc)
            if pid != crate::process_table::SYNTHETIC_INIT_PID
                && proc.state != ProcessState::Limbo => {}
        _ => return -(Errno::ESRCH as i32),
    }
    let ipc = unsafe { crate::ipc::global_ipc_table() };
    match ipc.shmdt(shmid, pid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Guest-originated SysV detach for an exact live calling task.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shmdt_for_task(pid: u32, tid: u32, shmid: i32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if table.validate_task(pid, tid).is_err() {
        return -(Errno::ESRCH as i32);
    }
    kernel_ipc_shmdt_for_process(pid, shmid)
}

/// Read a chunk of shared memory segment data into scratch area.
/// Returns bytes written to out_ptr.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shm_read_chunk(
    shmid: i32,
    offset: u32,
    out_ptr: *mut u8,
    max_len: u32,
) -> i32 {
    let ipc = unsafe { crate::ipc::global_ipc_table() };
    let buf = unsafe { core::slice::from_raw_parts_mut(out_ptr, max_len as usize) };
    match ipc.shm_read_chunk(shmid, offset, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    }
}

/// Write a chunk of data from scratch area into shared memory segment.
/// Returns bytes written.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ipc_shm_write_chunk(
    shmid: i32,
    offset: u32,
    data_ptr: *const u8,
    data_len: u32,
) -> i32 {
    let ipc = unsafe { crate::ipc::global_ipc_table() };
    let data = unsafe { core::slice::from_raw_parts(data_ptr, data_len as usize) };
    match ipc.shm_write_chunk(shmid, offset, data) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    }
}

// ---------------------------------------------------------------------------
// Descriptor fence for kernel-owned mapped files
// ---------------------------------------------------------------------------

/// The kernel mapping handle behind descriptor `fd` of the calling process,
/// or `None` when `fd` is not a regular file the kernel owns (a pipe, socket,
/// host file, or a closed descriptor; the syscall itself reports those).
fn current_fd_mapping_handle(fd: i32) -> Option<i64> {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = table.get(crate::process_table::current_pid())?;
    let entry = proc.fd_table.get(fd).ok()?;
    let ofd = proc.ofd_table.get(entry.ofd_ref.0)?;
    runtime_core::kernel_file_mapping::mapping_handle_for(ofd.file_type, ofd.host_handle)
}

/// Fence the files one channel syscall is about to read or write; see
/// [`runtime_core::memory::DescriptorFence`]. Free when nothing maps a
/// kernel-owned file, and one descriptor lookup per fenced descriptor when
/// something does.
fn fence_channel_storage(nr: u32, args: &[i64; 6]) -> Result<(), Errno> {
    let _gkl = GklGuard::acquire();
    use runtime_core::memory::DescriptorFence;
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if !table.has_file_backings() {
        return Ok(());
    }
    match runtime_core::memory::descriptor_fence_for(nr, args) {
        DescriptorFence::None | DescriptorFence::InExport => Ok(()),
        DescriptorFence::Fds(fds) => {
            for fd in fds.into_iter().flatten() {
                let Some(handle) = current_fd_mapping_handle(fd) else {
                    continue;
                };
                if !table.is_fenced_handle(handle) {
                    continue;
                }
                let mut io = WasmSharedMappingIo::for_table(table);
                table.fence_handle(handle, &mut io)?;
            }
            Ok(())
        }
        DescriptorFence::AllMappedFiles => fence_all_mapped_files(),
    }
}

/// Fence the file behind `fd` of the calling process, for the exports the
/// host also calls directly (`kernel_fsync`, `kernel_fdatasync`). Must run
/// before the caller borrows its `Process` mutably.
fn fence_current_fd(fd: i32) -> Result<(), Errno> {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if !table.has_file_backings() {
        return Ok(());
    }
    let Some(handle) = current_fd_mapping_handle(fd) else {
        return Ok(());
    };
    if !table.is_fenced_handle(handle) {
        return Ok(());
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    table.fence_handle(handle, &mut io)
}

/// Fence every mapped kernel-owned file, for an operation that names its
/// file by path (`truncate`, an `O_TRUNC` open, an exec target, a host
/// export of the filesystem).
fn fence_all_mapped_files() -> Result<(), Errno> {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if !table.has_file_backings() {
        return Ok(());
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    table.fence_all(&mut io)
}

// ---------------------------------------------------------------------------
// Kernel-owned shared mappings -- SysV attachments and kernel-file MAP_SHARED
// ---------------------------------------------------------------------------
//
// Each process owns a separate linear memory, so `MAP_SHARED` coherence is a
// publish/refresh protocol run at syscall boundaries
// ([`crate::memory::SharedMappingTable`]); for kernel-owned files a process's
// stores are pulled when a peer's syscall completes or the file is used
// through a descriptor, not at every boundary of its own. The kernel owns that protocol for
// the shared objects whose bytes it owns: SysV segments
// ([`crate::ipc::IpcTable`]) and regular files in its own filesystem (rootfs,
// the tmpfs scratch mounts including `/dev/shm`, and memfds). The host keeps
// the halves whose bytes it owns -- anonymous `MAP_SHARED` regions and files
// on a host-mounted directory -- and drives this half through these entry
// points at the same points it drives its own: after `mmap`, at `msync`,
// `munmap`, `mremap` and `mprotect`, at every syscall boundary, across `fork`,
// and at `exec` and teardown.
//
// The entry points that touch a calling process's memory are host-driven
// rather than run inside the kernel's own `mmap` and boundary dispatch for
// two reasons. The host grows a process's memory only after the kernel
// returns from `mmap`, so the new mapping cannot be populated from inside it.
// And the boundary sync must run before *every* syscall, including the ones
// the host completes without entering the kernel.
//
// Process byte transfer uses `host_proc_read_bytes` / `host_proc_write_bytes`.
// `host_proc_compare_bytes` adds a checked read-only comparison against a
// Rust-owned snapshot; it changes no boundary or backing-refresh obligation.

/// `SHM_RDONLY`. `crate::ipc`'s copy is private, and fork inheritance is the
/// only other site that must reproduce a guest's attach flags.

fn shared_mapping_errno(result: Result<(), Errno>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Number of kernel-owned shared mappings (SysV attachments plus kernel-file
/// `MAP_SHARED` mappings) one process holds.
///
/// The host caches "does this process hold any" per pid to keep its
/// syscall-boundary early-out, and refreshes it from here at every site that
/// can change it -- mmap, munmap, shmat, shmdt, fork, exec, teardown -- so the
/// cache is a predicate derived from this authority, never a second one.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_process_count(pid: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let count = table.sysv_mapping_count_for(pid) + table.mappings_for(pid).count();
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// Diagnostic export of a kernel built with the `shared-mapping-proof-verify`
/// feature: how many pulls a quiescence proof covered and a comparison then
/// confirmed (`runtime_core::memory::CleanStamp`). A proof a comparison
/// contradicts traps the kernel instead. Absent from a shipped kernel.
#[cfg(feature = "shared-mapping-proof-verify")]
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_proofs_verified() -> i64 {
    i64::try_from(runtime_core::memory::proofs_verified()).unwrap_or(i64::MAX)
}

/// Reconcile every kernel-owned shared mapping of one process at a syscall
/// boundary. `force` is one of `runtime_core::memory::sync_force`:
///
/// - `ENTRY` (3): the entry of a syscall. Kernel-owned files need nothing
///   here: the descriptor fence publishes a file's mappings before the
///   syscall touches its content, and completions deliver peers' stores.
///   SysV attachments and anonymous regions still synchronize.
/// - `COMPLETION` (0), and the retired `LEGACY_UNCHANGED` (2): the
///   completion of a syscall. Every other mapper of the process's files is
///   pulled and the process's stale mappings are refreshed before it resumes
///   ([`crate::memory::SharedMappingTable::sync_file_at_completion`]).
/// - `FORCED` (1), and any other value: a publication point where the
///   process must become current with no live peer -- `fork`, the `exec`
///   address-space preflight, teardown. Its own mappings are published and
///   every dirty kernel-file page persisted.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_sync_process(pid: u32, force: i32) -> i32 {
    use crate::memory::sync_force;
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let has_mappings = table.mappings_for(pid).next().is_some();
    if table.sysv_mapping_count_for(pid) == 0 && !has_mappings { return 0; }
    let mut io = WasmSharedMappingIo::for_table(table);
    let forced = !matches!(force, sync_force::ENTRY | sync_force::COMPLETION | sync_force::LEGACY_UNCHANGED);
    // A forced flush publishes the anonymous regions too.
    let files = if !has_mappings { Ok(()) }
        else if forced { table.flush_mappings(pid, 0, u64::MAX, &mut io) }
        else {
            let anonymous = table.sync_anonymous_from_process(pid, false, &mut io);
            if force == sync_force::ENTRY { anonymous }
            else { anonymous.and(table.sync_file_at_completion(pid, &mut io)) }
        };
    let sysv = if table.sync_sysv_from_process(pid, forced, &mut io) { Ok(()) } else { Err(Errno::EIO) };
    shared_mapping_errno(files.and(sysv))
}

/// Reconcile the anonymous shared regions of `pid`, whose Worker this is, at
/// the end of an in-thread call.
#[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
fn sync_anonymous_in_thread(pid: u32) -> Result<(), Errno> {
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.mappings_for(pid).next().is_none() { return Ok(()); }
    let mut io = WasmSharedMappingIo::for_table(table);
    table.sync_anonymous_from_process(pid, false, &mut io)
}

/// Start keeping a fresh anonymous `MAP_SHARED` region coherent across the
/// processes that will inherit it.
///
/// The host calls this after the kernel's `mmap` returned `addr` and after it
/// grew the process's memory to `memory_len`. Returns 0 or a negative errno;
/// `ENOMEM` when the region's bytes do not fit the kernel's I/O budget. The
/// host then unmaps the region and fails the `mmap`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_anonymous_track(
    pid: u32,
    addr: u64,
    len: u64,
    writable: i32,
    memory_len: u64,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let Ok(len) = usize::try_from(len) else {
        return -(Errno::EINVAL as i32);
    };
    if len == 0 || addr.checked_add(len as u64).is_none_or(|end| end > memory_len) {
        return -(Errno::EINVAL as i32);
    }
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let mut io = WasmSharedMappingIo::for_table(table);
    io.set_process_memory_len(pid, memory_len);
    shared_mapping_errno(table.track_anonymous_mapping(pid, addr, len, writable != 0, &mut io))
}

/// Start keeping a fresh `MAP_SHARED` mapping of a kernel-owned regular file
/// coherent, and populate it.
///
/// The host calls this after the kernel's `mmap` returned `addr` and after it
/// grew the process's memory to `memory_len`. Every existing observer of the
/// file publishes first, so the new mapping starts from the latest shared
/// state rather than from bytes a peer has not published yet. `writable` is
/// the mapping's `PROT_WRITE`; whether a later `mprotect` may add it is the
/// descriptor's access mode, recorded here because POSIX keeps the mapping
/// valid after the descriptor closes.
///
/// Returns 0 or a negative errno: `ENOTSUP` for a descriptor that is not a
/// kernel-owned regular file (the host owns those mappings), `EACCES` for an
/// access mode the mapping is not allowed, `EEXIST` if a mapping is already
/// tracked at `addr`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_file_track(
    pid: u32,
    addr: u64,
    fd: i32,
    len: u64,
    file_offset: u64,
    writable: i32,
    memory_len: u64,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let (handle, write_allowed) = {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        let Some(proc) = table.get(pid) else {
            return -(Errno::ESRCH as i32);
        };
        let Ok(entry) = proc.fd_table.get(fd) else {
            return -(Errno::EBADF as i32);
        };
        let Some(ofd) = proc.ofd_table.get(entry.ofd_ref.0) else {
            return -(Errno::EBADF as i32);
        };
        let Some(handle) =
            runtime_core::kernel_file_mapping::mapping_handle_for(ofd.file_type, ofd.host_handle)
        else {
            return -(Errno::ENOTSUP as i32);
        };
        let access = ofd.status_flags() & wasm_posix_shared::flags::O_ACCMODE;
        if access == wasm_posix_shared::flags::O_WRONLY {
            return -(Errno::EACCES as i32);
        }
        (handle, access == wasm_posix_shared::flags::O_RDWR)
    };
    if writable != 0 && !write_allowed {
        return -(Errno::EACCES as i32);
    }
    let Ok(len) = usize::try_from(len) else {
        return -(Errno::EINVAL as i32);
    };
    if len == 0 || addr.checked_add(len as u64).is_none_or(|end| end > memory_len) {
        return -(Errno::EINVAL as i32);
    }
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.mapping(pid, addr).is_some() {
        return -(Errno::EEXIST as i32);
    }
    let Some((prepared, prepared_handle)) = table.prepared_kernel_file_mapping(pid, addr) else {
        return -(Errno::EINVAL as i32);
    };
    if prepared_handle != handle || prepared.fd != fd || prepared.file_offset != file_offset
        || prepared.len != len || prepared.writable != (writable != 0) || prepared.write_allowed != write_allowed {
        return -(Errno::EINVAL as i32);
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    io.set_process_memory_len(pid, memory_len);
    shared_mapping_errno(table.commit_kernel_file_mapping(pid, addr, &mut io))
}

/// Publish the calling process's kernel-file mappings and persist the bytes
/// overlapping `[addr, addr + len)`: `msync`, and the publication that must
/// precede `munmap`, `mremap` and a `MAP_FIXED` replacement.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_flush(pid: u32, addr: u64, len: u64) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.mappings_for(pid).next().is_none() {
        return 0;
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    shared_mapping_errno(table.flush_mappings(pid, addr, len, &mut io))
}

/// The host's shared-mapping layer could not write a mapping's dirty bytes
/// back to a host-mounted file (identified by its `host_fstat` device and
/// inode, as the kernel identifies the file's open descriptions). Record the
/// loss in `/proc/kandelo/writeback_losses` and report it the way a kernel
/// file's writeback error is reported: every open description of the file
/// answers `EIO` once from its next `fsync`, `fdatasync` or `close`. `told_fd`
/// is the descriptor of `pid` whose current syscall already fails with `EIO`
/// for this failure (or -1); its description is not told twice. The host
/// reports the failure to the file's mappings (their next `msync`) itself.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_report_host_mapping_writeback_error(
    pid: u32,
    map_addr: u64,
    dev: u64,
    ino: u64,
    told_fd: i32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    runtime_core::writeback_loss::record_writeback_loss(pid, map_addr, "write failed");
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let told = (told_fd >= 0).then_some((pid, told_fd));
    runtime_core::writeback_loss::note_host_file_writeback_error(table, dev, ino, told);
    0
}

/// Stop tracking (or trim) every kernel-file mapping overlapping an unmapped
/// interval: `munmap`, a `MAP_FIXED` replacement, or a failed `mmap` rolled
/// back. A file whose last mapping goes is persisted and unpinned.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_unmap(pid: u32, addr: u64, len: u64) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.mappings_for(pid).next().is_none() {
        return 0;
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    let result = shared_mapping_errno(table.cleanup_mappings(pid, addr, len, &mut io));
    drop(_gkl);
    release_orphaned_ofd_locks();
    result
}

/// Move a kernel-file mapping for a successful `mremap`, re-seeding the new
/// interval from the file.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_remap(
    pid: u32,
    old_addr: u64,
    new_addr: u64,
    new_len: u64,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.mapping(pid, old_addr).is_none() {
        return 0;
    }
    let Ok(new_len) = usize::try_from(new_len) else {
        return -(Errno::EINVAL as i32);
    };
    let mut io = WasmSharedMappingIo::for_table(table);
    shared_mapping_errno(table.remap_mapping(pid, old_addr, new_addr, new_len, &mut io))
}

/// Check that an `mprotect` adding `PROT_WRITE` over `[addr, addr + len)` is
/// allowed for every kernel-file mapping it covers: the descriptor that
/// created each one must have been opened `O_RDWR`. Returns 0 or `-EACCES`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_prepare_write(pid: u32, addr: u64, len: u64) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    shared_mapping_errno(table.prepare_file_mappings_for_write(pid, addr, len))
}

/// Record a successful `mprotect` over kernel-file mappings. Only an upgrade
/// to writable changes anything; see
/// [`crate::memory::SharedMappingTable::update_mapping_protection`].
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_protect(
    pid: u32,
    addr: u64,
    len: u64,
    writable: i32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    table.update_mapping_protection(pid, addr, len, writable != 0);
    0
}

/// Start mirroring a freshly materialized SysV attachment, seeding the
/// process's mapped range from the segment's authoritative bytes.
///
/// Returns 0, or a negative errno. `-EEXIST` means an attachment is already
/// mirrored at that address, which is an internal coherence failure rather
/// than a retryable condition.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_sysv_track(
    pid: u32,
    addr: usize,
    seg_id: i32,
    size: u32,
    read_only: i32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    if size == 0 || seg_id < 0 {
        return -(Errno::EINVAL as i32);
    }
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if table.sysv_mapping(pid, addr as u64).is_some() {
        return -(Errno::EEXIST as i32);
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    shared_mapping_errno(table.track_sysv_mapping(
        pid,
        addr as u64,
        seg_id,
        size as usize,
        read_only != 0,
        &mut io,
    ))
}

/// Publish every current attachment of one segment before a new observer joins
/// it, so the newcomer starts from the latest shared state.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_sysv_sync_segment(seg_id: i32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let mut io = WasmSharedMappingIo::for_table(table);
    table.sync_sysv_segment_from_attached(seg_id, &mut io);
    0
}

/// Check one attachment's mirror against the attachment record the caller
/// resolved, without mutating anything.
///
/// `shmdt` resolves the record, publishes, detaches, and only then forgets the
/// mirror, so that a failed detach leaves a mirrored attachment rather than an
/// attachment nobody is reconciling. That order needs a publish step separate
/// from the drop.
///
/// A divergence between the two in-kernel authorities is reported as `EIO`
/// rather than papered over: it means the byte mirror cannot be published for
/// an attachment the caller is about to release.
fn sysv_mirror_matches(
    table: &crate::memory::SharedMappingTable,
    pid: u32,
    addr: usize,
    expect_seg_id: i32,
    expect_size: u32,
) -> bool {
    let Some(mapping) = table.sysv_mapping(pid, addr as u64) else {
        return false;
    };
    expect_seg_id >= 0
        && expect_size != 0
        && mapping.seg_id == expect_seg_id
        && mapping.size == expect_size as usize
}

/// Publish one attachment's writes into its segment and import the
/// authoritative result, leaving the mirror in place.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_sysv_publish_mapping(
    pid: u32,
    addr: usize,
    expect_seg_id: i32,
    expect_size: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if !sysv_mirror_matches(table, pid, addr, expect_seg_id, expect_size) {
        return -(Errno::EIO as i32);
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    if table.sync_sysv_mapping(pid, addr as u64, &mut io) {
        0
    } else {
        -(Errno::EIO as i32)
    }
}

/// Stop mirroring one attachment.
///
/// The kernel's own attachment record is a separate authority; this never
/// detaches. Callers reach here after a successful `shmdt`, or while unwinding
/// a `shmat` whose later steps failed.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_sysv_drop_mapping(
    pid: u32,
    addr: usize,
    expect_seg_id: i32,
    expect_size: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    if !sysv_mirror_matches(table, pid, addr, expect_seg_id, expect_size) {
        return -(Errno::EIO as i32);
    }
    if table.drop_sysv_mapping(pid, addr as u64) {
        0
    } else {
        -(Errno::EIO as i32)
    }
}

/// Drop every kernel-owned shared mapping of a process.
///
/// `publish` forces a final publication first. `detach` also releases the
/// kernel's own SysV attachment records, which is what an ordinary teardown
/// wants; `exec` passes 0 because its commit already drained them, and
/// repeating the detach would release a different same-segment attachment.
///
/// A failed detach stops the release and leaves the mirror intact, reporting
/// the errno. Dropping the mirror after a detach that could not be proven
/// would discard the only record of an attachment the kernel still holds, and
/// nothing could reclaim it afterwards. The caller treats the refusal as
/// fatal, which is what it is: a process is being torn down and its attachment
/// accounting cannot be settled.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_release_process(
    pid: u32,
    publish: i32,
    detach: i32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let mut io = WasmSharedMappingIo::for_table(table);
    if publish != 0 {
        table.sync_sysv_from_process(pid, true, &mut io);
    }
    if detach != 0 {
        for (addr, _, _, _) in table.sysv_attachments_for(pid) {
            if let Err(e) = ipc_shmdt_addr(pid, addr as usize, false) {
                return -(e as i32);
            }
        }
    }
    table.release_all_for_process(pid, publish != 0, &mut io);
    drop(_gkl);
    release_orphaned_ofd_locks();
    0
}

/// The kernel's live SysV attachment accounting, for the inheritance
/// transaction in [`crate::memory::SharedMappingTable`].
///
/// Everything here is an existing in-kernel operation; the trait exists so the
/// transaction and its rollback live where they can be unit-tested.
struct WasmSysvAttachmentOps;

impl crate::memory::SysvAttachmentOps for WasmSysvAttachmentOps {
    fn attach(&mut self, pid: u32, seg_id: i32, _read_only: bool) -> Result<usize, Errno> {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        table.validate_legacy_mapping_backend(pid)?;
        let ipc = unsafe { crate::ipc::global_ipc_table() };
        let size = ipc.inherit_shm_attachment(seg_id, pid)?;
        Ok(size as usize)
    }

    fn record(&mut self, pid: u32, addr: u64, seg_id: i32, size: usize) -> Result<(), Errno> {
        let size = u32::try_from(size).map_err(|_| Errno::EOVERFLOW)?;
        let addr = usize::try_from(addr).map_err(|_| Errno::EOVERFLOW)?;
        ipc_record_shm_mapping(pid, addr, seg_id, size, true)
    }

    fn detach_segment(&mut self, pid: u32, seg_id: i32) {
        let ipc = unsafe { crate::ipc::global_ipc_table() };
        let _ = ipc.shmdt(seg_id, pid);
    }

    fn detach_addr(&mut self, pid: u32, addr: u64) -> Result<(), Errno> {
        let addr = usize::try_from(addr).map_err(|_| Errno::EOVERFLOW)?;
        ipc_shmdt_addr(pid, addr, false)
    }
}

/// Give a forked child its parent's kernel-owned shared mappings, atomically:
/// SysV attachments (the kernel's attachment records and the byte mirror
/// together) and kernel-file mappings (a backing reference each, seeded with
/// the file's current bytes).
///
/// One entry point covers both authorities on purpose. The attachment records
/// (`nattch`, `Process::shm_mappings`) and the byte mirror must commit or roll
/// back together, and the parent's mappings live in the kernel, so splitting
/// this across host calls would mean exporting them back to the host to drive
/// a transaction the kernel can run itself. The transaction and its rollback
/// live in [`crate::memory::SharedMappingTable::inherit_sysv_attachments`],
/// where they can be unit-tested.
///
/// `child_memory_len` is the child's committed linear-memory length. It is an
/// argument rather than an import because guest memory length belongs to a
/// `WebAssembly.Memory` the kernel holds no handle to, and the caller is
/// holding the value already.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shared_mapping_inherit(
    parent_pid: u32,
    child_pid: u32,
    child_memory_len: u64,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let mut io = WasmSharedMappingIo::for_table(table);
    io.set_process_memory_len(child_pid, child_memory_len);
    shared_mapping_errno(table.inherit_sysv_attachments(
        parent_pid,
        child_pid,
        &mut WasmSysvAttachmentOps,
        &mut io,
    ))
}

/// Byte size of the target musl `struct semid_ds`.
///
/// `pointer_width` is the caller process width in bytes, not the kernel Wasm
/// width: one kernel may serve wasm32 and wasm64 processes. wasm32 uses its
/// time64 ILP32 layout; wasm64 uses the LP64 layout. The host queries this
/// before validating or allocating the IPC_STAT transfer.
pub fn kernel_semid_ds_bytes(pointer_width: u32) -> i32 {
    match crate::ipc_wire::semid_ds_size(pointer_width) {
        Ok(size) => size as i32,
        Err(error) => -(error as i32),
    }
}

/// Byte size of the target musl `struct msqid_ds`.
pub fn kernel_msqid_ds_bytes(pointer_width: u32) -> i32 {
    match crate::ipc_wire::msqid_ds_size(pointer_width) {
        Ok(size) => size as i32,
        Err(error) => -(error as i32),
    }
}

/// Byte size of the target musl `struct shmid_ds`.
pub fn kernel_shmid_ds_bytes(pointer_width: u32) -> i32 {
    match crate::ipc_wire::shmid_ds_size(pointer_width) {
        Ok(size) => size as i32,
        Err(error) => -(error as i32),
    }
}

/// Return the exact kernel-owned array size used by semctl GETALL/SETALL.
///
/// The host validates the caller range against this value before moving any
/// bytes into or out of kernel scratch. Permission checking happens here so
/// the sizing preflight cannot disclose metadata the command itself could not
/// access. PID and TID are explicit because a sizing query must not install or
/// consume the one-shot ambient binding reserved for `kernel_handle_channel`.
pub fn kernel_semctl_array_bytes(pid: u32, tid: u32, semid: i32, cmd: i32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Err(error) = table.validate_task(pid, tid) {
        return -(error as i32);
    }
    let (uid, gid) = match table.get(pid) {
        Some(process) => (process.effective_uid(), process.effective_gid()),
        None => return -(Errno::ESRCH as i32),
    };
    let ipc = unsafe { crate::ipc::global_ipc_table() };
    match ipc.semctl_array_bytes(semid, cmd & !0x100, uid, gid) {
        Ok(bytes) => i32::try_from(bytes).unwrap_or(-(Errno::EOVERFLOW as i32)),
        Err(error) => -(error as i32),
    }
}

// ---------------------------------------------------------------------------
// POSIX mqueue kernel exports
// ---------------------------------------------------------------------------

fn queue_mqueue_signal_notification(
    process_table: &mut crate::process_table::ProcessTable,
    notification: crate::mqueue::MqNotification,
    sender_pid: u32,
    sender_uid: u32,
) -> bool {
    const SI_MESGQ: i32 = -3;

    if notification.signo == 0 {
        return false;
    }
    let Some(target) = process_table.get_mut(notification.pid) else {
        return false;
    };
    target.raise_signal_with_metadata(
        notification.signo,
        notification.value_bits,
        SI_MESGQ,
        sender_pid,
        sender_uid,
    )
}

/// Drain pending mqueue notification. Writes (pid: u32, signo: u32) to out_ptr.
///
/// The signal and its full-width `sigev_value` have already been queued in
/// Rust. This detached record gives the host only the process/signum needed to
/// wake blocked work; it must not synthesize a second signal.
/// Returns 1 if a notification was pending, 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_mq_drain_notification(out_ptr: *mut u8, out_capacity: u32) -> i32 {
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if out_capacity != wasm_posix_shared::kernel_scratch_wire::MQUEUE_NOTIFICATION_BYTES {
        return -(Errno::EINVAL as i32);
    }
    let table = unsafe { crate::mqueue::global_mqueue_table() };
    match table.take_pending_notification() {
        Some(notif) => {
            let pid_bytes = notif.pid.to_le_bytes();
            let signo_bytes = notif.signo.to_le_bytes();
            unsafe {
                for i in 0..4 {
                    *out_ptr.add(i) = pid_bytes[i];
                }
                for i in 0..4 {
                    *out_ptr.add(4 + i) = signo_bytes[i];
                }
            }
            1
        }
        None => 0,
    }
}

/// Open a file. Returns fd (>= 0) on success, or negative errno on error.
pub fn kernel_open(path_ptr: *const u8, path_len: u32, flags: u32, mode: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_open(proc, &mut host, path, flags, mode) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// mknod — create a regular file node.
/// Only supports S_IFREG (regular files). Creates an empty file via open+close.
fn kernel_mknod(path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    use wasm_posix_shared::flags::{O_CREAT, O_EXCL, O_WRONLY};
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let flags = O_CREAT | O_EXCL | O_WRONLY;
    match syscalls::sys_open(proc, &mut host, path, flags, mode) {
        Ok(fd) => {
            let _ =
                syscalls::sys_close_implicit_with_locks(proc, advisory_locks, &mut host, fd);
            0
        }
        Err(e) => -(e as i32),
    }
}

/// mkfifo / mknod(S_IFIFO) — create a named FIFO (real pipe semantics).
fn kernel_mkfifo(path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    let (_gkl, proc) = unsafe { get_process() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    match syscalls::sys_mkfifo(proc, &mut host, path, mode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// mkfifoat / mknodat(S_IFIFO) — create a named FIFO relative to a directory fd.
fn kernel_mkfifoat(dirfd: i32, path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    let (_gkl, proc) = unsafe { get_process() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    match syscalls::sys_mkfifoat(proc, &mut host, dirfd, path, mode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// mknodat — create a regular file node relative to directory fd.
fn kernel_mknodat(dirfd: i32, path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    use wasm_posix_shared::flags::{O_CREAT, O_EXCL, O_WRONLY};
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let flags = O_CREAT | O_EXCL | O_WRONLY;
    match syscalls::sys_openat(proc, &mut host, dirfd, path, flags, mode) {
        Ok(fd) => {
            let _ =
                syscalls::sys_close_implicit_with_locks(proc, advisory_locks, &mut host, fd);
            0
        }
        Err(e) => -(e as i32),
    }
}

/// Close a file descriptor. Returns 0 on success, or negative errno on error.
pub fn kernel_close(fd: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_close_with_locks(proc, advisory_locks, &mut host, fd) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Read into one already-proven live channel slice.
///
/// WHY: this adapter is private so no host can supply a bare kernel pointer
/// without the channel dispatcher first proving the allocation and extent.
fn channel_read(fd: i32, buf: &mut [u8]) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_read(proc, &mut host, fd, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Write from one already-proven live channel slice.
fn channel_write(fd: i32, buf: &[u8]) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = syscalls::sys_write(proc, &mut host, fd, buf);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    errno_encoded(result)
}

/// Seek within a file. The 64-bit offset is passed as two 32-bit halves
/// because some Wasm host bindings lack native i64 support.
/// Returns the new offset (i64) or negative errno (i64).
pub fn kernel_lseek(fd: i32, offset_lo: u32, offset_hi: i32, whence: u32) -> i64 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let offset = ((offset_hi as i64) << 32) | (offset_lo as u64 as i64);
    let result = match syscalls::sys_lseek(proc, &mut host, fd, offset, whence) {
        Ok(pos) => pos,
        Err(e) => -(e as i64),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Positioned read into one already-proven live channel slice.
fn channel_pread(fd: i32, buf: &mut [u8], offset: i64) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_pread(proc, &mut host, fd, buf, offset) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Positioned write from one already-proven live channel slice.
fn channel_pwrite(fd: i32, buf: &[u8], offset: i64) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_pwrite(proc, &mut host, fd, buf, offset) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

fn execute_transfer_io_for_task(
    pid: u32,
    tid: u32,
    original_syscall: u32,
    fd: i32,
    offset: i64,
    bytes: &mut [u8],
    retry_token: i64,
) -> Result<usize, Errno> {
    use crate::transfer::TransferIoOperation;

    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.bind_current_tid(pid, tid)?;
    let activation = (|| {
        crate::blocked_retry::BlockingRetryOperation::from_syscall(original_syscall)?;
        let proc = table.current_process().ok_or(Errno::ESRCH)?;
        proc.blocked_retries
            .begin_host_dispatch(pid, tid, original_syscall, retry_token)
    })();
    if let Err(error) = activation {
        table.clear_current_tid_binding();
        return Err(error);
    }

    // WHY: bind_current_tid installs the same exact-task context consumed by
    // ordinary channel dispatch. write_operation_budget, directed signals,
    // and SCM_RIGHTS cleanup must see the actual issuing TID, not ambient
    // state from the preceding mailbox.
    // A large `write()` reaches the same `sys_write` as the channel-sized one,
    // so a refused AF_UNIX datagram owes the same machine-wide retry here.
    // Buffer size must not change which peers a socket can reach.
    let result = (|| {
        let (proc, advisory_locks) = table
            .current_process_and_advisory_locks()
            .ok_or(Errno::ESRCH)?;
        let mut host = WasmHostIO;
        let mut result = match crate::transfer::io_operation_for_syscall(original_syscall) {
            Ok(TransferIoOperation::Read) => syscalls::sys_read(proc, &mut host, fd, bytes),
            Ok(TransferIoOperation::Write) => syscalls::sys_write(proc, &mut host, fd, bytes),
            Ok(TransferIoOperation::Pread) => {
                syscalls::sys_pread(proc, &mut host, fd, bytes, offset)
            }
            Ok(TransferIoOperation::Pwrite) => {
                syscalls::sys_pwrite(proc, &mut host, fd, bytes, offset)
            }
            Err(error) => Err(error),
        };
        if result == Err(Errno::EAGAIN) {
            if let Err(error) = syscalls::ensure_blocking_retry_ofd_binding(
                proc,
                advisory_locks,
                &mut host,
                tid,
                original_syscall,
                fd,
                None,
            ) {
                result = Err(error);
            }
        }
        proc.blocked_retries.clear_active();
        proc.blocked_retries.clear_dispatch();
        syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
        let _ = deliver_pending_signals_for_tid_with_locks(proc, advisory_locks, &mut host, tid);
        result
    })();
    // All ordinary success and errno paths consume this one-shot task
    // authority. A host-import exception traps the Wasm call before cleanup;
    // the host must terminate that failed kernel instance, just as it must not
    // reuse the transfer's irrecoverable Executing token.
    table.clear_current_tid_binding();
    result
}

/// Execute a bounded batch. i32::MIN means pending, not a guest errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_entropy_read_step(pid: u32, tid: u32, token: i64, interrupted: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Err(error) = table.bind_current_tid(pid, tid) { return -(error as i32); }
    let result: Result<i32, Errno> = (|| {
        let (proc, locks) = table.current_process_and_advisory_locks().ok_or(Errno::ESRCH)?;
        let mut batch = proc.entropy_reads.take(tid, token)?;
        let result = batch.step(proc, &mut WasmHostIO, interrupted != 0);
        if result == crate::entropy_read::ENTROPY_READ_PENDING { proc.entropy_reads.put_back(batch); }
        let _ = deliver_pending_signals_for_tid_with_locks(proc, locks, &mut WasmHostIO, tid);
        Ok(result)
    })();
    table.clear_current_tid_binding();
    result.unwrap_or_else(|error| -(error as i32))
}

/// Idempotent retirement may target an exited/replaced task, but never calls
/// host code or accesses that task's former address space.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_entropy_read_cancel(pid: u32, tid: u32, token: i64) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get_mut(pid) { let _ = proc.entropy_reads.take(tid, token); }
    0
}

/// Execute one large scalar or vector I/O operation against a Reserved token.
///
/// Vector syscall numbers deliberately map to exactly one scalar kernel
/// operation because the host has already flattened their iovecs into the
/// reservation. The return is a non-negative byte count or negated errno.
///
/// WHY: this token-only call is a narrowly trusted host-adapter boundary. It
/// carries no raw pointer; the active transfer-region lease remains the sole
/// authority for the Rust-owned allocation.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_transfer_io_execute(
    pid: u32,
    tid: u32,
    token: i64,
    length: usize,
    original_syscall: u32,
    fd: i32,
    offset: i64,
    retry_token: i64,
) -> i32 {
    match crate::transfer::execute_transfer_with(token, length, |bytes| {
        execute_transfer_io_for_task(pid, tid, original_syscall, fd, offset, bytes, retry_token)
    }) {
        Ok(length) => length as i32,
        Err(error) => -(error as i32),
    }
}

/// Execute one complete widened channel in a token-owned Rust allocation.
///
/// The export accepts no pointer or host-supplied capacity. Reserved →
/// Executing atomically yields the Vec's own initialized base and length, and
/// the transfer mutex is released before task binding, syscall dispatch, or
/// any host import. A return value of zero means only that the transport
/// completed; the syscall's exact result and errno are authoritative in the
/// channel header.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_transfer_channel_execute(
    pid: u32,
    tid: u32,
    token: i64,
    retry_token: i64,
) -> i32 {
    use wasm_posix_shared::channel::MIN_CHANNEL_SIZE;

    match crate::transfer::execute_channel_transfer_with(token, |bytes| {
        if bytes.len() < MIN_CHANNEL_SIZE {
            return Err(Errno::EINVAL);
        }

        let _gkl = GklGuard::acquire();
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        table.bind_current_tid(pid, tid)?;

        // handle_owned_channel_allocation consumes the exact binding and runs
        // the same SCM_RIGHTS cleanup boundary as the ordinary channel.
        let _syscall_mirror = handle_owned_channel_allocation::<false>(
            bytes.as_mut_ptr() as usize,
            bytes.len(),
            pid,
            retry_token,
            ChannelTransport::Raw,
        );
        Ok(())
    }) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Duplicate a file descriptor. Returns new fd (>= 0) or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_dup(fd: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_dup(proc, fd) {
        Ok(new_fd) => new_fd,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Duplicate a file descriptor to a specific target fd.
/// Returns newfd (>= 0) or negative errno.
pub fn kernel_dup2(oldfd: i32, newfd: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_dup2_with_locks(proc, advisory_locks, &mut host, oldfd, newfd)
    {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a pipe. Writes [read_fd, write_fd] to the pointer.
/// Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe(fildes_ptr: *mut i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_pipe(proc) {
        Ok((read_fd, write_fd)) => {
            unsafe {
                *fildes_ptr = read_fd;
                *fildes_ptr.add(1) = write_fd;
            }
            0
        }
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Duplicate a file descriptor to a specific target fd with flags.
/// Returns newfd (>= 0) or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_dup3(oldfd: i32, newfd: i32, flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result =
        match syscalls::sys_dup3_with_locks(proc, advisory_locks, &mut host, oldfd, newfd, flags) {
            Ok(fd) => fd,
            Err(e) => -(e as i32),
        };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a pipe with flags. Writes [read_fd, write_fd] to the pointer.
/// Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe2(flags: u32, fd_ptr: *mut i32, fd_capacity: u32) -> i32 {
    if fd_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if fd_capacity != wasm_posix_shared::kernel_scratch_wire::FD_PAIR_BYTES {
        return -(Errno::EINVAL as i32);
    }
    if (fd_ptr as usize) % core::mem::align_of::<i32>() != 0 {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_pipe2(proc, flags) {
        Ok((r, w)) => {
            unsafe {
                *fd_ptr = r;
                *fd_ptr.add(1) = w;
            }
            0
        }
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create an eventfd file descriptor.
/// Returns fd (>= 0) on success, or negative errno on error.
pub fn kernel_eventfd2(initval: u32, flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_eventfd2(proc, initval, flags) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create an epoll instance.
/// Returns fd (>= 0) on success, or negative errno on error.
pub fn kernel_epoll_create1(flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_epoll_create1(proc, flags) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Modify an epoll interest list.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_epoll_ctl(epfd: i32, op: i32, fd: i32, event_ptr: *const u8) -> i32 {
    // The event pointer is declared nullable because `EPOLL_CTL_DEL` ignores
    // it. The operations that DO read it treat a null as `EFAULT`, matching
    // Linux; accepting it as `events = 0, data = 0` would silently register an
    // interest that can never report anything. Which operations read it is a
    // syscall semantic, so `runtime-core` owns and tests that predicate.
    //
    // Checked before taking the process lock, as `kernel_setgroups` does: an
    // argument fault is decidable from the arguments alone.
    if event_ptr.is_null() && syscalls::epoll_ctl_reads_event(op) {
        return -(Errno::EFAULT as i32);
    }

    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let (events, data) = if syscalls::epoll_ctl_reads_event(op) {
        // The shared record is compiler-checked against both Kandelo musl
        // targets: 16-byte stride, with data at offset 8.
        let event = unsafe {
            core::ptr::read_unaligned(event_ptr.cast::<wasm_posix_shared::WasmEpollEvent>())
        };
        (event.events, event.data)
    } else {
        (0u32, 0u64)
    };

    let result = match syscalls::sys_epoll_ctl(proc, epfd, op, fd, events, data) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// One attempt of an in-thread `epoll_wait` (`wasm_api/direct.rs`), which has
/// no signal mask and sleeps in its own Worker. Only the direct entry sends
/// this call as guest I/O.
#[cfg(feature = "direct-entry")]
fn direct_epoll_wait(args: &[i64; 6]) -> i32 {
    let (_gkl, proc, mut peers, locks) = unsafe { get_process_peers_and_locks() };
    let task = channel_guest_task(proc);
    let mut host = WasmHostIO;
    let result = crate::wait_epoll::Request::attempt_unparked(
        proc, &mut peers, &mut host, task,
        args[0] as i32, args[1] as u32 as u64, args[2] as i32, args[3] as i32,
    );
    deliver_pending_signals_with_locks(proc, locks, &mut host);
    result.unwrap_or_else(|error| -(error as i32))
}

/// Dispatch epoll with caller addresses, so a park retains no scratch memory.
fn channel_epoll_pwait(
    fd: i32, events: u64, capacity: i32, timeout_ms: i32, mask: u64, mask_size: u64,
) -> i32 {
    let (_gkl, proc, mut peers, locks) = unsafe { get_process_peers_and_locks() };
    let task = channel_guest_task(proc);
    let mut host = WasmHostIO;
    let outcome = (|| {
        let bits = u32::from(task.pointer_width) * 8;
        let events = channel_scalar::process_size_for_pointer_bits(events, bits).ok_or(Errno::EFAULT)?;
        let mask = channel_scalar::process_size_for_pointer_bits(mask, bits).ok_or(Errno::EFAULT)?;
        crate::wait_epoll::Request::start(proc, &mut peers, &mut host, task,
            fd, events, capacity, timeout_ms, mask, mask_size)
    })();
    let result = report_park(outcome);
    deliver_pending_signals_with_locks(proc, locks, &mut host);
    result
}

/// Create a timerfd.
pub fn kernel_timerfd_create(clock_id: u32, flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_timerfd_create(proc, clock_id, flags) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set or disarm a timerfd timer.
/// new_value_ptr points to itimerspec (32 bytes: interval_sec, interval_nsec, value_sec, value_nsec).
/// old_value_ptr (if non-null) receives the old itimerspec.
pub fn kernel_timerfd_settime(
    fd: i32,
    flags: u32,
    new_ptr: *const u8,
    old_ptr: *mut u8,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    // Read itimerspec: { it_interval: { tv_sec, tv_nsec }, it_value: { tv_sec, tv_nsec } }
    // On wasm32: each field is i64, so 4 x 8 = 32 bytes total
    let (isec, insec, vsec, vnsec) = unsafe {
        let isec = core::ptr::read_unaligned(new_ptr as *const i64);
        let insec = core::ptr::read_unaligned(new_ptr.add(8) as *const i64);
        let vsec = core::ptr::read_unaligned(new_ptr.add(16) as *const i64);
        let vnsec = core::ptr::read_unaligned(new_ptr.add(24) as *const i64);
        (isec, insec, vsec, vnsec)
    };

    let result =
        match syscalls::sys_timerfd_settime(proc, &mut host, fd, flags, isec, insec, vsec, vnsec) {
            Ok((oisec, oinsec, ovsec, ovnsec)) => {
                if !old_ptr.is_null() {
                    unsafe {
                        core::ptr::write_unaligned(old_ptr as *mut i64, oisec);
                        core::ptr::write_unaligned(old_ptr.add(8) as *mut i64, oinsec);
                        core::ptr::write_unaligned(old_ptr.add(16) as *mut i64, ovsec);
                        core::ptr::write_unaligned(old_ptr.add(24) as *mut i64, ovnsec);
                    }
                }
                0
            }
            Err(e) => -(e as i32),
        };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the remaining time of a timerfd timer.
pub fn kernel_timerfd_gettime(fd: i32, cur_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    let result = match syscalls::sys_timerfd_gettime(proc, &mut host, fd) {
        Ok((isec, insec, vsec, vnsec)) => {
            unsafe {
                core::ptr::write_unaligned(cur_ptr as *mut i64, isec);
                core::ptr::write_unaligned(cur_ptr.add(8) as *mut i64, insec);
                core::ptr::write_unaligned(cur_ptr.add(16) as *mut i64, vsec);
                core::ptr::write_unaligned(cur_ptr.add(24) as *mut i64, vnsec);
            }
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create or update a signalfd.
pub fn kernel_signalfd4(
    fd: i32,
    mask_ptr: *const u8,
    sigsetsize: usize,
    flags: u32,
) -> i32 {
    if sigsetsize != core::mem::size_of::<u64>() {
        return -(Errno::EINVAL as i32);
    }
    if mask_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };

    // The descriptor lends exactly one checked sigset word. Use an unaligned
    // read so the Rust access contract does not silently demand more from the
    // scratch allocator than the eight bytes declared by the host.
    let mask = unsafe { core::ptr::read_unaligned(mask_ptr.cast::<u64>()) };

    let result = match syscalls::sys_signalfd4(proc, fd, mask, flags) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

fn write_process_stat(stat_ptr: *mut u8, stat: &WasmStat) -> Result<(), Errno> {
    if stat_ptr.is_null() {
        return Err(Errno::EFAULT);
    }
    let bytes = unsafe {
        slice::from_raw_parts_mut(
            stat_ptr,
            wasm_posix_shared::process_layout::stat::SIZE as usize,
        )
    };
    crate::process_wire::write_stat(bytes, stat)
}

/// Get file status. Writes a complete native musl `struct kstat`.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_fstat(fd: i32, stat_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_fstat(proc, &mut host, fd) {
        Ok(stat) => match write_process_stat(stat_ptr, &stat) {
            Ok(()) => 0,
            Err(error) => -(error as i32),
        },
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fcntl operations. Returns result (>= 0) or negative errno.
pub fn kernel_fcntl(fd: i32, cmd: u32, arg: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_fcntl(proc, fd, cmd, arg) {
        Ok(val) => val,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}



/// Stat a file by path. Writes a complete native musl `struct kstat`.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_stat(path_ptr: *const u8, path_len: u32, stat_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_stat(proc, &mut host, path) {
        Ok(stat) => match write_process_stat(stat_ptr, &stat) {
            Ok(()) => 0,
            Err(error) => -(error as i32),
        },
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Lstat a file by path (does not follow symlinks). Writes native `kstat`.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_lstat(path_ptr: *const u8, path_len: u32, stat_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_lstat(proc, &mut host, path) {
        Ok(stat) => match write_process_stat(stat_ptr, &stat) {
            Ok(()) => 0,
            Err(error) => -(error as i32),
        },
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// One extended-attribute operation and its buffer; see `crate::xattr`.
enum KernelXattrOp<'a> {
    Get(&'a mut [u8]),
    Set { value: &'a [u8], flags: u32 },
    List(&'a mut [u8]),
    Remove,
}

/// Run an xattr call on a path (`Some((ptr, len, follow))`) or on `fd`.
fn kernel_xattr(
    op: KernelXattrOp<'_>,
    path: Option<(*const u8, u32, bool)>,
    fd: i32,
    name: Option<(*const u8, u32)>,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let target = match path {
        Some((pointer, length, follow)) => crate::xattr::XattrTarget::Path {
            path: unsafe { slice::from_raw_parts(pointer, length as usize) },
            follow,
        },
        None => crate::xattr::XattrTarget::Fd(fd),
    };
    let name: &[u8] = match name {
        Some((pointer, length)) => unsafe { slice::from_raw_parts(pointer, length as usize) },
        None => &[],
    };
    let result = match op {
        KernelXattrOp::Get(value) => crate::xattr::sys_getxattr(proc, &mut host, target, name, value)
            .map(|size| size as i32),
        KernelXattrOp::Set { value, flags } => {
            crate::xattr::sys_setxattr(proc, &mut host, target, name, value, flags).map(|()| 0)
        }
        KernelXattrOp::List(list) => {
            crate::xattr::sys_listxattr(proc, &mut host, target, list).map(|size| size as i32)
        }
        KernelXattrOp::Remove => {
            crate::xattr::sys_removexattr(proc, &mut host, target, name).map(|()| 0)
        }
    };
    let result = result.unwrap_or_else(|error| -(error as i32));
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a directory. Returns 0 on success, or negative errno on error.
pub fn kernel_mkdir(path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_mkdir(proc, &mut host, path, mode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Remove a directory. Returns 0 on success, or negative errno on error.
pub fn kernel_rmdir(path_ptr: *const u8, path_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_rmdir(proc, &mut host, path) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Unlink (delete) a file. Returns 0 on success, or negative errno on error.
pub fn kernel_unlink(path_ptr: *const u8, path_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_unlink(proc, &mut host, path) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Rename a file. Returns 0 on success, or negative errno on error.
pub fn kernel_rename(
    old_ptr: *const u8,
    old_len: u32,
    new_ptr: *const u8,
    new_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let oldpath = unsafe { slice::from_raw_parts(old_ptr, old_len as usize) };
    let newpath = unsafe { slice::from_raw_parts(new_ptr, new_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_rename(proc, &mut host, oldpath, newpath) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a hard link. Returns 0 on success, or negative errno on error.
pub fn kernel_link(
    old_ptr: *const u8,
    old_len: u32,
    new_ptr: *const u8,
    new_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let oldpath = unsafe { slice::from_raw_parts(old_ptr, old_len as usize) };
    let newpath = unsafe { slice::from_raw_parts(new_ptr, new_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_link(proc, &mut host, oldpath, newpath) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a symbolic link. Returns 0 on success, or negative errno on error.
pub fn kernel_symlink(
    target_ptr: *const u8,
    target_len: u32,
    link_ptr: *const u8,
    link_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let target = unsafe { slice::from_raw_parts(target_ptr, target_len as usize) };
    let linkpath = unsafe { slice::from_raw_parts(link_ptr, link_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_symlink(proc, &mut host, target, linkpath) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Read a symbolic link. Returns bytes read (>= 0) or negative errno.
pub fn kernel_readlink(
    path_ptr: *const u8,
    path_len: u32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_readlink(proc, &mut host, path, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change file permissions. Returns 0 on success, or negative errno on error.
pub fn kernel_chmod(path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_chmod(proc, &mut host, path, mode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change file ownership. Returns 0 on success, or negative errno on error.
pub fn kernel_chown(path_ptr: *const u8, path_len: u32, uid: u32, gid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_chown(proc, &mut host, path, uid, gid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change symlink ownership without following the final link.
fn kernel_lchown(path_ptr: *const u8, path_len: u32, uid: u32, gid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_lchown(proc, &mut host, path, uid, gid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Check file accessibility. Returns 0 on success, or negative errno on error.
pub fn kernel_access(path_ptr: *const u8, path_len: u32, amode: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_access(proc, &mut host, path, amode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change working directory. Returns 0 on success, or negative errno on error.
pub fn kernel_chdir(path_ptr: *const u8, path_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_chdir(proc, &mut host, path) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change directory by file descriptor. Returns 0 or negative errno.
pub fn kernel_fchdir(fd: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_fchdir(proc, fd) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get current working directory. Returns length written (>= 0) or negative errno.
pub fn kernel_getcwd(buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_getcwd(proc, &mut host, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Open a directory for reading. Returns dir handle (>= 0) or negative errno.
pub fn kernel_opendir(path_ptr: *const u8, path_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_opendir(proc, &mut host, path) {
        Ok(dh) => dh,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Read next directory entry. Returns 1 if entry read, 0 if end, or negative errno.
pub fn kernel_readdir(
    dir_handle: i32,
    dirent_ptr: *mut u8,
    name_ptr: *mut u8,
    name_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let dirent_buf =
        unsafe { slice::from_raw_parts_mut(dirent_ptr, core::mem::size_of::<WasmDirent>()) };
    let name_buf = unsafe { slice::from_raw_parts_mut(name_ptr, name_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_readdir(proc, &mut host, dir_handle, dirent_buf, name_buf) {
        Ok(n) => n,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Close a directory stream. Returns 0 on success, or negative errno on error.
pub fn kernel_closedir(dir_handle: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_closedir(proc, &mut host, dir_handle) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Read directory entries in linux_dirent64 format. Returns bytes written or negative errno.
pub fn kernel_getdents64(fd: i32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_getdents64(proc, &mut host, fd, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the process ID.
pub fn kernel_getpid() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_getpid(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the parent process ID.
pub fn kernel_getppid() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_getppid(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the real user ID.
pub fn kernel_getuid() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_getuid(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the effective user ID.
pub fn kernel_geteuid() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_geteuid(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the real group ID.
pub fn kernel_getgid() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_getgid(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the effective group ID.
pub fn kernel_getegid() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_getegid(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the process group ID.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_getpgrp() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_getpgrp(proc);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set the process group ID. Returns 0 on success, or negative errno.
///
/// POSIX: a process may join only a group that already exists in the
/// caller's session, unless the group is its own new one (pgid == pid).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_setpgid(pid: u32, pgid: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let caller_pid = table.current_pid();
    let effective_pid = if pid == 0 { caller_pid } else { pid };
    if (pgid as i32) < 0 {
        return -(Errno::EINVAL as i32);
    }
    let new_pgid = if pgid == 0 { effective_pid } else { pgid };
    let caller_sid = match table.get(caller_pid) {
        Some(caller) => caller.sid,
        None => return -(Errno::ESRCH as i32),
    };
    let joins_missing_group =
        new_pgid != effective_pid && !table.process_group_in_session(new_pgid, caller_sid);
    if effective_pid == caller_pid {
        match table.current_process_and_advisory_locks() {
            Some((proc, advisory_locks)) => {
                let result = if proc.is_session_leader {
                    -(Errno::EPERM as i32)
                } else if joins_missing_group {
                    -(Errno::EPERM as i32)
                } else {
                    match syscalls::sys_setpgid(proc, pid, pgid) {
                        Ok(()) => 0,
                        Err(e) => -(e as i32),
                    }
                };
                let mut host = WasmHostIO;
                deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
                result
            }
            None => -(Errno::ESRCH as i32),
        }
    } else {
        match table.get_mut(effective_pid) {
            Some(target) => {
                // POSIX: can only setpgid on a child of the calling process
                if target.ppid != caller_pid {
                    -(Errno::ESRCH as i32)
                } else if target.has_exec {
                    // POSIX: cannot setpgid on a child that has called exec
                    -(Errno::EACCES as i32)
                } else if target.sid != caller_sid {
                    // POSIX: both processes must be in the same session
                    -(Errno::EPERM as i32)
                } else if target.is_session_leader {
                    // POSIX: cannot change pgid of a session leader
                    -(Errno::EPERM as i32)
                } else if joins_missing_group {
                    -(Errno::EPERM as i32)
                } else {
                    target.pgid = new_pgid;
                    table.prune_empty_limbo_groups();
                    crate::wait_park::note_children_changed();
                    0
                }
            }
            None => -(Errno::ESRCH as i32),
        }
    }
}

/// Get the session ID. Returns session ID on success, or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_getsid(pid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_getsid(proc, pid) {
        Ok(sid) => sid as i32,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a new session. Returns session ID on success, or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_setsid() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setsid(proc) {
        Ok(sid) => sid as i32,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Send a signal to a process. Returns 0 on success, or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kill(pid: i32, sig: u32) -> i32 {
    kernel_kill_with_metadata(pid, sig, 0, 0)
}

/// Send a process-directed signal with its siginfo metadata.
fn kernel_kill_with_metadata(pid: i32, sig: u32, si_value_bits: u64, si_code: i32) -> i32 {
    use wasm_posix_shared::signal::NSIG;
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut host = WasmHostIO;
    let caller_pid = table.current_pid();
    let caller_tid = table.current_tid();
    let (caller_pgid, sender_uid, sender_euid) = match table.get(caller_pid) {
        Some(caller) if caller.is_live_explicit_tid(caller_tid) => {
            (
                caller.pgid,
                caller.real_uid(),
                caller.effective_uid(),
            )
        }
        None => return -(Errno::ESRCH as i32),
        Some(_) => return -(Errno::ESRCH as i32),
    };

    let deliver_caller = |table: &mut crate::process_table::ProcessTable, host: &mut WasmHostIO| {
        if let Some((caller, locks)) = table.process_and_advisory_locks(caller_pid) {
            let _ = deliver_pending_signals_for_tid_with_locks(caller, locks, host, caller_tid);
        }
    };

    // Handle cross-process kill directly via ProcessTable.
    let is_self = pid == caller_pid as i32;
    if !is_self && pid > 0 {
        if sig >= NSIG && sig != 0 {
            deliver_caller(table, &mut host);
            return -(Errno::EINVAL as i32);
        }
        if let Err(error) = table.ensure_init() { return -(error as i32); }
        let target_pid = pid as u32;
        let result = match table.get(target_pid) {
            Some(target)
                if !syscalls::can_signal(
                    sender_uid,
                    sender_euid,
                    target.real_uid(),
                    target.saved_uid(),
                ) =>
            {
                -(Errno::EPERM as i32)
            }
            Some(_) if target_pid == crate::process_table::SYNTHETIC_INIT_PID => 0,
            Some(target) if !target.is_live_explicit_tid(target.pid) => -(Errno::ESRCH as i32),
            Some(_) => {
                if sig > 0 {
                    if let Some((target, locks)) = table.process_and_advisory_locks(target_pid) {
                        target.raise_signal_with_metadata(
                            sig,
                            si_value_bits,
                            si_code,
                            caller_pid,
                            sender_uid,
                        );
                        if let Some(target_tid) = target.pick_thread_for_shared_signal(sig) {
                            let _ = deliver_pending_signals_for_tid_with_locks(
                                target, locks, &mut host, target_tid,
                            );
                        }
                    }
                }
                0
            }
            None => -(Errno::ESRCH as i32),
        };
        deliver_caller(table, &mut host);
        return result;
    }
    // kill(-1, sig) targets every permitted live process except the caller and
    // synthetic init, matching Linux's observable choice within POSIX's
    // implementation-defined system-process exclusions.
    if pid == -1 {
        if sig >= NSIG && sig != 0 {
            deliver_caller(table, &mut host);
            return -(Errno::EINVAL as i32);
        }
        let pids: Vec<u32> = table
            .live_processes_descending()
            .map(|(target_pid, _)| target_pid)
            .filter(|&target_pid| target_pid != caller_pid)
            .collect();
        let mut delivered = false;
        let mut any_perm_denied = false;
        for target_pid in pids {
            let Some(target) = table.get(target_pid) else {
                continue;
            };
            if !syscalls::can_signal(
                sender_uid,
                sender_euid,
                target.real_uid(),
                target.saved_uid(),
            ) {
                any_perm_denied = true;
                continue;
            }
            delivered = true;
            if sig > 0 {
                if let Some((target, locks)) = table.process_and_advisory_locks(target_pid) {
                    target.raise_signal_with_metadata(
                        sig,
                        si_value_bits,
                        si_code,
                        caller_pid,
                        sender_uid,
                    );
                    if let Some(target_tid) = target.pick_thread_for_shared_signal(sig) {
                        let _ = deliver_pending_signals_for_tid_with_locks(
                            target, locks, &mut host, target_tid,
                        );
                    }
                }
            }
        }
        deliver_caller(table, &mut host);
        if delivered {
            return 0;
        }
        if any_perm_denied {
            return -(Errno::EPERM as i32);
        }
        return -(Errno::ESRCH as i32);
    }

    // kill(0, sig) targets the caller's group; kill(-pgid, sig) targets the
    // named group. Every target task is selected from kernel state.
    if pid == 0 || pid < -1 {
        if sig >= NSIG && sig != 0 {
            deliver_caller(table, &mut host);
            return -(Errno::EINVAL as i32);
        }
        let target_pgid = if pid == 0 { caller_pgid } else { (-pid) as u32 };
        let mut next_target = table.next_pid_in_group(target_pgid, 0);
        if next_target.is_none() {
            deliver_caller(table, &mut host);
            return -(Errno::ESRCH as i32);
        }
        // POSIX: kill(-pgid) returns success if at least one target received
        // the signal, EPERM only if *none* could be signalled due to permission.
        let mut delivered = false;
        let mut any_perm_denied = false;
        while let Some(target_pid) = next_target {
            next_target = table.next_pid_in_group(target_pgid, target_pid);
            if let Some(target) = table.get(target_pid) {
                if !syscalls::can_signal(
                    sender_uid,
                    sender_euid,
                    target.real_uid(),
                    target.saved_uid(),
                ) {
                    any_perm_denied = true;
                    continue;
                }
                if target_pid == crate::process_table::SYNTHETIC_INIT_PID {
                    delivered = true;
                    continue;
                }
                if !target.is_live_explicit_tid(target.pid) {
                    continue;
                }
                delivered = true;
                if sig > 0 {
                    if let Some((target, locks)) = table.process_and_advisory_locks(target_pid) {
                        target.raise_signal_with_metadata(
                            sig,
                            si_value_bits,
                            si_code,
                            caller_pid,
                            sender_uid,
                        );
                        if let Some(target_tid) = target.pick_thread_for_shared_signal(sig) {
                            let _ = deliver_pending_signals_for_tid_with_locks(
                                target, locks, &mut host, target_tid,
                            );
                        }
                    }
                }
            }
        }
        deliver_caller(table, &mut host);
        if delivered {
            return 0;
        } else if any_perm_denied {
            return -(Errno::EPERM as i32);
        } else {
            return -(Errno::ESRCH as i32);
        }
    }

    // The only remaining target is the exact calling process. Remote target
    // selection never delegates to a host callback.
    if sig >= NSIG && sig != 0 {
        deliver_caller(table, &mut host);
        return -(Errno::EINVAL as i32);
    }
    let Some((caller, locks)) = table.process_and_advisory_locks(caller_pid) else {
        return -(Errno::ESRCH as i32);
    };
    if sig > 0 {
        caller.raise_signal_with_metadata(sig, si_value_bits, si_code, caller_pid, sender_uid);
    }
    let _ = deliver_pending_signals_for_tid_with_locks(caller, locks, &mut host, caller_tid);
    0
}

/// sigaltstack — get/set alternate signal stack state.
///
/// `ss_ptr` and `oss_ptr` name caller-native `stack_t` records in bounded
/// kernel scratch. `process_pointer_width` selects the wasm32 or wasm64 layout.
pub fn kernel_sigaltstack(
    ss_ptr: *const u8,
    oss_ptr: *mut u8,
    process_pointer_width: i64,
) -> i32 {
    use crate::process_wire::{
        validate_sigaltstack_range, NativeSigaltstack, ProcessDataModel,
    };

    let model = match ProcessDataModel::from_width(process_pointer_width) {
        Ok(model) => model,
        Err(error) => return -(error as i32),
    };
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };

    let tid = syscalls::current_tid_for_process(proc);
    let alt_stack = &mut proc.thread_signals_mut(tid).expect("sigaltstack has a live task").alt_stack;
    let new_stack = if ss_ptr.is_null() {
        None
    } else {
        // POSIX: cannot modify alt stack while executing on it (SS_ONSTACK)
        if alt_stack.is_active() {
            return -(Errno::EPERM as i32);
        }
        // WHY: the host proved this exact record fits the kernel-owned scratch
        // allocation; using the native size here keeps that capacity proof
        // aligned with the parser instead of relying on total Wasm memory.
        let bytes = unsafe { slice::from_raw_parts(ss_ptr, model.sigaltstack_size()) };
        match crate::process_wire::read_sigaltstack(bytes, model) {
            Ok(stack) => {
                if let Err(error) = validate_sigaltstack_range(stack, model) {
                    return -(error as i32);
                }
                Some(stack)
            }
            Err(error) => return -(error as i32),
        }
    };

    if !oss_ptr.is_null() {
        let old_stack = NativeSigaltstack {
            sp: alt_stack.sp,
            flags: alt_stack.flags(),
            size: alt_stack.size,
        };
        let mut encoded = alloc::vec![0; model.sigaltstack_size()];
        if let Err(error) = crate::process_wire::write_sigaltstack(&mut encoded, old_stack, model) {
            return -(error as i32);
        }
        // WHY: serialize before touching the caller-visible destination so a
        // narrowing failure cannot leave a partially replaced record.
        let output = unsafe { slice::from_raw_parts_mut(oss_ptr, model.sigaltstack_size()) };
        output.copy_from_slice(&encoded);
    }

    if let Some(stack) = new_stack {
        alt_stack.replace(stack);
    }

    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// Validate a task ID and caller's permission to query or modify its scheduling
/// parameters.
///
/// Returns 0 if PID is valid and the caller has permission (pid==0 means
/// current process, always allowed). Returns -ESRCH if the target doesn't
/// exist, -EPERM if the caller lacks scheduling permission.
fn kernel_sched_validate_pid(pid: i32) -> i32 {
    if pid == 0 {
        return 0; // pid 0 means current process
    }
    let (_gkl, caller) = unsafe { get_process() };
    let sender_euid = caller.effective_uid();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Err(error) = table.ensure_init() { return -(error as i32); }
    let id = pid as u32;
    // Keep process targets, including synthetic init, addressable for POSIX
    // credential checks. Musl's pthread APIs pass worker TIDs here as well.
    match table.get(id).or_else(|| table.get_process_containing_task(id)) {
        None => -(Errno::ESRCH as i32),
        Some(target) => {
            if syscalls::can_query_sched(
                sender_euid,
                target.real_uid(),
                target.effective_uid(),
            ) {
                0
            } else {
                -(Errno::EPERM as i32)
            }
        }
    }
}

/// Resolve the Linux task selected by sched_getaffinity.
///
/// Process leaders use their PID as their TID. Worker threads live in their
/// owning Process record, while pid 0 selects the exact calling thread. Limbo
/// records are already reaped and no longer name a task.
fn sched_affinity_target_process(
    table: &crate::process_table::ProcessTable,
    pid: i32,
) -> Result<&Process, Errno> {
    if pid == 0 {
        let caller = table.get(table.current_pid()).ok_or(Errno::ESRCH)?;
        let current_tid = table.current_tid();
        if !matches!(caller.state, ProcessState::Running | ProcessState::Stopped) {
            return Err(Errno::ESRCH);
        }
        if caller.is_main_thread(current_tid) || caller.get_thread(current_tid).is_some() {
            return Ok(caller);
        }
        return Err(Errno::ESRCH);
    }

    if pid < 0 {
        return Err(Errno::ESRCH);
    }

    table
        .get_process_containing_task(pid as u32)
        .ok_or(Errno::ESRCH)
}

/// Linux sched_getaffinity compatibility. Every task may run on each of the
/// machine's processors (`kernel_set_cpu_count`).
///
/// Linux validates the unsigned byte length against one kernel-word mask,
/// requires kernel-word alignment, and returns the number of bytes copied by
/// the raw syscall. Musl converts that positive raw result to public success 0
/// and zero-fills the caller's remaining cpu_set_t bytes.
fn kernel_sched_getaffinity(pid: i32, cpusetsize: u32, mask_ptr: *mut u8) -> i32 {
    const MASK_SIZE: u32 = wasm_posix_shared::SCHED_AFFINITY_MASK_SIZE;

    if cpusetsize < MASK_SIZE || cpusetsize % MASK_SIZE != 0 {
        return -(Errno::EINVAL as i32);
    }

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Err(error) = sched_affinity_target_process(table, pid) {
        return -(error as i32);
    }
    if mask_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }

    let mask = unsafe { slice::from_raw_parts_mut(mask_ptr, MASK_SIZE as usize) };
    mask.copy_from_slice(&syscalls::online_cpu_mask(syscalls::online_cpus()));
    MASK_SIZE as i32
}

/// `sched_getparam` writes the complete native scheduling-parameter record.
///
/// Kandelo currently exposes SCHED_OTHER only, so every field is zero. Filling
/// all 48 bytes is required: the host copies the descriptor's complete output
/// capacity back to the caller, and a four-byte write would expose stale
/// scratch bytes in the POSIX sporadic-server fields.
pub fn kernel_sched_getparam(pid: i32, param_ptr: *mut u8) -> i32 {
    if param_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let validate = kernel_sched_validate_pid(pid);
    if validate < 0 {
        return validate;
    }
    let bytes = unsafe {
        slice::from_raw_parts_mut(
            param_ptr,
            wasm_posix_shared::process_layout::sched_param::SIZE as usize,
        )
    };
    match crate::process_wire::write_sched_param(
        bytes,
        crate::process_wire::NativeSchedParam::default(),
    ) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

fn kernel_sched_setparam(pid: i32, param_ptr: *const u8) -> i32 {
    kernel_sched_accept_param(pid, param_ptr)
}

fn kernel_sched_setscheduler(pid: i32, _policy: i32, param_ptr: *const u8) -> i32 {
    kernel_sched_accept_param(pid, param_ptr)
}

fn kernel_sched_accept_param(pid: i32, param_ptr: *const u8) -> i32 {
    if param_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let validate = kernel_sched_validate_pid(pid);
    if validate < 0 {
        return validate;
    }
    let bytes = unsafe {
        slice::from_raw_parts(
            param_ptr,
            wasm_posix_shared::process_layout::sched_param::SIZE as usize,
        )
    };
    match crate::process_wire::read_sched_param(bytes) {
        // Scheduling remains a truthful no-op in the one-CPU Wasm model, but
        // the complete caller-owned record is still validated and staged.
        Ok(_param) => 0,
        Err(error) => -(error as i32),
    }
}

/// Send a signal to the current process. Returns 0 on success, or negative errno.
pub fn kernel_raise(sig: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_raise(proc, sig) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// `tkill(tid, sig)` — deliver `sig` to a specific thread of the current
/// process. POSIX requires that directed signals go to that thread's pending
/// queue, not the process-wide shared queue.
///
/// - `tid == pid` targets the main thread's directed queue.
/// - Other `tid` values look up the thread in `Process::threads` and raise
///   on its own per-thread pending queue.
/// - `tid == 0`, unknown, or stale `tid` → `-ESRCH`.
///
/// Cross-process `tkill` is not supported (returns `-ESRCH`); use `kill` or
/// `tgkill` with the current process's `tgid` for current-process delivery.
pub fn kernel_tkill(tid: u32, sig: u32) -> i32 {
    kernel_tkill_with_value(tid, sig, 0, 0)
}

/// Shared implementation of tkill/tgkill/rt_tgsigqueueinfo.
/// When `si_value != 0` or `si_code != 0` the signal is queued with
/// `sigqueue`-style metadata.
fn kernel_tkill_with_value(tid: u32, sig: u32, si_value_bits: u64, si_code: i32) -> i32 {
    use wasm_posix_shared::signal::NSIG;
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    if sig >= NSIG {
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return -(Errno::EINVAL as i32);
    }

    // Exact-thread signal APIs accept only task IDs that the ProcessTable
    // allocated and that are still live in this process. In particular, the
    // internal tid=0 sentinel used for process-wide dispatch is not a task.
    if !proc.is_live_explicit_tid(tid) {
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return -(Errno::ESRCH as i32);
    }

    let sender_pid = proc.pid;
    let sender_uid = proc.real_uid();

    // Main thread: use its directed queue rather than the process-shared set.
    if proc.is_main_thread(tid) {
        if sig > 0 {
            proc.raise_for_thread_with_metadata(
                tid,
                sig,
                si_value_bits,
                si_code,
                sender_pid,
                sender_uid,
            );
        }
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return 0;
    }

    // Worker thread: direct deliver to that thread's own pending queue.
    if sig > 0 {
        proc.raise_for_thread_with_metadata(
            tid,
            sig,
            si_value_bits,
            si_code,
            sender_pid,
            sender_uid,
        );
    }
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// Set signal action. act_ptr/oldact_ptr point to structs:
///   [0..4] handler (u32), [4..8] flags (u32), [8..16] mask (u64)
/// If act_ptr is null (0), only reads the old action.
/// Returns 0 on success, negative errno on error.
pub fn kernel_sigaction(sig: u32, act_ptr: *const u8, oldact_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };

    // Parse new action from act_ptr (if non-null)
    let (handler_val, flags, mask) = if !act_ptr.is_null() {
        let act = unsafe { core::slice::from_raw_parts(act_ptr, 16) };
        let handler = u32::from_le_bytes([act[0], act[1], act[2], act[3]]);
        let flags = u32::from_le_bytes([act[4], act[5], act[6], act[7]]);
        let mask = u64::from_le_bytes([
            act[8], act[9], act[10], act[11], act[12], act[13], act[14], act[15],
        ]);
        (handler, flags, mask)
    } else {
        // No new action — just read old
        let old_action = proc.signals.get_action(sig);
        if !oldact_ptr.is_null() {
            let old = unsafe { core::slice::from_raw_parts_mut(oldact_ptr, 16) };
            let h = match old_action.handler {
                crate::signal::SignalHandler::Default => 0u32,
                crate::signal::SignalHandler::Ignore => 1u32,
                crate::signal::SignalHandler::Handler(ptr) => ptr,
            };
            old[0..4].copy_from_slice(&h.to_le_bytes());
            old[4..8].copy_from_slice(&old_action.flags.to_le_bytes());
            old[8..16].copy_from_slice(&old_action.mask.to_le_bytes());
        }
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return 0;
    };

    let result = match syscalls::sys_sigaction(proc, sig, handler_val, flags, mask) {
        Ok((old_handler, old_flags, old_mask)) => {
            if !oldact_ptr.is_null() {
                let old = unsafe { core::slice::from_raw_parts_mut(oldact_ptr, 16) };
                old[0..4].copy_from_slice(&old_handler.to_le_bytes());
                old[4..8].copy_from_slice(&old_flags.to_le_bytes());
                old[8..16].copy_from_slice(&old_mask.to_le_bytes());
            }
            0
        }
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// signal() — set signal handler (legacy API). Returns old handler or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_signal(signum: u32, handler: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_signal(proc, signum, handler) {
        Ok(old) => old,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Manipulate the signal mask. The 64-bit set is passed as two 32-bit halves.
/// Returns old mask as i64 (>= 0) or negative errno.
pub fn kernel_sigprocmask(how: u32, set_lo: u32, set_hi: u32) -> i64 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let set = ((set_hi as u64) << 32) | (set_lo as u64);
    let result = match syscalls::sys_sigprocmask(proc, how, set) {
        Ok(old) => {
            proc.acknowledge_caught_handler_mask_restore_for(
                syscalls::current_tid_for_process(proc),
            );
            old as i64
        }
        Err(e) => -(e as i64),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get the current time from a clock source.
/// Writes a WasmTimespec struct to ts_ptr.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_clock_gettime(clock_id: u32, ts_ptr: *mut u8) -> i32 {
    let (_gkl, tid, proc, advisory_locks) = unsafe { get_process_tid_and_advisory_locks() };
    let mut host = WasmHostIO;
    // Another process's CPU clock (clock_getcpuclockid): look it up here,
    // where the process table is. A missing process is EINVAL, as on Linux.
    let reading = match syscalls::cpu_clock(proc, tid, clock_id) {
        Some(syscalls::CpuClock::Process(pid)) if pid != proc.pid => {
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            match table.get(pid) {
                Some(other) => crate::cpu_time::process_cpu(other, &mut host)
                    .map(syscalls::cpu_timespec),
                None => Err(Errno::EINVAL),
            }
        }
        _ => syscalls::sys_clock_gettime(proc, &mut host, tid, clock_id),
    };
    let result = match reading {
        Ok(ts) => {
            let ts_bytes = unsafe {
                slice::from_raw_parts(
                    &ts as *const WasmTimespec as *const u8,
                    core::mem::size_of::<WasmTimespec>(),
                )
            };
            unsafe {
                core::ptr::copy_nonoverlapping(ts_bytes.as_ptr(), ts_ptr, ts_bytes.len());
            }
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get clock resolution. Returns 0 or negative errno. Writes WasmTimespec to ts_ptr.
pub fn kernel_clock_getres(clock_id: u32, ts_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_clock_getres(proc, clock_id) {
        Ok(ts) => {
            if !ts_ptr.is_null() {
                let ts_bytes = unsafe {
                    slice::from_raw_parts(
                        &ts as *const WasmTimespec as *const u8,
                        core::mem::size_of::<WasmTimespec>(),
                    )
                };
                unsafe {
                    core::ptr::copy_nonoverlapping(ts_bytes.as_ptr(), ts_ptr, ts_bytes.len());
                }
            }
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set file timestamps. Returns 0 or negative errno.
pub fn kernel_utimensat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    times_ptr: *const u8,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    // WHY: a null path with length zero is the futimens form of utimensat.
    // Rust still requires raw slice pointers to be non-null when empty.
    if path_ptr.is_null() && path_len == 0 {
        if let Err(e) = syscalls::check_utimensat_null_path(dirfd) {
            return -(e as i32);
        }
    }
    let path = if path_len == 0 {
        &[]
    } else if path_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    } else {
        // SAFETY: the host staged the complete NUL-terminated caller path in
        // capacity-checked kernel scratch and supplied its measured length.
        unsafe { slice::from_raw_parts(path_ptr, path_len as usize) }
    };
    let times = if times_ptr.is_null() {
        None
    } else {
        Some(unsafe { &*(times_ptr as *const [WasmTimespec; 2]) })
    };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_utimensat(proc, &mut host, dirfd, path, times, flags) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Memory advice hint. No-op, returns 0.
pub fn kernel_madvise(addr: usize, len: usize, advice: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_madvise(proc, &mut host, addr, len, advice) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// statfs — get filesystem statistics in the caller's native `struct statfs`.
/// Returns 0 on success.
pub fn kernel_statfs(
    path_ptr: *const u8,
    path_len: u32,
    buf_ptr: *mut u8,
    process_pointer_width: i64,
) -> i32 {
    use crate::process_wire::ProcessDataModel;

    let model = match ProcessDataModel::from_width(process_pointer_width) {
        Ok(model) => model,
        Err(error) => return -(error as i32),
    };
    if path_ptr.is_null() || buf_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_statfs(proc, &mut host, path) {
        Ok(statfs) => {
            // WHY: this exact native size is also the allocation capacity the
            // host checked. The kernel's total memory size says nothing about
            // whether bytes past this scratch record belong to this syscall.
            let output = unsafe { slice::from_raw_parts_mut(buf_ptr, model.statfs_size()) };
            match crate::process_wire::write_statfs(output, &statfs, model) {
                Ok(()) => 0,
                Err(error) => -(error as i32),
            }
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fstatfs — get filesystem statistics for an open fd.
/// Returns 0 on success, negative errno on error.
pub fn kernel_fstatfs(fd: i32, buf_ptr: *mut u8, process_pointer_width: i64) -> i32 {
    use crate::process_wire::ProcessDataModel;

    let model = match ProcessDataModel::from_width(process_pointer_width) {
        Ok(model) => model,
        Err(error) => return -(error as i32),
    };
    if buf_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_fstatfs(proc, &mut host, fd) {
        Ok(statfs) => {
            let output = unsafe { slice::from_raw_parts_mut(buf_ptr, model.statfs_size()) };
            match crate::process_wire::write_statfs(output, &statfs, model) {
                Ok(()) => 0,
                Err(error) => -(error as i32),
            }
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// setreuid/setregid channel implementations. These remain private because
/// syscall dispatch, not a new Wasm export, is their ABI-43 entry point.
fn kernel_setreuid(ruid: u32, euid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setreuid(proc, ruid, euid) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

fn kernel_setregid(rgid: u32, egid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setregid(proc, rgid, egid) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// setresuid — set real, effective, and saved user IDs.
pub fn kernel_setresuid(ruid: u32, euid: u32, suid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setresuid(proc, ruid, euid, suid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// getresuid — get real, effective, and saved user IDs.
/// Writes three u32 values to the pointers.
pub fn kernel_getresuid(
    ruid_ptr: *mut u32,
    euid_ptr: *mut u32,
    suid_ptr: *mut u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let (ruid, euid, suid) = syscalls::sys_getresuid(proc);
    unsafe {
        *ruid_ptr = ruid;
        *euid_ptr = euid;
        *suid_ptr = suid;
    }
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// setresgid — set real, effective, and saved group IDs.
pub fn kernel_setresgid(rgid: u32, egid: u32, sgid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setresgid(proc, rgid, egid, sgid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// getresgid — get real, effective, and saved group IDs.
/// Writes three u32 values to the pointers.
pub fn kernel_getresgid(
    rgid_ptr: *mut u32,
    egid_ptr: *mut u32,
    sgid_ptr: *mut u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let (rgid, egid, sgid) = syscalls::sys_getresgid(proc);
    unsafe {
        *rgid_ptr = rgid;
        *egid_ptr = egid;
        *sgid_ptr = sgid;
    }
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// getgroups — get supplementary group IDs.
/// Returns count on success, negative errno on error.
fn validate_getgroups_destination(size: u32, list_ptr: *mut u32) -> Result<(), Errno> {
    // A negative int size is EINVAL (POSIX: smaller than the number of
    // groups) whatever the destination; runtime-core's sys_getgroups owns
    // the same rule. Checking it first keeps a NULL list from turning the
    // answer into EFAULT.
    if (size as i32) < 0 {
        return Err(Errno::EINVAL);
    }
    if size > 0 && list_ptr.is_null() {
        return Err(Errno::EFAULT);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_getgroups(size: u32, list_ptr: *mut u32) -> i32 {
    // WHY: a direct caller lends size * sizeof(gid_t), bounded to
    // NGROUPS_MAX entries (no list is longer).
    getgroups_into(
        size,
        list_ptr,
        size.min(crate::credentials::NGROUPS_MAX as u32) * size_of::<u32>() as u32,
    )
}

/// getgroups with the caller's count and the bytes actually lent at
/// `list_ptr`. A count-only query never names or inspects a destination.
fn getgroups_into(size: u32, list_ptr: *mut u32, capacity: u32) -> i32 {
    if let Err(error) = validate_getgroups_destination(size, list_ptr) {
        return -(error as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_getgroups(proc, size) {
        Ok(groups) => match syscalls::copy_getgroups_to_destination(
            size,
            list_ptr,
            capacity,
            groups,
        ) {
            Ok(count) => count as i32,
            Err(error) => -(error as i32),
        },
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

#[cfg(test)]
mod getgroups_destination_tests {
    use super::*;

    #[test]
    fn count_query_does_not_require_a_destination() {
        assert_eq!(
            validate_getgroups_destination(0, core::ptr::null_mut()),
            Ok(())
        );
    }

    #[test]
    fn positive_request_requires_a_destination_and_any_size_is_valid() {
        let pointer = core::ptr::NonNull::<u32>::dangling().as_ptr();
        assert_eq!(
            validate_getgroups_destination(1, core::ptr::null_mut()),
            Err(Errno::EFAULT)
        );
        assert_eq!(
            validate_getgroups_destination(
                crate::credentials::NGROUPS_MAX as u32 + 1,
                pointer,
            ),
            Ok(())
        );
        assert_eq!(validate_getgroups_destination(1, pointer), Ok(()));
    }
}

/// setgroups — replace the complete ordered supplementary group list.
pub fn kernel_setgroups(size: u32, list_ptr: *const u32) -> i32 {
    if size as usize > crate::credentials::NGROUPS_MAX {
        return -(Errno::EINVAL as i32);
    }
    if size > 0 && list_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let groups = if size == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(list_ptr, size as usize) }
    };
    let result = match syscalls::sys_setgroups(proc, groups) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

fn finish_direct_blocking_retry_dispatch(
    proc: &mut Process,
    owns_active: bool,
    owns_dispatch: bool,
) {
    if owns_active {
        proc.blocked_retries.clear_active();
    }
    if owns_dispatch {
        proc.blocked_retries.clear_dispatch();
    }
}

fn deliver_pending_signals_for_known_tid(
    proc: &mut Process,
    advisory_locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn crate::process::HostIO,
    tid: u32,
) {
    // WHY: direct message exports captured TID before borrowing Process from
    // the table. Re-reading ambient ProcessTable state here would alias that
    // live mutable borrow, especially on activation-error paths that never
    // install dispatch_tid.
    let _ = deliver_pending_signals_for_tid_with_locks(proc, advisory_locks, host, tid);
}

/// Extract SCM_RIGHTS descriptors from one canonical kernel control wire.
///
/// Malformed records and invalid descriptors are errors. Silently skipping
/// either would let the queued message disagree with the sender's request.
/// Snapshot every descriptor named by the caller's `SCM_RIGHTS` records.
///
/// WHY this only serializes non-owning entries: the caller retains their
/// resources until the complete control chain validates, so a malformed later
/// record cannot leave an earlier descriptor partially transferred.
///
/// `crate::msghdr::read_control` has already proved each record's length and
/// alignment against the caller's own `msg_controllen`, and refused a partial
/// `SCM_RIGHTS` payload, so the chunks below are whole descriptors.
fn extract_scm_rights(
    proc: &crate::process::Process,
    records: &[crate::msghdr::NativeCmsg],
) -> Result<crate::pipe::AncillaryFds, Errno> {
    use wasm_posix_shared::socket::{SCM_RIGHTS, SCM_RIGHTS_FD_BYTES, SOL_SOCKET};

    let mut result = crate::pipe::AncillaryFds::new();
    for record in records {
        if record.level != SOL_SOCKET || record.cmsg_type != SCM_RIGHTS {
            continue;
        }
        if record.data.is_empty() {
            return Err(Errno::EINVAL);
        }
        for encoded in record.data.chunks_exact(SCM_RIGHTS_FD_BYTES) {
            let fd = i32::from_le_bytes(
                encoded
                    .try_into()
                    .expect("validated SCM_RIGHTS descriptor width"),
            );
            result.try_push(crate::syscalls::snapshot_scm_rights_fd(proc, fd)?)?;
        }
    }
    Ok(result)
}

/// sendmsg — send one message on a socket, read from the caller's `msghdr`.
///
/// `msg_addr` is a raw GUEST address. The kernel decodes the caller-native
/// `struct msghdr`, walks its `msg_iov` table, and gathers the payload into one
/// contiguous kernel-owned buffer itself — datagram atomicity requires the
/// whole message in one piece, and only the kernel can bound that buffer by
/// `SSIZE_MAX` rather than by a transport's capacity.
pub fn kernel_sendmsg(
    fd: i32,
    msg_addr: i64,
    flags: u32,
    pointer_width: u32,
    retry_token: i64,
) -> i32 {
    let (_gkl, tid, proc, advisory_locks) = unsafe { get_process_tid_and_advisory_locks() };
    let mut host = WasmHostIO;
    let operation = crate::blocked_retry::BlockingRetryOperation::Sendmsg;
    let owns_active = match proc
        .blocked_retries
        .activate_direct(tid, retry_token, operation)
    {
        Ok(owns_active) => owns_active,
        Err(error) => {
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -(error as i32);
        }
    };
    let owns_dispatch = match proc.blocked_retries.enter_dispatch(tid) {
        Ok(owns_dispatch) => owns_dispatch,
        Err(error) => {
            if owns_active {
                proc.blocked_retries.clear_active();
            }
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -(error as i32);
        }
    };

    // Decode the caller's message before anything else can fail, so a
    // malformed header never leaves a retry binding half-established.
    macro_rules! bail {
        ($error:expr) => {{
            finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -($error as i32);
        }};
    }
    let width = match pointer_width {
        4 => 4u8,
        8 => 8u8,
        _ => bail!(Errno::EINVAL),
    };
    let pid = proc.pid as i32;
    let header = match crate::msghdr::read_msghdr(&mut host, pid, msg_addr as u64, width) {
        Ok(header) => header,
        Err(error) => bail!(error),
    };
    let iovecs = match crate::msghdr::read_iovecs(
        &mut host,
        pid,
        header.iov_addr,
        header.iov_count,
        width,
    ) {
        Ok(iovecs) => iovecs,
        Err(error) => bail!(error),
    };
    let payload = match crate::msghdr::gather(&mut host, pid, &iovecs) {
        Ok(payload) => payload,
        Err(error) => bail!(error),
    };
    // POSIX ignores `msg_name` when `msg_namelen` is zero.
    let addr_bytes = if header.name_addr != 0 && header.name_len > 0 {
        match crate::guest_ptr::read_guest_buffer(
            &mut host,
            pid,
            header.name_addr,
            header.name_len as usize,
            wasm_posix_shared::kernel_scratch_wire::SOCKADDR_STORAGE_BYTES as usize,
        ) {
            Ok(bytes) => Some(bytes),
            Err(error) => bail!(error),
        }
    } else {
        None
    };
    let active_ancillary = match syscalls::clone_active_sendmsg_ancillary(proc, tid) {
        Ok(ancillary) => ancillary,
        Err(err) => {
            finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
            // A fallible clone may already have retained an earlier rights
            // entry. Its Drop queued exact deferred release metadata; consume
            // that rollback before this exported operation returns.
            syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -(err as i32);
        }
    };
    let (ancillary_fds, binding_template, ipv6_control, ipv4_control) = if let Some(ancillary) = active_ancillary {
        (ancillary, None, None, None)
    } else {
        // WHY the control chain is parsed HERE, and not before the retained
        // check above: a blocked `sendmsg` keeps its in-flight descriptors in
        // `BlockingRetryTarget::Sendmsg`, and a retry must use those rather
        // than re-read the caller's buffer. Another thread could have
        // scribbled it while this one waited, and a retry that then failed
        // EINVAL would refuse a message the caller had already committed.
        let control_records = match crate::msghdr::read_control(
            &mut host,
            pid,
            header.control_addr,
            header.control_len,
            width,
        ) {
            Ok(records) => records,
            Err(error) => {
                finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
                deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
                return -(error as i32);
            }
        };
        let ancillary = match extract_scm_rights(proc, &control_records) {
            Ok(fds) => fds,
            Err(err) => {
                finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
                deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
                return -(err as i32);
            }
        };
        let ipv6_control = match crate::msghdr::ipv6_datagram_send_control(&control_records) {
            Ok(control) => control,
            Err(error) => bail!(error),
        };
        let ipv4_control = match crate::msghdr::ipv4_datagram_send_control(&control_records) {
            Ok(control) => control,
            Err(error) => bail!(error),
        };
        if (ipv6_control.is_some() || ipv4_control.is_some()) && !ancillary.is_empty() {
            bail!(Errno::EINVAL);
        }
        let template = match ancillary.try_clone_retained() {
            Ok(template) => template,
            Err(error) => {
                finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
                syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
                deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
                return -(error as i32);
            }
        };
        (ancillary, Some(template), ipv6_control, ipv4_control)
    };

    let buf = payload.as_slice();
    let addr = addr_bytes.as_deref();
    let sent = if let Some(control) = ipv6_control {
        syscalls::sys_send_ipv6_datagram_message(proc, fd, buf, flags, addr, control)
    } else if let Some(control) = ipv4_control {
        syscalls::sys_send_ipv4_datagram_message(proc, &mut host, fd, buf, flags, addr, control)
    } else {
        syscalls::sys_sendmsg(proc, &mut host, fd, buf, flags, addr, ancillary_fds)
    };
    let mut result = match sent {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    let cross_process_udp = (result >= 0)
        .then(|| {
            syscalls::cross_process_loopback_udp_route(
                proc, &mut host, fd, addr, ipv4_control.unwrap_or_default(),
            )
        })
        .flatten();
    if result == -(Errno::EAGAIN as i32) {
        if let Err(error) = syscalls::ensure_blocking_retry_ofd_binding(
            proc,
            advisory_locks,
            &mut host,
            tid,
            137,
            fd,
            binding_template,
        ) {
            result = -(error as i32);
        }
    }
    finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
    syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);

    deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
    complete_cross_process_loopback_udp(cross_process_udp, buf);
    result
}

/// recvmsg — receive one message into the caller's `msghdr`.
///
/// `msg_addr` is a raw GUEST address. The kernel receives into one contiguous
/// kernel-owned buffer sized by the caller's whole iovec table, then scatters
/// the result back across those buffers — a datagram must be delivered or
/// truncated as a unit, which a per-iovec receive could not guarantee.
pub fn kernel_recvmsg(
    fd: i32,
    msg_addr: i64,
    flags: u32,
    pointer_width: u32,
    retry_token: i64,
) -> i32 {
    let (_gkl, tid, proc, advisory_locks) = unsafe { get_process_tid_and_advisory_locks() };
    let mut host = WasmHostIO;
    let operation = crate::blocked_retry::BlockingRetryOperation::Recvmsg;
    let owns_active = match proc
        .blocked_retries
        .activate_direct(tid, retry_token, operation)
    {
        Ok(owns_active) => owns_active,
        Err(error) => {
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -(error as i32);
        }
    };
    let owns_dispatch = match proc.blocked_retries.enter_dispatch(tid) {
        Ok(owns_dispatch) => owns_dispatch,
        Err(error) => {
            if owns_active {
                proc.blocked_retries.clear_active();
            }
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -(error as i32);
        }
    };

    macro_rules! bail {
        ($error:expr) => {{
            finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
            deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
            return -($error as i32);
        }};
    }
    if pointer_width != u32::from(proc.pointer_width) { bail!(Errno::EINVAL); }
    let received = runtime_core::guest_recvmsg::GuestRecvmsg::receive(proc, &mut host,
        advisory_locks, tid, fd, msg_addr as u64, flags);
    finish_direct_blocking_retry_dispatch(proc, owns_active, owns_dispatch);
    let result = match received.and_then(|received| received.publish(proc, &mut host, advisory_locks)) {
        Ok(length) => length as i32,
        Err(error) => -(error as i32),
    };
    syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
    deliver_pending_signals_for_known_tid(proc, advisory_locks, &mut host, tid);
    result
}

/// Check if a file descriptor refers to a terminal.
/// Returns 1 if terminal, or negative errno on error (ENOTTY if not a terminal).
pub fn kernel_isatty(fd: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_isatty(proc, fd) {
        Ok(v) => v,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get an environment variable by name.
/// Returns the length of the value on success, or negative errno on error.
pub fn kernel_getenv(
    name_ptr: *const u8,
    name_len: u32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let name = unsafe { slice::from_raw_parts(name_ptr, name_len as usize) };
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_getenv(proc, name, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set an environment variable.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_setenv(
    name_ptr: *const u8,
    name_len: u32,
    val_ptr: *const u8,
    val_len: u32,
    overwrite: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let name = unsafe { slice::from_raw_parts(name_ptr, name_len as usize) };
    let value = unsafe { slice::from_raw_parts(val_ptr, val_len as usize) };
    let result = match syscalls::sys_setenv(proc, name, value, overwrite != 0) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Remove an environment variable.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_unsetenv(name_ptr: *const u8, name_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let name = unsafe { slice::from_raw_parts(name_ptr, name_len as usize) };
    let result = match syscalls::sys_unsetenv(proc, name) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Return the number of environment variables in proc.environ.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_environ_count() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    proc.environ.len() as u32
}

/// Read the environment variable at `index` as "KEY=VALUE" into buf.
/// The zero-capacity query and complete-or-`ERANGE` copy contract matches
/// `kernel_argv_read`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_environ_get(index: u32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let idx = index as usize;
    if idx >= proc.environ.len() {
        return -(Errno::EINVAL as i32);
    }
    let entry = &proc.environ[idx];
    unsafe { crate::complete_copy::copy_complete_bytes(entry, buf_ptr, buf_len) }
}

// ---------------------------------------------------------------------------
// Argv support — host pushes args, program reads them at startup
// ---------------------------------------------------------------------------

/// Push an argument string. Called by host before _start.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_push_argv(ptr: *const u8, len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let data = unsafe { slice::from_raw_parts(ptr, len as usize) };
    match proc.argv.try_push(data) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Return the number of arguments.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_argc() -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    proc.argv.len() as u32
}

/// Copy argument at `index` into `buf_ptr`.
///
/// A zero capacity queries the complete length. A positive short capacity
/// returns `-ERANGE` without writing; otherwise the complete entry is copied.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_argv_read(index: u32, buf_ptr: *mut u8, buf_max: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    match proc.argv.get(index as usize) {
        Some(arg) => unsafe {
            crate::complete_copy::copy_complete_bytes(arg, buf_ptr, buf_max)
        },
        None => -(Errno::EINVAL as i32),
    }
}

/// getrandom — fill buffer with random bytes from the host.
/// Returns number of bytes written, or negative errno on error.
pub fn kernel_getrandom(buf_ptr: *mut u8, buf_len: u32, _flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let mut host = WasmHostIO;
    let result = match host.host_getrandom(buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// munmap. Returns 0 on success, or negative errno on error.
pub fn kernel_munmap(addr: usize, len: usize) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let pid = proc.pid;
    let mut host = WasmHostIO;
    let result = match syscalls::sys_munmap(proc, &mut host, addr, len) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    if result == 0 {
        let mappings = unsafe { crate::memory::global_shared_mapping_table() };
        let mut io = WasmSharedMappingIo::for_table(mappings);
        let aligned = len.saturating_add(0xFFFF) & !0xFFFF;
        mappings.cancel_kernel_file_mapping_in_range(pid, addr as u64, aligned as u64, &mut io);
    }
    result
}

/// brk. Returns the current or new program break. The host grows the
/// process's memory to cover it.
pub fn kernel_brk(addr: usize) -> usize {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_brk(proc, addr);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// mprotect. Returns 0 on success, or negative errno on error.
pub fn kernel_mprotect(addr: usize, len: usize, prot: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_mprotect(proc, addr, len, prot) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    // WHY here: a request that removes read or write access succeeds without
    // effect (Wasm memory has no page protection). libc refuses it with
    // ENOTSUP unless the program declared the mprotect fiction, so a success
    // here is that fiction (or a raw syscall) in use; the log says so, once
    // per process image.
    const READ_WRITE: u32 = 0x1 | 0x2;
    if result == 0
        && prot & READ_WRITE != READ_WRITE
        && proc.memory.take_first_unenforced_protection()
    {
        crate::kmsg::klog_protection_not_enforced(&mut host, proc.pid, addr, len, prot);
    }
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Commit the current task's exit transition and return its recorded status.
///
/// WHY: the host adapter must be able to verify process exit without treating
/// the deliberate trap required by the guest-facing `_exit` ABI as an
/// arbitrary recoverable WebAssembly exception. Both exported entry points
/// share this exact transition so their cleanup and task-binding lifetime
/// cannot drift.
fn commit_current_task_exit(status: i32) -> i32 {
    let committed_status;
    {
        let _gkl = GklGuard::acquire();
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let pid = table.current_pid();
        let tid = table.current_tid();
        let thread_worker = unsafe { host_is_thread_worker() } != 0;
        committed_status = match lifecycle::run(
            table,
            &mut WasmHostIO,
            LifecycleRequest::Exit {
                pid,
                tid,
                status,
                thread_worker,
            },
        ) {
            Ok(LifecycleCompletion::Exit(status)) => status,
            Ok(_) => unreachable!("exit lifecycle completion"),
            Err(_) => panic!("no current task for exit commit"),
        };
    }
    // These effects belong only to a completed exit. A pending/faulting
    // intent cannot clear the task binding or publish exit as completed.
    unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
    finish_machine_scm_rights_cleanup_if_pending();
    release_orphaned_ofd_locks();
    committed_status
}

/// `SYS_EXIT`/`SYS_EXIT_GROUP` arriving through `kernel_handle_channel`.
///
/// Commits the exit and RETURNS 0. The channel dispatcher must answer every
/// request; it used to call `kernel_exit`, a `-> !` wrapper ending in
/// `unreachable_unchecked()`, so an exit forwarded to the channel trapped the
/// kernel mid-dispatch, skipping the dispatcher's own retry-state and
/// SCM_RIGHTS cleanup. The JavaScript hosts intercept both syscalls before
/// the channel and call `kernel_commit_process_exit`, which shares this
/// transition.
///
/// The exited thread must not run on: that is the host's to enforce (it
/// unwinds the thread rather than completing the channel), exactly as it is
/// after the returning `kernel_commit_process_exit` export.
fn dispatch_channel_exit(status: i32) -> i32 {
    let _ = commit_current_task_exit(status);
    0
}

/// Host-adapter exit boundary that returns after committing process state.
///
/// The caller must compare the returned low-eight-bit status and independently
/// verify `kernel_get_process_state(pid) == PROCESS_STATE_EXITED` before
/// publishing lifecycle effects.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_commit_process_exit(status: i32) -> i32 {
    commit_current_task_exit(status)
}

/// Exit the process. Closes all fds and dir streams, sets state to Exited.
/// For thread workers, just sets exit_status without destroying shared state.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exit(status: i32) -> ! {
    let _ = commit_current_task_exit(status);
    // Halt execution — musl's _exit loops forever if we just return. The trap
    // is this guest-facing `_Noreturn` export's contract, so it is a defined
    // `panic!` (with `panic=immediate-abort`, a Wasm `unreachable`
    // instruction), never `unreachable_unchecked()`, whose reachability would
    // be undefined behaviour. Channel requests never come here; see
    // [`dispatch_channel_exit`].
    panic!("kernel_exit should not return");
}

// ---------------------------------------------------------------------------
// Socket and poll exports
// ---------------------------------------------------------------------------

/// Create a socket. Returns fd or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_socket(domain: u32, sock_type: u32, protocol: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_socket(proc, &mut host, domain, sock_type, protocol) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Create a connected pair of sockets. Returns 0 on success, negative errno on error.
/// Writes the two fds to sv_ptr[0] and sv_ptr[1].
#[unsafe(no_mangle)]
pub extern "C" fn kernel_socketpair(
    domain: u32,
    sock_type: u32,
    protocol: u32,
    sv_ptr: *mut i32,
    sv_capacity: u32,
) -> i32 {
    if sv_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if sv_capacity != wasm_posix_shared::kernel_scratch_wire::FD_PAIR_BYTES {
        return -(Errno::EINVAL as i32);
    }
    if (sv_ptr as usize) % core::mem::align_of::<i32>() != 0 {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_socketpair(proc, &mut host, domain, sock_type, protocol) {
        Ok((fd0, fd1)) => {
            unsafe {
                *sv_ptr = fd0;
                *sv_ptr.add(1) = fd1;
            }
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Bind a socket to an address. Returns 0 on success, negative errno on error.
pub fn kernel_bind(fd: i32, addr_ptr: *const u8, addr_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let addr = unsafe { slice::from_raw_parts(addr_ptr, addr_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_bind(proc, &mut host, fd, addr) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Listen for connections. Returns 0 on success, negative errno on error.
pub fn kernel_listen(fd: i32, backlog: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_listen(proc, &mut host, fd, backlog) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Return whether `flags` contains only the accept4 flags this kernel supports.
fn accept4_flags_are_valid(flags: u32) -> bool {
    use wasm_posix_shared::socket::{SOCK_CLOEXEC, SOCK_NONBLOCK};

    flags & !(SOCK_CLOEXEC | SOCK_NONBLOCK) == 0
}

/// Accept a connection with flags. Returns new fd or negative errno.
/// Flags: SOCK_CLOEXEC, SOCK_NONBLOCK (same values as socket()).
pub fn kernel_accept4(
    fd: i32,
    addr_ptr: *mut u8,
    addrlen_ptr: *mut u8,
    flags: u32,
) -> i32 {
    use wasm_posix_shared::fd_flags::FD_CLOEXEC;
    use wasm_posix_shared::flags::O_NONBLOCK;
    use wasm_posix_shared::socket::{SOCK_CLOEXEC, SOCK_NONBLOCK};

    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let address_requested = syscalls::validate_optional_socket_address_output(
        !addr_ptr.is_null(),
        !addrlen_ptr.is_null(),
    );
    let result = if !accept4_flags_are_valid(flags) {
        -(Errno::EINVAL as i32)
    } else if let Err(error) = address_requested {
        // Reject an incomplete active pair before accept can consume a queued
        // connection and publish an unreachable descriptor.
        -(error as i32)
    } else {
        let requested_addr_len = if address_requested.unwrap_or(false) {
            let addrlen_buf = unsafe { slice::from_raw_parts(addrlen_ptr, 4) };
            Some(u32::from_le_bytes(
                addrlen_buf.try_into().unwrap_or([0; 4]),
            ) as usize)
        } else {
            None
        };
        match syscalls::sys_accept(proc, &mut host, fd) {
            Ok(new_fd) => {
                // Apply SOCK_CLOEXEC flag
                if flags & SOCK_CLOEXEC != 0 {
                    if let Ok(entry) = proc.fd_table.get_mut(new_fd) {
                        entry.fd_flags |= FD_CLOEXEC;
                    }
                }
                // Apply SOCK_NONBLOCK flag
                if flags & SOCK_NONBLOCK != 0 {
                    if let Ok(entry) = proc.fd_table.get(new_fd) {
                        if let Some(ofd) = proc.ofd_table.get_mut(entry.ofd_ref.0) {
                            ofd.set_status_flags_raw(ofd.status_flags() | O_NONBLOCK);
                        }
                    }
                }
                let address_result = if let Some(max_len) = requested_addr_len {
                    // A zero-capacity result has no address bytes to lend, but
                    // still reports the complete peer-address length.
                    let addr_buf = if max_len == 0 {
                        &mut []
                    } else {
                        unsafe { slice::from_raw_parts_mut(addr_ptr, max_len) }
                    };
                    syscalls::write_accept_peer_address(proc, new_fd, addr_buf).map(|actual_len| {
                        let addrlen_buf =
                            unsafe { slice::from_raw_parts_mut(addrlen_ptr, 4) };
                        addrlen_buf.copy_from_slice(&actual_len.to_le_bytes());
                    })
                } else {
                    Ok(())
                };
                match address_result {
                    Ok(()) => new_fd,
                    Err(error) => {
                        // A result-marshalling failure cannot publish an fd
                        // whose peer metadata the caller requested but did not
                        // receive. Roll back the accepted descriptor first.
                        let rollback = syscalls::sys_close_with_locks(
                            proc,
                            advisory_locks,
                            &mut host,
                            new_fd,
                        );
                        -(rollback.err().unwrap_or(error) as i32)
                    }
                }
            }
            Err(e) => -(e as i32),
        }
    };
    // WHY: an accepted connection can already carry stream SCM_RIGHTS before
    // accept allocates its fd. If that allocation fails, discarding the
    // accepted socket drops those rights and must finish their deferred
    // backing/lock cleanup in this same exported operation.
    syscalls::finish_scm_rights_cleanup(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Connect to an address. Returns 0 on success, negative errno on error.
///
/// If the same-process loopback connect fails with ECONNREFUSED, searches
/// all processes in the ProcessTable for a matching listener. This enables
/// cross-process loopback (e.g. nginx -> php-fpm).
pub fn kernel_connect(fd: i32, addr_ptr: *const u8, addr_len: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let pid = table.current_pid();
    let mut host = WasmHostIO;
    let addr = unsafe { slice::from_raw_parts(addr_ptr, addr_len as usize) };
    let connect_result = match table.get_mut(pid) {
        Some(proc) => syscalls::sys_connect(proc, &mut host, fd, addr),
        None => return -(Errno::ESRCH as i32),
    };
    let result = match connect_result {
        Ok(()) => 0,
        Err(Errno::ECONNREFUSED) if addr_len >= 3 => {
            let family = u16::from_le_bytes([addr[0], addr[1]]);
            if family == 2 && addr_len >= 8 {
                // AF_INET loopback
                let ip = [addr[4], addr[5], addr[6], addr[7]];
                if ip == [127, 0, 0, 1] {
                    match cross_process_loopback_connect(table, pid, fd, addr) {
                        Ok(()) => 0,
                        Err(e) => -(e as i32),
                    }
                } else {
                    -(Errno::ECONNREFUSED as i32)
                }
            } else if family == 10 && addr_len >= 28 {
                // AF_INET6 loopback
                match cross_process_loopback_connect6(table, pid, fd, addr) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            } else {
                -(Errno::ECONNREFUSED as i32)
            }
        }
        Err(e) => -(e as i32),
    };
    if let Some((proc, advisory_locks)) = table.process_and_advisory_locks(pid) {
        // WHY: reconnecting an AF_UNIX datagram socket can discard queued
        // messages and their retained SCM_RIGHTS descriptors. Complete those
        // deferred releases in this dispatch before locks or host handles can
        // remain live until an unrelated later syscall.
        syscalls::finish_scm_rights_cleanup(advisory_locks, &mut host);
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    }
    result
}

/// Cross-process loopback TCP connect.
///
/// Searches all processes in the ProcessTable for a listening socket on the
/// target port, then creates global pipe pairs to connect the two processes.
fn cross_process_loopback_connect(
    table: &mut crate::process_table::ProcessTable,
    my_pid: u32,
    fd: i32,
    addr: &[u8],
) -> Result<(), Errno> {
    use crate::pipe::PipeBuffer;
    use crate::socket::{SocketDomain, SocketState, SocketType};
    use wasm_posix_shared::socket::{IPPROTO_IPV6, IPV6_V6ONLY};

    let port = u16::from_be_bytes([addr[2], addr[3]]);
    let ip = [addr[4], addr[5], addr[6], addr[7]];

    // Validate the client and snapshot its process-local socket index before
    // searching or mutating any other process.
    let sock_idx = {
        let proc = table.get(my_pid).ok_or(Errno::ESRCH)?;
        let ofd_idx = syscalls::resolve_io_ofd(proc, fd)?;
        let ofd = proc.ofd_table.get(ofd_idx).ok_or(Errno::EBADF)?;
        if ofd.file_type != FileType::Socket {
            return Err(Errno::ENOTSOCK);
        }
        let sock_idx = (-(ofd.host_handle + 1)) as usize;
        let client_sock = proc.sockets.get(sock_idx).ok_or(Errno::EBADF)?;
        if client_sock.domain != SocketDomain::Inet || client_sock.sock_type != SocketType::Stream {
            return Err(Errno::ECONNREFUSED);
        }
        sock_idx
    };

    // Search ALL processes for a listener on the target port.

    // Find the listener process and socket index
    let mut listener_pid: Option<u32> = None;
    let mut listener_sock_idx: Option<usize> = None;

    // Iterate all processes in REVERSE pid order (skip self).
    // Prefer highest pid — when parent and child both inherit a listener
    // (e.g. FPM master forks worker), the child (worker) is the one
    // that actually calls accept().
    for (pid, target_proc) in table.live_processes_descending() {
        if pid == my_pid {
            continue;
        }
        for idx in 0..target_proc.sockets.len() {
            if let Some(s) = target_proc.sockets.get(idx) {
                if s.state == SocketState::Listening
                    && s.bind_port == port
                    && s.sock_type == SocketType::Stream
                    && match s.domain {
                        SocketDomain::Inet => s.bind_addr == [0, 0, 0, 0] || s.bind_addr == ip,
                        SocketDomain::Inet6 => {
                            s.bind_addr6 == [0; 16]
                                && s.get_option(IPPROTO_IPV6, IPV6_V6ONLY).unwrap_or(0) == 0
                        }
                        SocketDomain::Unix | SocketDomain::Netlink => false,
                    }
                {
                    listener_pid = Some(pid);
                    listener_sock_idx = Some(idx);
                    break;
                }
            }
        }
        if listener_pid.is_some() {
            break;
        }
    }

    let listener_pid = listener_pid.ok_or(Errno::ECONNREFUSED)?;
    let listener_sock_idx = listener_sock_idx.ok_or(Errno::ECONNREFUSED)?;
    let shared_idx = table.get(listener_pid).and_then(|proc| proc.sockets.get(listener_sock_idx))
        .and_then(|socket| socket.shared_backlog_idx).ok_or(Errno::ECONNREFUSED)?;
    unsafe { crate::socket::shared_listener_backlog_table().prepare_push(shared_idx)?; }

    // Allocate two pipe buffers in the GLOBAL pipe table for bidirectional data:
    //   pipe_a: client writes → server reads
    //   pipe_b: server writes → client reads
    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let (pipe_a_idx, pipe_b_idx) = pipe_table.try_alloc_pair(
        PipeBuffer::try_new(65536)?, PipeBuffer::try_new(65536)?,
    )?;

    // Get the current process again (table borrow was released)
    let proc = table.get_mut(my_pid).ok_or(Errno::ESRCH)?;

    // Set up client socket (in current process)
    let client_sock = proc.sockets.get(sock_idx).ok_or(Errno::EBADF)?;
    let client_addr = if client_sock.bind_addr == [0; 4] {
        [127, 0, 0, 1]
    } else {
        client_sock.bind_addr
    };
    let mut client_port = client_sock.bind_port;
    drop(client_sock);
    if client_port == 0 {
        client_port = proc.next_ephemeral_port;
        proc.next_ephemeral_port = proc.next_ephemeral_port.wrapping_add(1);
        if proc.next_ephemeral_port == 0 {
            proc.next_ephemeral_port = 49152;
        }
    }

    let mut client = proc.sockets.get_mut(sock_idx).ok_or(Errno::EBADF)?;
    client.send_buf_idx = Some(pipe_a_idx);
    client.recv_buf_idx = Some(pipe_b_idx);
    client.state = SocketState::Connected;
    client.peer_addr = ip;
    client.peer_port = port;
    client.global_pipes = true; // pipes are in global pipe table
    if client.bind_port == 0 {
        client.bind_port = client_port;
        client.bind_addr = [127, 0, 0, 1];
    }

    drop(client);

    // Push the connection metadata to the listener's shared accept queue.
    // The accepting process (any of the listener's fork-inherited copies)
    // creates its own accepted SocketInfo lazily in sys_accept.
    let listener_proc = table.get_mut(listener_pid).ok_or(Errno::ESRCH)?;
    let listener_sock = listener_proc
        .sockets
        .get(listener_sock_idx)
        .ok_or(Errno::ECONNREFUSED)?;
    let shared_idx = listener_sock
        .shared_backlog_idx
        .ok_or(Errno::ECONNREFUSED)?;
    let accept_wake_idx = listener_sock.accept_wake_idx;

    let pc = crate::socket::PendingConnection {
        local_addr: [127,0,0,1],
        peer_addr: client_addr,
        peer_addr6: [0; 16],
        peer_is_ipv6: false,
        peer_port: client_port,
        peer_cred: None,
        recv_pipe_idx: pipe_a_idx, // server reads client's writes
        send_pipe_idx: pipe_b_idx, // server writes to client's reads
        host_connection_id: 0,
    };
    if !unsafe { crate::socket::shared_listener_backlog_table().publish_prepared(shared_idx, pc) } {
        return Err(Errno::ECONNREFUSED);
    }

    if let Some(idx) = accept_wake_idx {
        crate::wakeup::push_accept(idx);
    }

    Ok(())
}

/// Cross-process AF_INET6 loopback connect. The listener's shared backlog
/// carries a native IPv6 peer address so accept/getpeername retain the family
/// and do not collapse the connection onto the IPv4 host bridge.
fn cross_process_loopback_connect6(
    table: &mut crate::process_table::ProcessTable,
    my_pid: u32,
    fd: i32,
    addr: &[u8],
) -> Result<(), Errno> {
    use crate::pipe::PipeBuffer;
    use crate::socket::{SocketDomain, SocketState, SocketType};

    let port = u16::from_be_bytes([addr[2], addr[3]]);
    let mut ip = [0u8; 16];
    ip.copy_from_slice(&addr[8..24]);
    let loopback = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    if ip == [0; 16] {
        ip = loopback;
    }
    if ip != loopback {
        return Err(Errno::ECONNREFUSED);
    }

    let sock_idx = {
        let proc = table.get(my_pid).ok_or(Errno::ESRCH)?;
        let ofd_idx = syscalls::resolve_io_ofd(proc, fd)?;
        let ofd = proc.ofd_table.get(ofd_idx).ok_or(Errno::EBADF)?;
        if ofd.file_type != FileType::Socket {
            return Err(Errno::ENOTSOCK);
        }
        let sock_idx = (-(ofd.host_handle + 1)) as usize;
        let client_sock = proc.sockets.get(sock_idx).ok_or(Errno::EBADF)?;
        if client_sock.domain != SocketDomain::Inet6 || client_sock.sock_type != SocketType::Stream
        {
            return Err(Errno::ECONNREFUSED);
        }
        sock_idx
    };
    let mut listener = None;
    for (pid, target_proc) in table.live_processes_descending() {
        if pid == my_pid {
            continue;
        }
        for idx in 0..target_proc.sockets.len() {
            let Some(sock) = target_proc.sockets.get(idx) else {
                continue;
            };
            if sock.domain == SocketDomain::Inet6
                && sock.sock_type == SocketType::Stream
                && sock.state == SocketState::Listening
                && sock.bind_port == port
                && (sock.bind_addr6 == [0; 16] || sock.bind_addr6 == ip)
            {
                listener = Some((pid, idx));
                break;
            }
        }
        if listener.is_some() {
            break;
        }
    }
    let (listener_pid, listener_sock_idx) = listener.ok_or(Errno::ECONNREFUSED)?;
    let shared_idx = table.get(listener_pid).and_then(|proc| proc.sockets.get(listener_sock_idx))
        .and_then(|socket| socket.shared_backlog_idx).ok_or(Errno::ECONNREFUSED)?;
    unsafe { crate::socket::shared_listener_backlog_table().prepare_push(shared_idx)?; }

    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let (pipe_a_idx, pipe_b_idx) = pipe_table.try_alloc_pair(
        PipeBuffer::try_new(65536)?, PipeBuffer::try_new(65536)?,
    )?;

    let client_proc = table.get_mut(my_pid).ok_or(Errno::ESRCH)?;
    let client_sock = client_proc.sockets.get(sock_idx).ok_or(Errno::EBADF)?;
    let client_addr6 = if client_sock.bind_addr6 == [0; 16] {
        loopback
    } else {
        client_sock.bind_addr6
    };
    let mut client_port = client_sock.bind_port;
    drop(client_sock);
    if client_port == 0 {
        client_port = client_proc.next_ephemeral_port;
        client_proc.next_ephemeral_port = client_proc.next_ephemeral_port.wrapping_add(1);
        if client_proc.next_ephemeral_port == 0 {
            client_proc.next_ephemeral_port = 49152;
        }
    }
    let mut client = client_proc.sockets.get_mut(sock_idx).ok_or(Errno::EBADF)?;
    client.send_buf_idx = Some(pipe_a_idx);
    client.recv_buf_idx = Some(pipe_b_idx);
    client.state = SocketState::Connected;
    client.peer_addr6 = ip;
    client.peer_port = port;
    client.global_pipes = true;
    if client.bind_port == 0 {
        client.bind_addr6 = loopback;
        client.bind_port = client_port;
    }
    drop(client);

    let listener_proc = table.get_mut(listener_pid).ok_or(Errno::ESRCH)?;
    let listener_sock = listener_proc
        .sockets
        .get(listener_sock_idx)
        .ok_or(Errno::ECONNREFUSED)?;
    let shared_idx = listener_sock
        .shared_backlog_idx
        .ok_or(Errno::ECONNREFUSED)?;
    let accept_wake_idx = listener_sock.accept_wake_idx;
    let pending = crate::socket::PendingConnection {
        local_addr: [0;4],
        peer_addr: [0; 4],
        peer_addr6: client_addr6,
        peer_is_ipv6: true,
        peer_port: client_port,
        peer_cred: None,
        recv_pipe_idx: pipe_a_idx,
        send_pipe_idx: pipe_b_idx,
        host_connection_id: 0,
    };
    if !unsafe { crate::socket::shared_listener_backlog_table().publish_prepared(shared_idx, pending) } {
        return Err(Errno::ECONNREFUSED);
    }
    if let Some(idx) = accept_wake_idx {
        crate::wakeup::push_accept(idx);
    }
    Ok(())
}

/// Collapse a syscall result into the negative-errno convention the exported
/// wrappers return.
fn errno_encoded(result: Result<usize, Errno>) -> i32 {
    match result {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    }
}

/// Finish a machine-local IPv4 UDP send after all direct references into the
/// process table have reached their last use.
///
/// WHY: `get_process*()` returns mutable references backed by the global
/// `UnsafeCell`. Re-entering `PROCESS_TABLE` while one of those references is
/// still live could alias the sender. Callers therefore capture only an owned
/// route, finish retry/signal cleanup, and invoke this helper last.
fn complete_cross_process_loopback_udp(
    route: Option<syscalls::CrossProcessLoopbackUdpRoute>,
    data: &[u8],
) {
    let Some(route) = route else {
        return;
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    syscalls::deliver_cross_process_loopback_udp(table, route, data);
}

#[cfg(test)]
mod socket_wrapper_tests {
    use super::write_getsockopt_bytes;
    use crate::errno::Errno;

    #[test]
    fn getsockopt_copy_honors_short_and_unaligned_lengths() {
        let mut out = [0xaau8; 4];
        let mut length = 2u32;
        write_getsockopt_bytes(out.as_mut_ptr(), &mut length, &[1, 2, 3, 4]).unwrap();
        assert_eq!(out, [1, 2, 0xaa, 0xaa]);
        assert_eq!(length, 2);

        let mut unaligned_storage = [0u8; 5];
        unaligned_storage[1..5].copy_from_slice(&3u32.to_ne_bytes());
        let unaligned_length = unsafe { unaligned_storage.as_mut_ptr().add(1).cast::<u32>() };
        write_getsockopt_bytes(out.as_mut_ptr(), unaligned_length, &[5, 6, 7, 8]).unwrap();
        assert_eq!(&out[..3], &[5, 6, 7]);
        assert_eq!(&unaligned_storage[1..5], &3u32.to_ne_bytes());
    }

    #[test]
    fn getsockopt_copy_rejects_null_guest_pointers() {
        let mut out = [0u8; 4];
        let mut length = 4u32;
        assert_eq!(
            write_getsockopt_bytes(core::ptr::null_mut(), &mut length, &[1, 2, 3, 4]),
            Err(Errno::EFAULT),
        );
        assert_eq!(
            write_getsockopt_bytes(out.as_mut_ptr(), core::ptr::null_mut(), &[1, 2, 3, 4]),
            Err(Errno::EFAULT),
        );
    }
}

/// Send data on a socket. Returns bytes sent or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_send(fd: i32, buf_ptr: *const u8, buf_len: u32, flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let buf = unsafe { slice::from_raw_parts(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_send(proc, &mut host, fd, buf, flags) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    let cross_process_udp = (result >= 0)
        .then(|| syscalls::cross_process_loopback_udp_route(proc, &mut host, fd, None, Default::default()))
        .flatten();
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    complete_cross_process_loopback_udp(cross_process_udp, buf);
    result
}

/// Receive data from a socket. Returns bytes received or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_recv(fd: i32, buf_ptr: *mut u8, buf_len: u32, flags: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    // WHY: a zero-length receive has no destination bytes. Avoid imposing
    // Rust's non-null raw-slice requirement on its semantically unused pointer.
    let buf = if buf_len == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) }
    };
    let result = match syscalls::sys_recv(proc, &mut host, fd, buf, flags) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    syscalls::finish_scm_rights_cleanup(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Shut down a socket. Returns 0 on success, negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_shutdown(fd: i32, how: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_shutdown(proc, &mut host, fd, how) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    syscalls::finish_scm_rights_cleanup(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Copy a socket option to the caller without exceeding its guest buffer.
///
/// `optlen` is a value-result parameter: the input bounds the copy and the
/// output reports the number of bytes actually copied, including truncation.
/// Both pointers are required for these option shapes.
fn write_getsockopt_bytes(
    optval_ptr: *mut u8,
    optval_capacity: u32,
    optlen_ptr: *mut u32,
    optlen_capacity: u32,
    value: &[u8],
) -> Result<(), Errno> {
    if optval_ptr.is_null() || optlen_ptr.is_null() {
        return Err(Errno::EFAULT);
    }
    if optlen_capacity != wasm_posix_shared::kernel_scratch_wire::SOCKLEN_BYTES {
        return Err(Errno::EINVAL);
    }

    let available = unsafe { core::ptr::read_unaligned(optlen_ptr) as usize };
    if available > optval_capacity as usize {
        return Err(Errno::EFAULT);
    }
    let write_len = available.min(value.len());
    if write_len > 0 {
        let out = unsafe { slice::from_raw_parts_mut(optval_ptr, write_len) };
        out.copy_from_slice(&value[..write_len]);
    }
    unsafe { core::ptr::write_unaligned(optlen_ptr, write_len as u32) };
    Ok(())
}

/// Get socket option. Returns 0 on success, negative errno on error.
/// Writes the option value to optval_ptr. optlen_ptr points to buffer size
/// on input, receives actual written size on output.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_getsockopt(
    fd: i32,
    level: u32,
    optname: u32,
    optval_ptr: *mut u8,
    optval_capacity: u32,
    optlen_ptr: *mut u32,
    optlen_capacity: u32,
) -> i32 {
    use wasm_posix_shared::socket::*;
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };

    // Handle struct tcp_info (TCP_INFO)
    if level == IPPROTO_TCP && optname == TCP_INFO {
        let result = match syscalls::sys_getsockopt_tcp_info(proc, fd) {
            Ok(info_buf) => match write_getsockopt_bytes(
                optval_ptr,
                optval_capacity,
                optlen_ptr,
                optlen_capacity,
                &info_buf,
            ) {
                Ok(()) => 0,
                Err(e) => -(e as i32),
            },
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle struct linger (SO_LINGER).
    if level == SOL_SOCKET && optname == SO_LINGER {
        let result = match syscalls::sys_getsockopt_linger(proc, fd) {
            Ok((l_onoff, l_linger)) => {
                let mut tmp = [0u8; 8];
                tmp[0..4].copy_from_slice(&l_onoff.to_le_bytes());
                tmp[4..8].copy_from_slice(&l_linger.to_le_bytes());
                match write_getsockopt_bytes(
                    optval_ptr,
                    optval_capacity,
                    optlen_ptr,
                    optlen_capacity,
                    &tmp,
                ) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            }
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle struct ucred { pid_t pid; uid_t uid; gid_t gid; } (SO_PEERCRED).
    // 12 bytes, three little-endian u32s. libwayland's wl_client_create fails
    // outright if this errors, so every accepted Wayland client depends on it.
    if level == SOL_SOCKET && optname == SO_PEERCRED {
        let result = match syscalls::sys_getsockopt_peercred(proc, fd) {
            Ok((pid, uid, gid)) => {
                let mut tmp = [0u8; 12];
                tmp[0..4].copy_from_slice(&pid.to_le_bytes());
                tmp[4..8].copy_from_slice(&uid.to_le_bytes());
                tmp[8..12].copy_from_slice(&gid.to_le_bytes());
                match write_getsockopt_bytes(
                    optval_ptr,
                    optval_capacity,
                    optlen_ptr,
                    optlen_capacity,
                    &tmp,
                ) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            }
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle string-valued SO_BINDTODEVICE.
    if level == SOL_SOCKET && optname == SO_BINDTODEVICE {
        let result = match syscalls::sys_getsockopt_bindtodevice(proc, fd) {
            Ok(mut value) => {
                let written = (|| {
                    if !value.is_empty() { value.try_push(0)?; }
                    write_getsockopt_bytes(
                    optval_ptr,
                    optval_capacity,
                    optlen_ptr,
                    optlen_capacity,
                    &value,
                    )
                })();
                match written {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            }
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle string-valued TCP_CONGESTION.
    if level == IPPROTO_TCP && optname == TCP_CONGESTION {
        let result = match syscalls::sys_getsockopt_tcp_congestion(proc, fd) {
            Ok(mut name) => {
                let written = (|| {
                    name.try_push(0)?;
                    write_getsockopt_bytes(
                    optval_ptr,
                    optval_capacity,
                    optlen_ptr,
                    optlen_capacity,
                    &name,
                    )
                })();
                match written {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            }
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle struct timeval options (SO_RCVTIMEO, SO_SNDTIMEO), accepting
    // both musl's wasm32 time64 and wasm64 long64 option numbers.
    if let Some(timeout_optname) = syscalls::canonical_socket_timeout_optname(level, optname) {
        let result = match syscalls::sys_getsockopt_timeout(proc, fd, timeout_optname) {
            Ok(timeout_us) => {
                let tv_sec = (timeout_us / 1_000_000) as i64;
                let tv_usec = (timeout_us % 1_000_000) as i64;
                let mut value = [0u8; 16];
                value[0..8].copy_from_slice(&tv_sec.to_le_bytes());
                value[8..16].copy_from_slice(&tv_usec.to_le_bytes());
                match write_getsockopt_bytes(
                    optval_ptr,
                    optval_capacity,
                    optlen_ptr,
                    optlen_capacity,
                    &value,
                ) {
                    Ok(()) => 0,
                    Err(e) => -(e as i32),
                }
            }
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    let mut host = WasmHostIO;
    let result = match syscalls::sys_getsockopt_with_host(proc, &mut host, fd, level, optname) {
        Ok(val) => match write_getsockopt_bytes(
            optval_ptr,
            optval_capacity,
            optlen_ptr,
            optlen_capacity,
            &val.to_le_bytes(),
        ) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        },
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set socket option. Returns 0 on success, negative errno on error.
/// optval_ptr points to the option value buffer, optlen is its size.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_setsockopt(
    fd: i32,
    level: u32,
    optname: u32,
    optval_ptr: *const u8,
    optlen: u32,
) -> i32 {
    kernel_setsockopt_for_process_width(
        fd,
        level,
        optname,
        optval_ptr,
        optlen,
        size_of::<usize>() as u32,
    )
}

fn kernel_setsockopt_for_process_width(
    fd: i32,
    level: u32,
    optname: u32,
    optval_ptr: *const u8,
    optlen: u32,
    process_pointer_width: u32,
) -> i32 {
    use wasm_posix_shared::socket::*;
    if !matches!(
        process_pointer_width,
        wasm_posix_shared::process_layout::WASM32_POINTER_WIDTH
            | wasm_posix_shared::process_layout::WASM64_POINTER_WIDTH
    ) {
        return -(Errno::EINVAL as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };

    // Handle struct timeval options (SO_RCVTIMEO, SO_SNDTIMEO).
    // Both supported ABIs use two 64-bit fields here: wasm32 uses time64,
    // while wasm64 uses native 64-bit long. Their option numbers differ.
    if let Some(timeout_optname) = syscalls::canonical_socket_timeout_optname(level, optname) {
        if optval_ptr.is_null() || optlen < 16 {
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            return -(Errno::EINVAL as i32);
        }
        let buf = unsafe { slice::from_raw_parts(optval_ptr, 16) };
        let tv_sec = i64::from_le_bytes(buf[0..8].try_into().unwrap());
        let tv_usec = i64::from_le_bytes(buf[8..16].try_into().unwrap());
        if tv_sec < 0 || tv_usec < 0 || tv_usec >= 1_000_000 {
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            return -(Errno::EINVAL as i32);
        }
        let timeout_us = (tv_sec as u64) * 1_000_000 + (tv_usec as u64);
        let result = match syscalls::sys_setsockopt_timeout(proc, fd, timeout_optname, timeout_us) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle struct linger (SO_LINGER).
    if level == SOL_SOCKET && optname == SO_LINGER {
        if optval_ptr.is_null() || optlen < 8 {
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            return -(Errno::EINVAL as i32);
        }
        let buf = unsafe { slice::from_raw_parts(optval_ptr, 8) };
        let l_onoff = i32::from_le_bytes(buf[0..4].try_into().unwrap());
        let l_linger = i32::from_le_bytes(buf[4..8].try_into().unwrap());
        let result = match syscalls::sys_setsockopt_linger(proc, fd, l_onoff, l_linger) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle string-valued SO_BINDTODEVICE.
    if level == SOL_SOCKET && optname == SO_BINDTODEVICE {
        if optval_ptr.is_null() {
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            return -(Errno::EFAULT as i32);
        }
        let buf = unsafe { slice::from_raw_parts(optval_ptr, optlen as usize) };
        let result = match syscalls::sys_setsockopt_bindtodevice(proc, fd, buf) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle string-valued TCP_CONGESTION.
    if level == IPPROTO_TCP && optname == TCP_CONGESTION {
        if optval_ptr.is_null() {
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            return -(Errno::EFAULT as i32);
        }
        let buf = unsafe { slice::from_raw_parts(optval_ptr, optlen as usize) };
        let result = match syscalls::sys_setsockopt_tcp_congestion(proc, fd, buf) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }

    // Handle IPv4 multicast membership/source-filter options. These options
    // carry struct ip_mreq/ip_mreq_source/group_req/group_source_req payloads,
    // not plain integers, so the wrapper must parse the guest ABI buffer.
    if level == IPPROTO_IP
        && matches!(
            optname,
            IP_ADD_MEMBERSHIP
                | IP_DROP_MEMBERSHIP
                | IP_BLOCK_SOURCE
                | IP_UNBLOCK_SOURCE
                | IP_ADD_SOURCE_MEMBERSHIP
                | IP_DROP_SOURCE_MEMBERSHIP
                | MCAST_JOIN_GROUP
                | MCAST_LEAVE_GROUP
                | MCAST_BLOCK_SOURCE
                | MCAST_UNBLOCK_SOURCE
                | MCAST_JOIN_SOURCE_GROUP
                | MCAST_LEAVE_SOURCE_GROUP
        )
    {
        if optval_ptr.is_null() {
            let mut host = WasmHostIO;
            deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
            return -(Errno::EFAULT as i32);
        }
        let buf = unsafe { slice::from_raw_parts(optval_ptr, optlen as usize) };

        let parsed =
            syscalls::parse_ipv4_multicast_request(buf, optname, process_pointer_width);

        let result = match parsed.and_then(|(group, interface_addr, source)| {
            syscalls::sys_setsockopt_ipv4_multicast(
                proc,
                fd,
                optname,
                group,
                interface_addr,
                source,
            )
        }) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        };
        let mut host = WasmHostIO;
        deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
        return result;
    }
    // Read first 4 bytes as u32 value (covers most int-valued options)
    let optval = if !optval_ptr.is_null() && optlen >= 4 {
        let buf = unsafe { slice::from_raw_parts(optval_ptr, 4) };
        u32::from_le_bytes(buf.try_into().unwrap())
    } else if !optval_ptr.is_null() && optlen > 0 {
        // For options smaller than 4 bytes, read what we have
        let buf = unsafe { slice::from_raw_parts(optval_ptr, optlen as usize) };
        let mut val_bytes = [0u8; 4];
        val_bytes[..optlen as usize].copy_from_slice(buf);
        u32::from_le_bytes(val_bytes)
    } else {
        0
    };
    let result = match syscalls::sys_setsockopt(proc, fd, level, optname, optval) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Poll file descriptors. Returns number of ready fds, or negative errno.
/// fds_ptr points to an array of WasmPollFd structs (8 bytes each: i32 fd, i16 events, i16 revents).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_poll(fds_ptr: *mut u8, fds_capacity: u32, nfds: u32, timeout: i32) -> i32 {
    let Some(required_capacity) =
        nfds.checked_mul(core::mem::size_of::<wasm_posix_shared::WasmPollFd>() as u32)
    else {
        return -(Errno::EOVERFLOW as i32);
    };
    if fds_capacity != required_capacity {
        return -(Errno::EINVAL as i32);
    }
    if fds_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    if (fds_ptr as usize) % core::mem::align_of::<wasm_posix_shared::WasmPollFd>() != 0 {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, mut peers, advisory_locks) = unsafe { get_process_peers_and_locks() };
    let fds = unsafe {
        slice::from_raw_parts_mut(fds_ptr as *mut wasm_posix_shared::WasmPollFd, nfds as usize)
    };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_poll_with_peers(proc, &mut host, fds, timeout, &mut peers) {
        Ok(n) => n,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Send data to a specific address. Returns bytes sent or negative errno.
pub fn kernel_sendto(
    fd: i32,
    buf_ptr: *const u8,
    buf_len: u32,
    flags: u32,
    addr_ptr: *const u8,
    addr_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let buf = unsafe { slice::from_raw_parts(buf_ptr, buf_len as usize) };
    let addr = if addr_ptr.is_null() || addr_len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(addr_ptr, addr_len as usize) }
    };
    let result = match syscalls::sys_sendto(proc, &mut host, fd, buf, flags, addr) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    let cross_process_udp = (result >= 0)
        .then(|| {
            syscalls::cross_process_loopback_udp_route(
                proc,
                &mut host,
                fd,
                (!addr.is_empty()).then_some(addr),
                Default::default(),
            )
        })
        .flatten();
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    complete_cross_process_loopback_udp(cross_process_udp, buf);
    result
}

/// Receive data with sender address. Returns bytes received or negative errno.
/// Writes sender address to addr_ptr and address length to addr_len_ptr.
pub fn kernel_recvfrom(
    fd: i32,
    buf_ptr: *mut u8,
    buf_len: u32,
    flags: u32,
    addr_ptr: *mut u8,
    addrlen_ptr: *mut u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    // WHY: a zero-length receive has no destination bytes. Avoid imposing
    // Rust's non-null raw-slice requirement on its semantically unused pointer.
    let buf = if buf_len == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) }
    };
    let address_requested = syscalls::validate_optional_socket_address_output(
        !addr_ptr.is_null(),
        !addrlen_ptr.is_null(),
    );
    let result = match address_requested {
        Err(error) => -(error as i32),
        Ok(address_requested) => {
            // addrlen_ptr is a channel-rewritten pointer only for an active
            // address result. A caller may supply arbitrary ignored bits when
            // addr_ptr is null.
            let addr_len = if address_requested {
                unsafe { *addrlen_ptr }
            } else {
                0
            };
            let addr_buf = if addr_len > 0 {
                unsafe { slice::from_raw_parts_mut(addr_ptr, addr_len as usize) }
            } else {
                &mut []
            };
            match syscalls::sys_recvfrom(proc, &mut host, fd, buf, flags, addr_buf) {
                Ok((n, actual_addr_len)) => {
                    if address_requested {
                        unsafe {
                            *addrlen_ptr = actual_addr_len as u32;
                        }
                    }
                    n as i32
                }
                Err(e) => -(e as i32),
            }
        }
    };
    syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// time() - returns seconds since epoch as i64.
pub fn kernel_time() -> i64 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_time(proc, &mut host) {
        Ok(t) => t,
        Err(e) => -(e as i64),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// openat() - open relative to directory fd.
/// Returns fd on success, negative errno on error.
pub fn kernel_openat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    flags: u32,
    mode: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_openat(proc, &mut host, dirfd, path, flags, mode) {
        Ok(fd) => fd,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fstatat() - stat relative to directory fd.
/// Returns 0 on success, negative errno on error.
pub fn kernel_fstatat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    stat_ptr: *mut u8,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_fstatat(proc, &mut host, dirfd, path, flags) {
        Ok(stat) => match write_process_stat(stat_ptr, &stat) {
            Ok(()) => 0,
            Err(error) => -(error as i32),
        },
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// unlinkat() - unlink relative to directory fd.
/// Returns 0 on success, negative errno on error.
pub fn kernel_unlinkat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_unlinkat(proc, &mut host, dirfd, path, flags) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// mkdirat() - mkdir relative to directory fd.
/// Returns 0 on success, negative errno on error.
pub fn kernel_mkdirat(dirfd: i32, path_ptr: *const u8, path_len: u32, mode: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_mkdirat(proc, &mut host, dirfd, path, mode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// renameat() - rename relative to directory fds.
/// Returns 0 on success, negative errno on error.
pub fn kernel_renameat(
    olddirfd: i32,
    old_ptr: *const u8,
    old_len: u32,
    newdirfd: i32,
    new_ptr: *const u8,
    new_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let oldpath = unsafe { slice::from_raw_parts(old_ptr, old_len as usize) };
    let newpath = unsafe { slice::from_raw_parts(new_ptr, new_len as usize) };
    let result = match syscalls::sys_renameat(proc, &mut host, olddirfd, oldpath, newdirfd, newpath)
    {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// Terminal / ioctl exports
// ---------------------------------------------------------------------------

/// Get terminal attributes. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_tcgetattr(fd: i32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    if buf_len != wasm_posix_shared::ioctl_contract::TERMIOS_SIZE {
        return -(Errno::EINVAL as i32);
    }
    if buf_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_tcgetattr(proc, fd, buf) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set terminal attributes. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_tcsetattr(fd: i32, action: u32, buf_ptr: *const u8, buf_len: u32) -> i32 {
    if buf_len != wasm_posix_shared::ioctl_contract::TERMIOS_SIZE {
        return -(Errno::EINVAL as i32);
    }
    if buf_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { core::slice::from_raw_parts(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_tcsetattr(proc, fd, action, buf) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Perform an ioctl operation. Returns 0 on success, or negative errno on error.
///
/// `buf_len` is part of the request contract, not an allocation hint. The
/// process pointer width selects native request layouts such as drm_version.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ioctl(
    fd: i32,
    request: u32,
    buf_ptr: *mut u8,
    buf_len: u32,
    process_pointer_width: u32,
) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.current_pid() == 0 {
        panic!("no current process in table");
    }
    let mut host = WasmHostIO;
    let mut dispatched = false;
    let result = {
        let mut ioctl = |buf: &mut [u8]| {
            dispatched = true;
            table.ioctl(&mut host, fd, request, buf)
        };
        match wasm_posix_shared::ioctl_contract::request_contract(request) {
            Some(contract) => (|| {
                let pointer_width = u8::try_from(process_pointer_width)
                    .ok()
                    .filter(|width| *width == 4 || *width == 8)
                    .ok_or(Errno::EINVAL)?;
                let expected_size = contract
                    .size_for_pointer_width(pointer_width)
                    .ok_or(Errno::EOVERFLOW)?;
                use wasm_posix_shared::ioctl_contract::IoctlArgKind;
                match contract.arg_kind {
                    IoctlArgKind::None => {
                        if buf_len != 0 {
                            Err(Errno::EINVAL)
                        } else {
                            ioctl(&mut [])
                        }
                    }
                    IoctlArgKind::ScalarI32 => {
                        if buf_len != 0 {
                            Err(Errno::EINVAL)
                        } else {
                            // WHY: scalar ioctl arguments occupy the same channel
                            // slot as pointers. Decode the value without ever
                            // treating it as an address.
                            let mut scalar = (buf_ptr as usize as u32).to_le_bytes();
                            ioctl(&mut scalar)
                        }
                    }
                    IoctlArgKind::Pointer => {
                        if buf_len != expected_size {
                            Err(Errno::EINVAL)
                        } else if buf_ptr.is_null() {
                            Err(Errno::EFAULT)
                        } else {
                            let buf = unsafe {
                                core::slice::from_raw_parts_mut(buf_ptr, expected_size as usize)
                            };
                            ioctl(buf)
                        }
                    }
                }
            })(),
            // Unknown requests stage no caller pointer. Let the fd/device path
            // choose EBADF/ENOTTY/ENOSYS using an empty slice.
            None => ioctl(&mut []),
        }
    };
    if !dispatched {
        // Layout rejection still finishes the caller's existing signal path.
        let (proc, locks) = table
            .current_process_and_advisory_locks()
            .expect("current ioctl caller disappeared");
        deliver_pending_signals_with_locks(proc, locks, &mut host);
    }
    let result = match result {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    result
}

/// Channel dispatcher implementation with the complete target-width `arg2`
/// value retained for the PR_SET_NAME/PR_GET_NAME pointer cases.
fn kernel_prctl_from_channel(option: u32, arg2: usize, _arg3: *mut u8, _arg4: u32) -> i32 {
    use wasm_posix_shared::{kernel_scratch_wire, prctl};

    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    // For the two thread-name operations, arg2 is the pointer to the
    // generated fixed-size name buffer. The other prctl args are
    // option-specific and may be garbage for options that don't use them.
    let is_name_operation = option == prctl::PR_SET_NAME || option == prctl::PR_GET_NAME;
    let buf = if is_name_operation && arg2 != 0 {
        unsafe {
            core::slice::from_raw_parts_mut(
                arg2 as *mut u8,
                kernel_scratch_wire::PRCTL_NAME_BYTES as usize,
            )
        }
    } else {
        &mut []
    };
    let result = match syscalls::sys_prctl(proc, option, arg2 as u32, buf) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set file creation mask. Returns the previous mask value.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_umask(mask: u32) -> u32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = syscalls::sys_umask(proc, mask);
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get system identification. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_uname(buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_uname(buf, proc.pointer_width) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// `klogctl`: read or discard kernel log records.
///
/// Returns the bytes copied for a read action, a byte count for a size
/// action, 0 for a bare clear, or a negative errno.
///
/// Not a Wasm export: the libc glue reaches it through the syscall channel's
/// dispatch table, and no host path calls it, so exporting it would only widen
/// the kernel's surface.
///
/// `buf_ptr` is either null or the start of `len` writable bytes of channel
/// scratch whose extent `channel_mut_ptr!` has already proved at the dispatch
/// site; this is the same contract every other pointer-taking arm here has.
/// Extension request `GROUPED_SIDE_MODULE_V1`: admit the side-module
/// variant open at `fd` as the translation of the library whose SHA-256 is
/// at `source_ptr`, and write the admitted variant's SHA-256 to `out_ptr`.
/// Both buffers are 32 bytes, staged by the request's descriptor.
pub fn kernel_admit_side_module_variant(fd: i32, source_ptr: *const u8, out_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let source: [u8; 32] = unsafe { core::slice::from_raw_parts(source_ptr, 32) }.try_into().unwrap();
    let mut host = WasmHostIO;
    let result = match crate::side_module_variant::admit_variant(proc, &mut host, fd, &source) {
        Ok(digest) => {
            unsafe { core::slice::from_raw_parts_mut(out_ptr, 32) }.copy_from_slice(&digest);
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

pub fn kernel_syslog(action: i32, buf_ptr: *mut u8, len: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    // `None` means the caller supplied no usable buffer: a negative length,
    // which is not a size, or a null pointer for an argument it left out. The
    // read actions refuse that; the size and clear actions never look.
    // A zero length gets a valid empty slice instead of a null pointer,
    // because Rust requires a non-null aligned address even for an empty
    // borrow, and because the channel canonicalizes an empty borrow to the
    // scratch allocation's start rather than passing the caller's own null.
    let mut empty: [u8; 0] = [];
    let buf = if len < 0 || buf_ptr.is_null() {
        None
    } else if len == 0 {
        Some(&mut empty[..])
    } else {
        Some(unsafe { core::slice::from_raw_parts_mut(buf_ptr, len as usize) })
    };
    let uid = syscalls::sys_geteuid(proc);
    let result = match syscalls::sys_syslog(action, buf, uid) {
        Ok(value) => value,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get configurable system variables. Returns the value on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_sysconf(name: i32) -> i64 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_sysconf(name) {
        Ok(val) => val,
        Err(e) => -(e as i64),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Truncate a file to a specified length. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_ftruncate(fd: i32, length: i64) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_ftruncate(proc, &mut host, fd, length) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Synchronize file state to storage. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fsync(fd: i32) -> i32 {
    // Mapped stores reach the file before it is synchronized; see
    // `fence_channel_storage`.
    if let Err(error) = fence_current_fd(fd) {
        return -(error as i32);
    }
    let publication = flush_rootfs_file_mappings(fd);
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match publication.and_then(|()| syscalls::sys_fsync(proc, &mut host, fd)) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Truncate a file to a specified length (path-based). Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_truncate(path_ptr: *const u8, path_len: u32, length: i64) -> i32 {
    // Mapped stores reach the file before it is truncated, so bytes past the
    // new size are dropped rather than republished later; see
    // `fence_channel_storage`.
    if let Err(error) = fence_all_mapped_files() {
        return -(error as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_truncate(proc, &mut host, path, length) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Synchronize file data to storage (alias for fsync). Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fdatasync(fd: i32) -> i32 {
    // Mapped stores reach the file before it is synchronized; see
    // `fence_channel_storage`.
    if let Err(error) = fence_current_fd(fd) {
        return -(error as i32);
    }
    let publication = flush_rootfs_file_mappings(fd);
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match publication.and_then(|()| syscalls::sys_fdatasync(proc, &mut host, fd)) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change file mode via file descriptor. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fchmod(fd: i32, mode: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_fchmod(proc, &mut host, fd, mode) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Change file owner and group via file descriptor. Returns 0 on success, or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fchown(fd: i32, uid: u32, gid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_fchown(proc, &mut host, fd, uid, gid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// Scatter/gather I/O, walked in the caller's own address space.
//
// The POSIX semantics live in `syscalls::sys_vector_io`, where they can be
// tested natively. These adapters are the channel shell: they take the ambient
// process/tid authority, name the caller's pointer width, and deliver signals.

fn caller_pointer_width_byte(pointer_width: u32) -> Result<u8, Errno> {
    match pointer_width {
        4 => Ok(4),
        8 => Ok(8),
        _ => Err(Errno::EINVAL),
    }
}

fn joined_positioned_offset(offset_lo: u32, offset_hi: i32) -> i64 {
    ((offset_hi as i64) << 32) | (offset_lo as u64 as i64)
}

fn channel_vector_io(
    syscall_nr: u32,
    fd: i32,
    iov_addr: u64,
    iovcnt: u32,
    pointer_width: u32,
    kind: syscalls::VectorIoKind,
) -> ChannelDispatchOutcome {
    let (_gkl, tid, proc, advisory_locks) = unsafe { get_process_tid_and_advisory_locks() };
    let mut host = WasmHostIO;

    let result = match caller_pointer_width_byte(pointer_width) {
        Err(error) => Err(error),
        Ok(width) => syscalls::sys_vector_io(
            proc,
            &mut host,
            advisory_locks,
            tid,
            syscall_nr,
            fd,
            iov_addr,
            iovcnt,
            width,
            kind,
        ),
    };

    syscalls::drain_deferred_scm_rights_releases(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    guest_io_result(result)
}

/// writev -- gather the caller's buffers and write them as one operation.
fn channel_writev(fd: i32, iov_addr: u64, iovcnt: u32, pointer_width: u32) -> i32 {
    channel_vector_io(
        wasm_posix_shared::Syscall::Writev as u32,
        fd,
        iov_addr,
        iovcnt,
        pointer_width,
        syscalls::VectorIoKind::Write,
    ).export_result
}

/// readv -- one read, whose returned prefix scatters into the caller's buffers.
fn channel_readv(fd: i32, iov_addr: u64, iovcnt: u32, pointer_width: u32) -> i32 {
    channel_vector_io(
        wasm_posix_shared::Syscall::Readv as u32,
        fd,
        iov_addr,
        iovcnt,
        pointer_width,
        syscalls::VectorIoKind::Read,
    ).export_result
}

/// Accept only the `RWF_*` flags this kernel implements.
///
/// Linux refuses an unimplemented `RWF_*` bit with `EOPNOTSUPP` rather than
/// performing the transfer without the requested behaviour, and so does this:
/// a caller that asked for `RWF_DSYNC` and received an unsynchronized write
/// would have been told a lie. Only `RWF_NOWAIT` has behaviour behind it here.
fn checked_rwf_flags(syscall_nr: u32, args: &[i64; 6]) -> Result<u32, Errno> {
    wasm_posix_shared::rwf_flags::check_rwf_flags(channel_scalar::u32_argument(
        syscall_nr, args, 5,
    ))
}

/// preadv/preadv2 -- positioned scatter read. The offset arrives split.
fn channel_preadv(
    syscall_nr: u32,
    fd: i32,
    iov_addr: u64,
    iovcnt: u32,
    offset_lo: u32,
    offset_hi: i32,
    pointer_width: u32,
) -> i32 {
    channel_vector_io(
        syscall_nr,
        fd,
        iov_addr,
        iovcnt,
        pointer_width,
        syscalls::VectorIoKind::Pread {
            offset: joined_positioned_offset(offset_lo, offset_hi),
        },
    ).export_result
}

/// pwritev/pwritev2 -- positioned gather write. The offset arrives split.
fn channel_pwritev(
    syscall_nr: u32,
    fd: i32,
    iov_addr: u64,
    iovcnt: u32,
    offset_lo: u32,
    offset_hi: i32,
    pointer_width: u32,
) -> i32 {
    channel_vector_io(
        syscall_nr,
        fd,
        iov_addr,
        iovcnt,
        pointer_width,
        syscalls::VectorIoKind::Pwrite {
            offset: joined_positioned_offset(offset_lo, offset_hi),
        },
    ).export_result
}

/// sendfile -- copy data between file descriptors.
/// offset_ptr points to an i64 offset (or is null to use current position).
/// Returns total bytes copied or negative errno.
fn kernel_sendfile_with_count(out_fd: i32, in_fd: i32, offset_ptr: *mut u8, count: usize) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    let offset = if offset_ptr.is_null() {
        -1i64
    } else {
        let bytes = unsafe { slice::from_raw_parts(offset_ptr, 8) };
        i64::from_le_bytes(bytes.try_into().unwrap())
    };

    let result = match syscalls::sys_sendfile(proc, &mut host, out_fd, in_fd, offset, count) {
        Ok(n) => {
            // Update offset_ptr if provided
            if !offset_ptr.is_null() && offset >= 0 {
                match syscalls::checked_offset_advance(offset, n) {
                    Ok(new_offset) => {
                        let buf = unsafe { slice::from_raw_parts_mut(offset_ptr, 8) };
                        buf.copy_from_slice(&new_offset.to_le_bytes());
                        n as i32
                    }
                    Err(error) => -(error as i32),
                }
            } else {
                n as i32
            }
        }
        Err(e) => -(e as i32),
    };
    // WHY: sendfile without an explicit input offset consumes through the
    // ordinary read path. Crossing stream ancillary data discards its
    // SCM_RIGHTS, so direct callers need the same cleanup as channel dispatch.
    syscalls::finish_scm_rights_cleanup(advisory_locks, &mut host);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// statx -- extended file stat.
/// Delegates to fstatat and fills the statx buffer from WasmStat.
/// Serializes Kandelo's fixed-width statx layout for both guest data models.
/// Returns 0 on success, negative errno on error.
pub fn kernel_statx(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    flags: u32,
    mask: u32,
    statx_ptr: *mut u8,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };

    let result = match syscalls::sys_statx(proc, &mut host, dirfd, path, flags, mask) {
        Ok(st) => {
            let buf = unsafe { slice::from_raw_parts_mut(statx_ptr, 256) };
            match crate::process_wire::write_statx(buf, &st) {
                Ok(()) => 0,
                Err(error) => -(error as i32),
            }
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Get resource limits. Writes soft and hard limits as two u64 LE values (16 bytes) to rlim_ptr.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_getrlimit(resource: u32, rlim_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_getrlimit(proc, resource) {
        Ok((soft, hard)) => {
            let buf = unsafe { core::slice::from_raw_parts_mut(rlim_ptr, 16) };
            buf[0..8].copy_from_slice(&soft.to_le_bytes());
            buf[8..16].copy_from_slice(&hard.to_le_bytes());
            0
        }
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Set resource limits. Reads soft and hard limits as two u64 LE values (16 bytes) from rlim_ptr.
/// Returns 0 on success, or negative errno on error.
pub fn kernel_setrlimit(resource: u32, rlim_ptr: *const u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let buf = unsafe { core::slice::from_raw_parts(rlim_ptr, 16) };
    let soft = u64::from_le_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ]);
    let hard = u64::from_le_bytes([
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
    ]);
    let result = match syscalls::sys_setrlimit(proc, resource, soft, hard) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// Phase 12: Remaining *at() variants
// ---------------------------------------------------------------------------

/// faccessat — check file accessibility relative to directory fd.
pub fn kernel_faccessat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    amode: u32,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_faccessat(proc, &mut host, dirfd, path, amode, flags) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fchmodat — change file mode relative to directory fd.
pub fn kernel_fchmodat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    mode: u32,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_fchmodat(proc, &mut host, dirfd, path, mode, flags) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fchownat — change file owner/group relative to directory fd.
pub fn kernel_fchownat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    uid: u32,
    gid: u32,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let result = match syscalls::sys_fchownat(proc, &mut host, dirfd, path, uid, gid, flags) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// linkat — create hard link relative to directory fds.
pub fn kernel_linkat(
    olddirfd: i32,
    old_ptr: *const u8,
    old_len: u32,
    newdirfd: i32,
    new_ptr: *const u8,
    new_len: u32,
    flags: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let oldpath = unsafe { slice::from_raw_parts(old_ptr, old_len as usize) };
    let newpath = unsafe { slice::from_raw_parts(new_ptr, new_len as usize) };
    let result =
        match syscalls::sys_linkat(proc, &mut host, olddirfd, oldpath, newdirfd, newpath, flags) {
            Ok(()) => 0,
            Err(e) => -(e as i32),
        };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// symlinkat — create symbolic link relative to directory fd.
pub fn kernel_symlinkat(
    target_ptr: *const u8,
    target_len: u32,
    newdirfd: i32,
    link_ptr: *const u8,
    link_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let target = unsafe { slice::from_raw_parts(target_ptr, target_len as usize) };
    let linkpath = unsafe { slice::from_raw_parts(link_ptr, link_len as usize) };
    let result = match syscalls::sys_symlinkat(proc, &mut host, target, newdirfd, linkpath) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// readlinkat — read symbolic link relative to directory fd.
pub fn kernel_readlinkat(
    dirfd: i32,
    path_ptr: *const u8,
    path_len: u32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_readlinkat(proc, &mut host, dirfd, path, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// Phase 12: select()
// ---------------------------------------------------------------------------

/// select — synchronous I/O multiplexing.
///
/// Each present bitmap uses the validated channel slot capacity for nfds.
/// Returns the number of ready bits across the sets, or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_select(
    nfds: i32,
    readfds_ptr: *mut u8,
    readfds_capacity: u32,
    writefds_ptr: *mut u8,
    writefds_capacity: u32,
    exceptfds_ptr: *mut u8,
    exceptfds_capacity: u32,
    timeout_ms: i32,
) -> i32 {
    let (_gkl, proc, mut peers, advisory_locks) = unsafe { get_process_peers_and_locks() };

    let Ok(fd_set_bytes) = wasm_posix_shared::select::slot_bytes(nfds as i64) else {
        return -(Errno::EINVAL as i32);
    };
    let pointer_range = |ptr: *mut u8, capacity: u32| -> Result<Option<(usize, usize)>, Errno> {
        if ptr.is_null() {
            return if capacity == 0 {
                Ok(None)
            } else {
                Err(Errno::EINVAL)
            };
        }
        if capacity as usize != fd_set_bytes {
            return Err(Errno::EINVAL);
        }
        let start = ptr as usize;
        let end = start.checked_add(fd_set_bytes).ok_or(Errno::EFAULT)?;
        Ok(Some((start, end)))
    };
    let read_range = match pointer_range(readfds_ptr, readfds_capacity) {
        Ok(range) => range,
        Err(error) => return -(error as i32),
    };
    let write_range = match pointer_range(writefds_ptr, writefds_capacity) {
        Ok(range) => range,
        Err(error) => return -(error as i32),
    };
    let except_range = match pointer_range(exceptfds_ptr, exceptfds_capacity) {
        Ok(range) => range,
        Err(error) => return -(error as i32),
    };
    let ranges = [read_range, write_range, except_range];
    for left in 0..ranges.len() {
        let Some((left_start, left_end)) = ranges[left] else {
            continue;
        };
        for right in left + 1..ranges.len() {
            let Some((right_start, right_end)) = ranges[right] else {
                continue;
            };
            if left_start < right_end && left_end > right_start {
                return -(Errno::EINVAL as i32);
            }
        }
    }

    let readfds = if readfds_ptr.is_null() {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts_mut(readfds_ptr, fd_set_bytes) })
    };
    let writefds = if writefds_ptr.is_null() {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts_mut(writefds_ptr, fd_set_bytes) })
    };
    let exceptfds = if exceptfds_ptr.is_null() {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts_mut(exceptfds_ptr, fd_set_bytes) })
    };

    let mut host = WasmHostIO;
    let result = match syscalls::sys_select_with_peers(
        proc, &mut host, nfds, readfds, writefds, exceptfds, timeout_ms, &mut peers,
    ) {
        Ok(n) => n,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// Phase 12: setuid/setgid/seteuid/setegid
// ---------------------------------------------------------------------------

/// setuid — set real and effective user ID.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_setuid(uid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setuid(proc, uid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// setgid — set real and effective group ID.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_setgid(gid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setgid(proc, gid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// seteuid — set effective user ID.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_seteuid(euid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_seteuid(proc, euid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// setegid — set effective group ID.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_setegid(egid: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let result = match syscalls::sys_setegid(proc, egid) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// Phase 12: getrusage
// ---------------------------------------------------------------------------

/// getrusage — get resource usage. Writes the shared fixed-width wire record.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_getrusage(who: i32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    if buf_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, tid, proc, advisory_locks) = unsafe { get_process_tid_and_advisory_locks() };
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_getrusage(proc, &mut host, tid, who, buf) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// realpath
// ---------------------------------------------------------------------------

/// realpath — resolve canonical path. Returns bytes written, or negative errno.
pub fn kernel_realpath(
    path_ptr: *const u8,
    path_len: u32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let result = match syscalls::sys_realpath(proc, &mut host, path, buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Returns 1 if this process is a fork child (should exec on startup), 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_is_fork_child() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    if proc.fork_child {
        1
    } else {
        0
    }
}

/// Read the saved fork exec path into buf. Returns bytes written, or negative errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fork_exec_path(buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    match &proc.fork_exec_path {
        Some(path) => {
            let len = path.len().min(buf_len as usize);
            let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, len) };
            buf.copy_from_slice(&path[..len]);
            len as i32
        }
        None => 0,
    }
}

/// Read fork exec argv[idx] into buf. Returns bytes written, 0 if index out of range.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fork_exec_argv(idx: u32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    match &proc.fork_exec_argv {
        Some(argv) => {
            if (idx as usize) < argv.len() {
                let arg = &argv[idx as usize];
                let len = arg.len().min(buf_len as usize);
                let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, len) };
                buf.copy_from_slice(&arg[..len]);
                len as i32
            } else {
                0
            }
        }
        None => 0,
    }
}

/// Return the number of fork exec argv entries, or 0 if none.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fork_exec_argc() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    match &proc.fork_exec_argv {
        Some(argv) => argv.len() as i32,
        None => 0,
    }
}

/// Apply saved fork fd actions (dup2, close). Returns 0 on success, negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_apply_fork_fd_actions() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let actions = core::mem::take(&mut proc.fork_fd_actions);
    for action in actions {
        match action {
            crate::process::FdAction::Dup2 { old_fd, new_fd } => {
                if let Err(e) =
                    syscalls::sys_dup2_with_locks(proc, advisory_locks, &mut host, old_fd, new_fd)
                {
                    return -(e as i32);
                }
            }
            crate::process::FdAction::Close { fd } => {
                if let Err(e) = syscalls::sys_close_implicit_with_locks(
                    proc,
                    advisory_locks,
                    &mut host,
                    fd,
                ) {
                    return -(e as i32);
                }
            }
            crate::process::FdAction::Open {
                fd,
                ref path,
                flags,
                mode,
            } => match syscalls::sys_open(proc, &mut host, &path, flags as u32, mode as u32) {
                Ok(opened_fd) => {
                    if opened_fd != fd {
                        if let Err(e) = syscalls::sys_dup2_with_locks(
                            proc,
                            advisory_locks,
                            &mut host,
                            opened_fd,
                            fd,
                        ) {
                            return -(e as i32);
                        }
                        let _ = syscalls::sys_close_implicit_with_locks(
                            proc,
                            advisory_locks,
                            &mut host,
                            opened_fd,
                        );
                    }
                }
                Err(e) => return -(e as i32),
            },
        }
    }
    // Clear fork_child flag after applying actions
    proc.fork_child = false;
    0
}

/// Clear saved fork exec state (path, argv, fd_actions).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clear_fork_exec() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    proc.fork_exec_path = None;
    proc.fork_exec_argv = None;
    proc.fork_fd_actions.truncate(0);
    proc.fork_child = false;
    0
}

// ---------------------------------------------------------------------------
// alarm
// ---------------------------------------------------------------------------

/// Schedule a SIGALRM after `seconds` seconds.
/// Returns the number of seconds remaining from a previous alarm, or negative errno.
pub fn kernel_alarm(seconds: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_alarm(proc, &mut host, seconds) {
        Ok(remaining) => remaining as i32,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// setitimer / getitimer
// ---------------------------------------------------------------------------

/// setitimer -- set interval timer.
///
/// `new_ptr` and `old_ptr` name the kernel-facing four-native-`long` timer
/// record. wasm32 musl translates its public time64 `itimerval` to this record;
/// wasm64 passes its 32-byte native record directly.
/// Returns 0 on success, negative errno on error.
pub fn kernel_setitimer(
    which: u32,
    new_ptr: *const u8,
    old_ptr: *mut u8,
    process_pointer_width: i64,
) -> i32 {
    use crate::process_wire::ProcessDataModel;

    let model = match ProcessDataModel::from_width(process_pointer_width) {
        Ok(model) => model,
        Err(error) => return -(error as i32),
    };
    if new_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    // WHY: consume exactly the capacity described to the host. A fixed
    // 16-byte parse would truncate wasm64 and a fixed 32-byte parse would
    // overrun the wasm32 scratch record.
    let bytes = unsafe { slice::from_raw_parts(new_ptr, model.itimerval_size()) };
    let new_values = match crate::process_wire::read_itimerval(bytes, model) {
        Ok(values) => values,
        Err(error) => return -(error as i32),
    };
    let [interval_sec, interval_usec, value_sec, value_usec] = new_values;

    let result = match syscalls::sys_setitimer(
        proc,
        &mut host,
        which,
        interval_sec,
        interval_usec,
        value_sec,
        value_usec,
    ) {
        Ok((old_isec, old_iusec, old_vsec, old_vusec)) => {
            if !old_ptr.is_null() {
                let mut encoded = alloc::vec![0; model.itimerval_size()];
                if let Err(error) = crate::process_wire::write_itimerval(
                    &mut encoded,
                    [old_isec, old_iusec, old_vsec, old_vusec],
                    model,
                ) {
                    return -(error as i32);
                }
                let output = unsafe { slice::from_raw_parts_mut(old_ptr, model.itimerval_size()) };
                output.copy_from_slice(&encoded);
            }
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// getitimer -- get current value of interval timer.
/// `curr_ptr` receives the caller's four-native-`long` kernel-facing record.
/// Returns 0 on success, negative errno on error.
pub fn kernel_getitimer(
    which: u32,
    curr_ptr: *mut u8,
    process_pointer_width: i64,
) -> i32 {
    use crate::process_wire::ProcessDataModel;

    let model = match ProcessDataModel::from_width(process_pointer_width) {
        Ok(model) => model,
        Err(error) => return -(error as i32),
    };
    if curr_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_getitimer(proc, &mut host, which) {
        Ok((isec, iusec, vsec, vusec)) => {
            let mut encoded = alloc::vec![0; model.itimerval_size()];
            match crate::process_wire::write_itimerval(
                &mut encoded,
                [isec, iusec, vsec, vusec],
                model,
            ) {
                Ok(()) => {
                    let output =
                        unsafe { slice::from_raw_parts_mut(curr_ptr, model.itimerval_size()) };
                    output.copy_from_slice(&encoded);
                    0
                }
                Err(error) => -(error as i32),
            }
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// POSIX timers (timer_create / timer_settime / timer_gettime / etc.)
// ---------------------------------------------------------------------------

/// Kernel-facing sigevent notification modes used by musl.
const SIGEV_SIGNAL: u32 = 0;
const SIGEV_NONE: u32 = 1;
/// Linux extension used internally by musl to implement POSIX SIGEV_THREAD.
const SIGEV_THREAD_ID: u32 = 4;
/// TIMER_ABSTIME flag for timer_settime.
const TIMER_ABSTIME: i32 = 1;

fn timer_clock_to_host_clock(clock_id: u32) -> Option<u32> {
    use wasm_posix_shared::clock::*;
    match clock_id {
        CLOCK_REALTIME | CLOCK_MONOTONIC => Some(clock_id),
        CLOCK_BOOTTIME => Some(CLOCK_MONOTONIC),
        _ => None,
    }
}

#[cfg(test)]
mod posix_timer_tests {
    use super::*;
    use wasm_posix_shared::clock::*;

    #[test]
    fn boottime_timers_use_monotonic_host_clock() {
        assert_eq!(
            timer_clock_to_host_clock(CLOCK_BOOTTIME),
            Some(CLOCK_MONOTONIC)
        );
    }

    #[test]
    fn timer_create_rejects_unsupported_clock_ids() {
        assert_eq!(timer_clock_to_host_clock(CLOCK_THREAD_CPUTIME_ID), None);
        assert_eq!(timer_clock_to_host_clock(99), None);
    }

    fn directed_timer(target_tid: u32) -> crate::process::PosixTimerState {
        crate::process::PosixTimerState {
            clock_id: CLOCK_MONOTONIC,
            sigev_signo: 10,
            sigev_value_bits: 77,
            sigev_notify: SIGEV_THREAD_ID,
            sigev_tid: target_tid,
            interval_sec: 0,
            interval_nsec: 0,
            value_sec: 0,
            value_nsec: 1,
            notification_pending: false,
            overrun_current: 0,
            overrun_last: 0,
        }
    }

    #[test]
    fn directed_timer_fire_targets_main_and_worker_queues_exactly() {
        let mut proc = Process::new(41);
        proc.add_thread(crate::process::ThreadInfo::new(42, 0, 0, 0));
        proc.posix_timers.try_push(Some(directed_timer(41))).unwrap();
        proc.posix_timers.try_push(Some(directed_timer(42))).unwrap();

        assert_eq!(queue_posix_timer_fire(&mut proc, 0), 41);
        assert!(proc.main_thread_signals.is_pending(10));
        assert!(!proc.get_thread(42).unwrap().signals.is_pending(10));

        assert_eq!(queue_posix_timer_fire(&mut proc, 1), 42);
        assert!(proc.get_thread(42).unwrap().signals.is_pending(10));
    }

    #[test]
    fn directed_timer_fire_rejects_a_target_that_died_after_create() {
        let mut proc = Process::new(41);
        proc.add_thread(crate::process::ThreadInfo::new(42, 0, 0, 0));
        proc.posix_timers.try_push(Some(directed_timer(42))).unwrap();
        proc.remove_thread(42);

        assert_eq!(queue_posix_timer_fire(&mut proc, 0), -(Errno::ESRCH as i32));
        assert!(!proc.posix_timers[0].as_ref().unwrap().notification_pending);
    }
}

/// timer_create(clock_id, sigevent_ptr, timerid_ptr, process_pointer_width)
///
/// `sigevent_ptr` names the complete caller-native structure staged in bounded
/// kernel scratch. The explicit process data model keeps `union sigval`
/// pointer-width lossless on both wasm32 and wasm64.
/// Returns 0 on success, negative errno.
pub fn kernel_timer_create(
    clock_id: u32,
    sevp_ptr: *const u8,
    timerid_ptr: *mut i32,
    process_pointer_width: i64,
) -> i32 {
    use crate::process::PosixTimerState;

    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };

    let host_clock_id = match timer_clock_to_host_clock(clock_id) {
        Some(id) => id,
        None => return -(Errno::EINVAL as i32),
    };

    // Parse sigevent (default: SIGEV_SIGNAL with SIGALRM)
    let (sigev_signo, sigev_value_bits, sigev_notify, sigev_tid) = if sevp_ptr.is_null() {
        (14u32, 0u64, SIGEV_SIGNAL, 0u32) // default: SIGALRM
    } else {
        let model = match crate::process_wire::ProcessDataModel::from_width(process_pointer_width) {
            Ok(model) => model,
            Err(error) => return -(error as i32),
        };
        let input = unsafe { slice::from_raw_parts(sevp_ptr, model.sigevent_size()) };
        let event = match crate::process_wire::read_sigevent(input, model) {
            Ok(event) => event,
            Err(error) => return -(error as i32),
        };
        (event.signo, event.value_bits, event.notify, event.thread_id)
    };

    let sigev_signo = match normalize_posix_timer_signo(sigev_notify, sigev_signo) {
        Ok(signo) => signo,
        Err(errno) => return -(errno as i32),
    };
    if sigev_notify == SIGEV_THREAD_ID && !proc.is_live_explicit_tid(sigev_tid) {
        return -(Errno::EINVAL as i32);
    }

    let timer_id = match proc.alloc_posix_timer(PosixTimerState {
        clock_id: host_clock_id,
        sigev_signo,
        sigev_value_bits,
        sigev_notify,
        sigev_tid,
        interval_sec: 0,
        interval_nsec: 0,
        value_sec: 0,
        value_nsec: 0,
        notification_pending: false,
        overrun_current: 0,
        overrun_last: 0,
    }) {
        Ok(timer_id) => timer_id,
        Err(error) => return -(error as i32),
    };

    if !timerid_ptr.is_null() {
        unsafe {
            *timerid_ptr = timer_id as i32;
        }
    }

    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// Queue one POSIX timer expiration in the timer owner's signal state.
///
/// The host owns wall-clock scheduling, but the kernel owns notification
/// semantics and siginfo metadata. Return values tell the host which blocked
/// signal-wait channel to wake:
/// - positive TID: thread-directed `SIGEV_THREAD_ID`
/// - zero: process-wide `SIGEV_SIGNAL`
/// - negative: no notification was queued (SIGEV_NONE, overrun, or error)
#[unsafe(no_mangle)]
pub extern "C" fn kernel_posix_timer_fire(pid: u32, timer_id: u32) -> i32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let proc = match table.get_mut(pid) {
        Some(proc) => proc,
        None => return -(Errno::ESRCH as i32),
    };
    queue_posix_timer_fire(proc, timer_id)
}

fn queue_posix_timer_fire(proc: &mut Process, timer_id: u32) -> i32 {
    let (notify, target_tid, signo, value) = {
        let timer = match proc.posix_timers.get_mut(timer_id as usize) {
            Some(Some(timer)) => timer,
            _ => return -(Errno::EINVAL as i32),
        };
        if timer.sigev_notify == SIGEV_NONE {
            return -(Errno::EAGAIN as i32);
        }
        if crate::signal::should_discard_pending(
            timer.sigev_signo,
            &proc.signals.get_handler(timer.sigev_signo),
        ) {
            return -(Errno::EAGAIN as i32);
        }
        if timer.notification_pending {
            timer.overrun_current = timer.overrun_current.saturating_add(1);
            return -(Errno::EAGAIN as i32);
        }
        timer.notification_pending = true;
        (
            timer.sigev_notify,
            timer.sigev_tid,
            timer.sigev_signo,
            timer.sigev_value_bits,
        )
    };

    match notify {
        SIGEV_SIGNAL => {
            proc.raise_process_timer(signo, value, timer_id);
            0
        }
        SIGEV_THREAD_ID => {
            if proc.raise_timer_for_thread(target_tid, signo, value, timer_id) {
                target_tid as i32
            } else {
                if let Some(Some(timer)) = proc.posix_timers.get_mut(timer_id as usize) {
                    timer.notification_pending = false;
                }
                -(Errno::ESRCH as i32)
            }
        }
        _ => -(Errno::EINVAL as i32),
    }
}

/// timer_settime(timerid, flags, new_value_ptr, old_value_ptr)
/// new/old are itimerspec as 4 × i64 = 32 bytes: {interval_sec, interval_nsec, value_sec, value_nsec}.
pub fn kernel_timer_settime(
    timerid: i32,
    flags: i32,
    new_ptr: *const u8,
    old_ptr: *mut u8,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    let tid = timerid as usize;
    let timer = match proc.posix_timers.get_mut(tid) {
        Some(Some(t)) => t,
        _ => return -(Errno::EINVAL as i32),
    };

    // Write old value if requested
    if !old_ptr.is_null() {
        let buf = unsafe { slice::from_raw_parts_mut(old_ptr, 32) };
        buf[0..8].copy_from_slice(&timer.interval_sec.to_le_bytes());
        buf[8..16].copy_from_slice(&timer.interval_nsec.to_le_bytes());
        buf[16..24].copy_from_slice(&timer.value_sec.to_le_bytes());
        buf[24..32].copy_from_slice(&timer.value_nsec.to_le_bytes());
    }

    // Read new value
    let (int_sec, int_nsec, val_sec, val_nsec) = if new_ptr.is_null() {
        (0i64, 0i64, 0i64, 0i64)
    } else {
        let buf = unsafe { slice::from_raw_parts(new_ptr, 32) };
        (
            i64::from_le_bytes(buf[0..8].try_into().unwrap()),
            i64::from_le_bytes(buf[8..16].try_into().unwrap()),
            i64::from_le_bytes(buf[16..24].try_into().unwrap()),
            i64::from_le_bytes(buf[24..32].try_into().unwrap()),
        )
    };

    timer.interval_sec = int_sec;
    timer.interval_nsec = int_nsec;
    timer.value_sec = val_sec;
    timer.value_nsec = val_nsec;

    // Convert to milliseconds for the host timer.
    // 0 = disarm, 1+ = armed.
    let value_ms;
    if val_sec == 0 && val_nsec == 0 {
        value_ms = 0i64; // disarm
    } else if flags & TIMER_ABSTIME != 0 {
        // Absolute time: compute relative delay from current clock
        let (now_sec, now_nsec) = host.host_clock_gettime(timer.clock_id).unwrap_or((0, 0));
        let diff_sec = val_sec - now_sec;
        let diff_nsec = val_nsec - now_nsec;
        let total_ms = diff_sec * 1000 + diff_nsec / 1_000_000;
        // Minimum 1ms for armed timers
        value_ms = if total_ms < 1 { 1 } else { total_ms };
    } else {
        // Relative time — minimum 1ms for non-zero values
        let ms = val_sec * 1000 + val_nsec / 1_000_000;
        value_ms = if ms < 1 { 1 } else { ms };
    }

    let interval_ms = if int_sec == 0 && int_nsec == 0 {
        0i64
    } else {
        let ms = int_sec * 1000 + int_nsec / 1_000_000;
        if ms < 1 {
            1
        } else {
            ms
        } // minimum 1ms for repeating
    };

    let signo = timer.sigev_signo as i32;
    let _ = host.host_set_posix_timer(timerid, signo, value_ms, interval_ms);

    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// timer_gettime(timerid, curr_value_ptr)
/// Writes current itimerspec (32 bytes) to curr_value_ptr.
pub fn kernel_timer_gettime(timerid: i32, curr_ptr: *mut u8) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    let tid = timerid as usize;
    let timer = match proc.posix_timers.get(tid) {
        Some(Some(t)) => t,
        _ => return -(Errno::EINVAL as i32),
    };

    if !curr_ptr.is_null() {
        let buf = unsafe { slice::from_raw_parts_mut(curr_ptr, 32) };
        buf[0..8].copy_from_slice(&timer.interval_sec.to_le_bytes());
        buf[8..16].copy_from_slice(&timer.interval_nsec.to_le_bytes());
        buf[16..24].copy_from_slice(&timer.value_sec.to_le_bytes());
        buf[24..32].copy_from_slice(&timer.value_nsec.to_le_bytes());
    }

    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

/// timer_getoverrun(timerid)
/// Returns the overrun count on success, negative errno on error.
pub fn kernel_timer_getoverrun(timerid: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    let tid = timerid as usize;
    let result = match proc.posix_timers.get(tid) {
        Some(Some(t)) => t.overrun_last,
        _ => return -(Errno::EINVAL as i32),
    };

    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// timer_delete(timerid)
pub fn kernel_timer_delete(timerid: i32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;

    let tid = timerid as usize;
    match proc.posix_timers.get(tid) {
        Some(Some(_)) => {}
        _ => return -(Errno::EINVAL as i32),
    }

    // Disarm the host timer
    let _ = host.host_set_posix_timer(timerid, 0, 0, 0);
    proc.remove_posix_timer_notification(timerid as u32);
    proc.posix_timers[tid] = None;

    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    0
}

// ---------------------------------------------------------------------------
// sigsuspend
// ---------------------------------------------------------------------------

/// Temporarily replace the signal mask and suspend until a signal is delivered.
/// The mask is passed as two u32 halves (lo, hi) to form a u64.
/// Always returns negative EINTR on success (signal was delivered).
pub fn kernel_sigsuspend(mask_lo: u32, mask_hi: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let mask = ((mask_hi as u64) << 32) | (mask_lo as u64);
    let suspended = syscalls::sys_sigsuspend(proc, &mut host, mask);
    let result = park_suspend(proc, suspended);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// sigsuspend/pause: the temporary mask is installed and no signal can end
/// the wait yet (`EAGAIN`), so park the caller; the signal sweep ends it with
/// `EINTR` (see `runtime_core::wait_signal`).
fn park_suspend(proc: &Process, outcome: Result<(), Errno>) -> i32 {
    match outcome {
        Ok(()) => 0,
        Err(Errno::EAGAIN) => {
            let task = channel_guest_task(proc);
            report_park(
                crate::wait_park::with(|parks| {
                    parks.park(
                        task.pid,
                        task.tid,
                        crate::wait_queue::WaitKind::SigTimedWait { mask: 0 },
                        alloc::vec![crate::wait_queue::WakeSource::Signal {
                            pid: task.pid,
                            tid: task.tid,
                        }],
                        None,
                        crate::wait_park::Resume::Suspend,
                    )
                })
                .map(syscalls::ParkOutcome::Parked),
            )
        }
        Err(e) => -(e as i32),
    }
}

/// pause -- suspend until a signal is delivered.
/// Always returns negative EINTR.
pub fn kernel_pause() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let paused = syscalls::sys_pause(proc, &mut host);
    let result = park_suspend(proc, paused);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// pathconf -- get configurable pathname variable for a path.
pub fn kernel_pathconf(
    path_ptr: *const u8,
    path_len: u32,
    name: i32,
    value_ptr: *mut i64,
) -> i32 {
    if path_ptr.is_null() || value_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_pathconf(proc, &mut host, path, name) {
        Ok(value) => {
            unsafe { core::ptr::write_unaligned(value_ptr, value.unwrap_or(-1)) };
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fpathconf -- get configurable pathname variable for an open fd.
pub fn kernel_fpathconf(fd: i32, name: i32, value_ptr: *mut i64) -> i32 {
    if value_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_fpathconf(proc, &mut host, fd, name) {
        Ok(value) => {
            unsafe { core::ptr::write_unaligned(value_ptr, value.unwrap_or(-1)) };
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// getsockname -- get local socket address.
pub fn kernel_getsockname(fd: i32, buf_ptr: *mut u8, addrlen_ptr: *mut u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    // addrlen_ptr points to a u32 containing the buffer size (channel-rewritten pointer)
    let addrlen = if !addrlen_ptr.is_null() {
        unsafe { *addrlen_ptr }
    } else {
        0
    };
    let result = if addrlen == 0 {
        // WHY: callers may use a zero-capacity address buffer. Do not pass its
        // semantically unused pointer to Rust's non-null raw-slice API.
        syscalls::sys_getsockname(proc, fd, &mut [])
    } else if buf_ptr.is_null() {
        Err(Errno::EFAULT)
    } else {
        // SAFETY: the host staged exactly addrlen output bytes in
        // capacity-checked kernel scratch.
        let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, addrlen as usize) };
        syscalls::sys_getsockname(proc, fd, buf)
    };
    let result = match result {
        Ok(n) => {
            // Write actual addrlen back
            if !addrlen_ptr.is_null() {
                unsafe {
                    *addrlen_ptr = n as u32;
                }
            }
            0 // getsockname returns 0 on success
        }
        Err(e) => -(e as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// getpeername -- get remote socket address.
pub fn kernel_getpeername(fd: i32, buf_ptr: *mut u8, addrlen_ptr: *mut u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let addrlen = if !addrlen_ptr.is_null() {
        unsafe { *addrlen_ptr }
    } else {
        0
    };
    let mut host = WasmHostIO;
    let result = if addrlen == 0 {
        // WHY: callers may use a zero-capacity address buffer. Do not pass its
        // semantically unused pointer to Rust's non-null raw-slice API.
        syscalls::sys_getpeername_with_host(proc, &mut host, fd, &mut [])
    } else if buf_ptr.is_null() {
        Err(Errno::EFAULT)
    } else {
        // SAFETY: the host staged exactly addrlen output bytes in
        // capacity-checked kernel scratch.
        let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, addrlen as usize) };
        syscalls::sys_getpeername_with_host(proc, &mut host, fd, buf)
    };
    let result = match result {
        Ok(n) => {
            if !addrlen_ptr.is_null() {
                unsafe {
                    *addrlen_ptr = n as u32;
                }
            }
            0
        }
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Resolve a hostname to an IP address. Returns bytes written or negative errno.
pub fn kernel_getaddrinfo(
    name_ptr: *const u8,
    name_len: u32,
    result_ptr: *mut u8,
) -> i32 {
    const IPV4_RESULT_BYTES: usize = 4;
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let mut host = WasmHostIO;
    let name = unsafe { slice::from_raw_parts(name_ptr, name_len as usize) };
    // WHY: the musl caller owns exactly four bytes for this IPv4-only private
    // syscall. Treating the following scratch bytes as capacity would recreate
    // the allocation-vs-total-memory bug even if today's host writes only IPv4.
    let result_buf = unsafe { slice::from_raw_parts_mut(result_ptr, IPV4_RESULT_BYTES) };
    match syscalls::sys_getaddrinfo(proc, &mut host, name, result_buf) {
        Ok(n) => n as i32,
        Err(e) => -(e as i32),
    }
}

// ---------------------------------------------------------------------------
// Thread identity
// ---------------------------------------------------------------------------

/// gettid - returns pid for the main thread or the host-bound worker TID.
pub fn kernel_gettid() -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    syscalls::sys_gettid(proc)
}

/// set_tid_address - stores the calling worker thread's clear-TID pointer.
///
/// This is part of the musl pthread syscall ABI Kandelo supports so POSIX
/// pthreads can join and clean up correctly; it is not a promise of Linux
/// kernel compatibility.
pub fn kernel_set_tid_address(tidptr: usize) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    syscalls::sys_set_tid_address(proc, tidptr)
}

/// set_robust_list — stores the robust list head pointer (no-op for now).
pub fn kernel_set_robust_list(_head: usize, _len: usize) -> i32 {
    match syscalls::sys_set_robust_list() {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// get_robust_list — returns 0 to indicate robust list support.
pub fn kernel_get_robust_list(_pid: u32, _head_ptr: usize, _len_ptr: usize) -> i32 {
    0
}

/// thread_exit — clean up thread state in the kernel.
/// Called by the host when a thread Worker exits.
/// Removes the thread from the process's thread table and returns the
/// CLONE_CHILD_CLEARTID pointer recorded in ThreadInfo, or 0 if there is
/// none. Errors are returned as negative errno values.
///
/// `clear_child_tid` states a fact only the host knows: the thread really ran
/// and has now ended (nonzero), as opposed to a rollback of a thread whose
/// Worker never started or a whole-process teardown (zero). When it is set,
/// the kernel performs `CLONE_CHILD_CLEARTID` itself: it stores 0 at the
/// pointer and wakes one futex waiter there. It must be the kernel, because
/// the futex wait queue is kernel state (`wait_park`); a host-side
/// `Atomics.notify` on the word would wake nobody. A failed store is ignored,
/// as Linux ignores a faulting `put_user` of the clear-TID word.
///
/// WHY: an i64 keeps every wasm32 `usize` pointer nonnegative while reserving
/// negative results for errno; narrowing to i32 would make high pointers
/// indistinguishable from failures.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_thread_exit(pid: u32, tid: u32, clear_child_tid: u32) -> i64 {
    let _gkl = GklGuard::acquire();
    let pt = unsafe { &mut *PROCESS_TABLE.0.get() };
    match kernel_thread_exit_in_table(pt, pid, tid, clear_child_tid != 0) {
        Ok(ctid_ptr) => ctid_ptr as i64,
        Err(e) => -(e as i64),
    }
}

fn kernel_thread_exit_in_table(
    pt: &mut crate::process_table::ProcessTable,
    pid: u32,
    tid: u32,
    clear_child_tid: bool,
) -> Result<usize, Errno> {
    lifecycle::thread_exit(pt, &mut WasmHostIO, pid, tid, clear_child_tid)
}

#[cfg(test)]
mod thread_exit_tests {
    use super::*;

    #[test]
    fn thread_exit_rejects_unknown_or_wrong_owner_and_removes_exact_task() {
        let mut pt = crate::process_table::ProcessTable::new();
        let first = pt.create_process().unwrap();
        let second = pt.create_process().unwrap();
        let tid = pt.create_thread(first, first, 0, 0, 0x2000).unwrap();

        assert_eq!(
            kernel_thread_exit_in_table(&mut pt, second, tid, false),
            Err(Errno::ESRCH)
        );
        assert!(pt.get(first).unwrap().get_thread(tid).is_some());
        assert_eq!(
            kernel_thread_exit_in_table(&mut pt, first, tid, false),
            Ok(0x2000)
        );
        assert!(pt.get(first).unwrap().get_thread(tid).is_none());
        assert_eq!(
            kernel_thread_exit_in_table(&mut pt, first, tid, false),
            Err(Errno::ESRCH)
        );
        assert_eq!(
            kernel_thread_exit_in_table(&mut pt, 9_999, tid, false),
            Err(Errno::ESRCH)
        );
    }
}

/// futex(2) from a channel: the kernel owns the wait (see `wait_park`).
///
/// A park is reported as `-PARKED_ERRNO`; the generation it minted is picked
/// up by `handle_owned_channel_allocation` for the channel's return slot.
fn channel_futex(uaddr: u64, op: u32, val: u32, timeout: u64, uaddr2: u64, val3: u32) -> i32 {
    let (_gkl, proc, _locks) = unsafe { get_process_and_advisory_locks() };
    let task = channel_guest_task(proc);
    // WHY: slots 3 and 4 carry no generated scalar kind (their meaning is
    // per-command), so a wasm32 caller's `long` may arrive sign-extended.
    // Only the low word is the caller's value.
    let narrow = |raw: u64| if task.pointer_width == 4 { raw as u32 as u64 } else { raw };
    let mut host = WasmHostIO;
    report_park(syscalls::sys_futex(
        &mut host,
        task,
        uaddr,
        op,
        val,
        narrow(timeout),
        narrow(uaddr2),
        val3,
    ))
}

fn channel_psync(args: &[i64; 6]) -> i32 {
    let (_gkl, proc, _locks) = unsafe { get_process_and_advisory_locks() };
    if !proc.psync_admitted {
        return -(Errno::ENOSYS as i32);
    }
    let task = channel_guest_task(proc);
    let outcome = (|| {
        let request = runtime_core::psync::Request {
            opcode: args[0] as u32,
            address: usize::try_from(checked_channel_pointer_bits(args[1], u32::from(task.pointer_width) * 8)?)
                .map_err(|_| Errno::EFAULT)?,
            initial: args[2] as u32,
            clock: args[3] as u32,
            deadline: checked_channel_pointer_bits(args[4], u32::from(task.pointer_width) * 8)?,
        };
        if args[5] != 0 { return Err(Errno::EINVAL); }
        runtime_core::psync::request(proc, &mut WasmHostIO, task, request)
    })();
    report_park(outcome)
}

/// One legacy process-shared request (`wasm_posix_shared::legacy_pshared`)
/// from the calling task. See `crate::pshared` for the semantics.
///
/// A blocking request that cannot complete parks the caller and is
/// re-executed whenever its object changes; an operation that may unblock
/// others notes their objects' wake sources, and the settle that follows
/// this kernel entry re-executes the parked calls.
fn channel_legacy_pshared(nr: u32, a1: u32, a2: u32) -> i32 {
    use wasm_posix_shared::legacy_pshared as req;
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let task = channel_guest_task(proc);
    let who = crate::pshared::Owner { pid: task.pid, tid: task.tid };
    let table = unsafe { crate::pshared::global_pshared_table() };
    let wake = |ids: &[u32]| {
        crate::wait_park::with(|parks| {
            for &id in ids {
                parks.note_source_ready(crate::wait_queue::WakeSource::PShared { id });
            }
        });
    };
    let id_or_errno = |r: Result<u32, Errno>| match r {
        Ok(id) => id as i32,
        Err(e) => -(e as i32),
    };
    let unit = |r: Result<(), Errno>| match r {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    };
    let result = match nr {
        req::MUTEX_INIT => id_or_errno(table.mutex_init(a1)),
        req::MUTEX_TRYLOCK => unit(table.mutex_trylock(a1, who)),
        req::MUTEX_UNLOCK => match table.mutex_unlock(a1, who) {
            Ok(wakes) => {
                wake(&wakes);
                0
            }
            Err(e) => -(e as i32),
        },
        req::MUTEX_DESTROY => unit(table.mutex_destroy(a1)),
        req::COND_INIT => id_or_errno(table.cond_init()),
        req::COND_WAIT_BEGIN => match table.cond_wait_begin(a1, a2, who) {
            Ok(wakes) => {
                wake(&wakes);
                0
            }
            Err(e) => -(e as i32),
        },
        req::COND_SIGNAL => match table.cond_signal(a1) {
            Ok(_) => {
                wake(&[a1]);
                0
            }
            Err(e) => -(e as i32),
        },
        req::COND_BROADCAST => match table.cond_broadcast(a1) {
            Ok(_) => {
                wake(&[a1]);
                0
            }
            Err(e) => -(e as i32),
        },
        req::COND_DESTROY => unit(table.cond_destroy(a1)),
        req::BARRIER_INIT => id_or_errno(table.barrier_init(a1)),
        req::BARRIER_DESTROY => unit(table.barrier_destroy(a1)),
        req::COND_WAIT_ABORT => {
            table.cond_wait_abort(a1, who);
            0
        }
        req::MUTEX_LOCK | req::COND_WAIT_CHECK | req::BARRIER_WAIT => {
            let mutex = if nr == req::COND_WAIT_CHECK { a2 } else { 0 };
            let (outcome, wakes) =
                crate::wait_retry::attempt_pshared(nr, a1, mutex, task.pid, task.tid);
            wake(&wakes);
            let outcome = match outcome {
                Err(Errno::EAGAIN) => {
                    let op = crate::wait_retry::RetryOp::Pshared { request: nr, id: a1, mutex };
                    crate::wait_park::with(|parks| {
                        parks.park(
                            task.pid,
                            task.tid,
                            // The same kind of wait as the futex a
                            // process-private object would use.
                            crate::wait_queue::WaitKind::Futex,
                            alloc::vec![op.source()],
                            None,
                            crate::wait_park::Resume::Retry(op),
                        )
                    })
                    .map(syscalls::ParkOutcome::Parked)
                }
                Ok(value) => Ok(syscalls::ParkOutcome::Done(value)),
                Err(e) => Err(e),
            };
            report_park(outcome)
        }
        _ => -(Errno::ENOSYS as i32),
    };
    let mut host = WasmHostIO;
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// One `kandelo.kgpu.v2` op from the calling task (`crate::dri::kgpu`).
///
/// `size` must equal the op's argument struct size or the answer is
/// `EINVAL` (R11), checked here before the staged bytes are borrowed and
/// again by the device. A wait parks like any other kernel-owned wait;
/// grouped callers' results are published through `group_completion`. An op
/// that finds the outbox full commits nothing and answers `EAGAIN`, which the
/// host's generic blocking retry re-executes from scratch (Ruling R13), so
/// the committing execution's outputs reach the guest through the request's
/// ordinary output path. A `KGPU_SUBMIT_NONBLOCK` submit's `EAGAIN` is
/// final instead (`FINAL_EAGAIN_ERRNO`).
fn channel_kgpu(arg: *mut u8, size: i32, op: i32) -> i32 {
    match (wasm_posix_shared::kgpu::op_arg_size_v2(op), usize::try_from(size)) {
        (Some(expected), Ok(size)) if expected == size => {}
        _ => return -(Errno::EINVAL as i32),
    }
    let task = {
        let (_gkl, proc) = unsafe { get_process() };
        channel_guest_task(proc)
    };
    // SAFETY: the descriptor validator proved `size` staged bytes at `arg`
    // for this request, and nothing else borrows them during the call.
    let arg = unsafe { slice::from_raw_parts_mut(arg, size as usize) };
    let mut host = WasmHostIO;
    let outcome = {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        table.kgpu_request(&mut host, task.pid, task.tid, op, arg)
    };
    let result = report_park(outcome);
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// One `kandelo.memgroup.v1` op from the calling process
/// (`runtime_core::memgroup`).
///
/// `size` must equal the op's record size or the answer is `EINVAL`, checked
/// here before the staged bytes are borrowed. No op parks.
fn channel_memgroup(arg: *mut u8, size: i32, op: i32) -> i32 {
    match (wasm_posix_shared::memgroup::op_arg_size(op), usize::try_from(size)) {
        (Some(expected), Ok(size)) if expected == size => {}
        _ => return -(Errno::EINVAL as i32),
    }
    let pid = {
        let (_gkl, proc) = unsafe { get_process() };
        proc.pid
    };
    // SAFETY: the descriptor validator proved `size` staged bytes at `arg`
    // for this request, and nothing else borrows them during the call.
    let arg = unsafe { slice::from_raw_parts_mut(arg, size as usize) };
    let mut host = WasmHostIO;
    let result = {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        table.memgroup_request(&mut host, pid, op, arg)
    };
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result.unwrap_or_else(|error| -(error as i32))
}

/// Ask the host for a background step. Installed as the memory-group
/// lifetime pass's waker (`memory_group::set_settle_waker`): the pass may
/// drop a backing, so it runs in its own kernel entry after the call that
/// asked for it has returned, never in the middle of a call whose host
/// transport it would close.
fn wake_for_memory_group_settle() {
    unsafe { host_kernel_wake(1) };
}

/// Apply the memory-group lifetime rule once a holder or a member went away
/// (`MemoryGroups::settle_lifetimes`). With nothing released since the last
/// pass this is one flag read, so it can sit in the drain the host calls
/// after every syscall.
fn settle_memory_groups() {
    if !runtime_core::memory_group::take_settle_request() {
        return;
    }
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.settle_memory_group_lifetimes(&mut WasmHostIO);
}

/// Re-decide parked kgpu waits whose sources fired (a retirement or a loss),
/// and destroy the GPU contexts of retired images. A drained outbox wakes a
/// refused submit through the host's broad blocking retry instead.
fn settle_kgpu_waits() {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.kgpu_settle(&WasmHostIO);
}

// ---------------------------------------------------------------------------
// kgpu host adapter boundary
// ---------------------------------------------------------------------------
//
// The kernel owns the GPU device (`crate::dri::kgpu`); the host GPU adapter
// only moves records. Submission records leave through `kernel_kgpu_drain`
// after a `host_kgpu_kick`; the executor's answers come back through
// `kernel_kgpu_complete`. Both may wake parked guests or free outbox room for
// a request the host is retrying, so the host drains wake events
// (`kernel_drain_wakeup_events`) after either, in the same kernel entry.

/// Copy whole queued submission records (`wasm_posix_shared::kgpu`
/// submission wire) into `out`; returns the bytes written, 0 when the outbox
/// is empty. The host calls this until it returns 0. A buffer of at least
/// `OUTBOX_CAPACITY` (256 KiB) bytes always takes the first record; a
/// smaller one may take none.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_drain(out_ptr: *mut u8, out_len: u32) -> u32 {
    if out_ptr.is_null() {
        return 0;
    }
    // The hang watchdog starts watching each drained submission now; a
    // host without a monotonic clock has no watchdog (see
    // `kernel_kgpu_watchdog`).
    let now = crate::wait_park::now_ns(&mut WasmHostIO);
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    table.kgpu_drain(out, now) as u32
}

/// The GPU hang watchdog (Rust GPU slice 5 ruling F17), decided in the
/// kernel at host monotonic time: -1 when no forwarded submission is
/// pending (no check is needed until the host forwards one), 0 when the
/// oldest has made no progress for `GPU_HANG_TIMEOUT_NS` (10 s), so the
/// host must reset the device through its ordinary path (fail the GPU
/// worker, then `kernel_kgpu_reset`), or the ms until the host should ask
/// again. A hang is reported once per reset. Without a monotonic clock
/// there is no watchdog (-1).
///
/// While a restart the kernel scheduled is outstanding, it watches the
/// restart instead (slice 7 Task 3, ruling T1): the ms until the restart
/// must have served, or -2 (`RESTART_TIMED_OUT`) once
/// `RESTART_SERVE_TIMEOUT_NS` (10 s) has passed since the reset with no
/// replacement executor ready. The kernel has then declared the device
/// down (creates waiting for the restart answer `ENODEV`), and the host
/// stops the restart it started. Reported once.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_watchdog() -> i32 {
    let Some(now) = crate::wait_park::now_ns(&mut WasmHostIO).ok().and_then(|ns| u64::try_from(ns).ok()) else {
        return -1;
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.kgpu_watchdog(&mut WasmHostIO, now) {
        answer if answer <= 0 => answer as i32,
        ns => i32::try_from((ns as u64).div_ceil(1_000_000)).unwrap_or(i32::MAX).max(1),
    }
}

/// Apply `len` bytes of executor completion records (`wasm_posix_shared::kgpu`
/// completion wire). Returns 0, or a negative errno for a malformed batch.
/// A malformed batch applies none of its records, retires nothing and
/// releases no pins, but loses every context: the host adapter and the
/// kernel no longer agree, so the host also retires its GPU worker and,
/// once the worker is gone, calls `kernel_kgpu_reset`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_complete(in_ptr: *const u8, len: u32) -> i32 {
    if in_ptr.is_null() && len != 0 {
        return -(Errno::EFAULT as i32);
    }
    let records: &[u8] = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(in_ptr, len as usize) }
    };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.kgpu_complete(&mut WasmHostIO, records) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// The host's GPU worker is gone; call only once it is proven gone (its exit
/// was observed, or its termination completed), never before (Ruling R15).
/// In one step every context is lost, every in-flight submission is unpinned
/// and fails its waiters with `EIO`, the outbox and backlog are discarded and
/// the renderer is unavailable until `kernel_kgpu_set_renderer(1)` after a
/// new worker starts. Parked waiters are decided by the settle pass, so the
/// host drains wake events after this, in the same kernel entry.
///
/// Returns the restart delay in ms, or -1 to stay down: the kernel decides
/// the restart policy (ruling G6: at most `RESTART_LIMIT` resets per
/// `RESTART_WINDOW_NS` of host monotonic time), and the host only obeys
/// it. Without a monotonic clock the device stays down.
///
/// Returns -3 (`RESTART_AWAITS_BACKING`) when no memory group has the GPU:
/// there is no backing for a worker to address, so the host starts none
/// until the kernel creates the backing of a group with the GPU attribute.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_reset() -> i32 {
    let now = crate::wait_park::now_ns(&mut WasmHostIO).ok().and_then(|ns| u64::try_from(ns).ok());
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let delay = table.kgpu_reset(now.unwrap_or(0));
    if now.is_some() || delay == runtime_core::dri::kgpu::RESTART_AWAITS_BACKING { delay } else { -1 }
}

/// Whether the host has a renderer. Without one (`available == 0`, the
/// default), context creation answers `ENODEV` instead of appearing to work.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_set_renderer(available: u32) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.kgpu_set_renderer(available != 0);
}

/// A GPU worker's executor is running, with or without a renderer (Rust
/// GPU slice 5 Task 8a, ruling G13: a display machine on a host with no
/// WebGL 2 runs one over its null backend for display). After a reset the
/// kernel first queues the device state for it: the live BOs, then the
/// current display state. `kernel_kgpu_set_renderer(1)` implies it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_executor_ready() {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.kgpu_executor_ready();
}

/// Whether this is a kgpu display machine (Rust GPU slice 5 ruling G1):
/// `attached != 0` makes `DRM_IOCTL_WPK_CREATE_GPU_BO` allocate kgpu BOs,
/// which the kgpu executor stores; without it a GPU BO is `ENODEV`. The
/// host calls it once at init, before any process runs.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kgpu_set_display(attached: u32) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.kgpu_set_display(attached != 0);
}

/// Distinct group-memory frames that device pins hold, over every memory
/// group: frames a device may still read or write, which the allocator will
/// not reuse until the device releases them. Inspection only.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_device_pinned_frames() -> u32 {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    u32::try_from(table.device_pinned_frames()).unwrap_or(u32::MAX)
}

/// The calling task, as the waiting syscalls name it.
fn channel_guest_task(proc: &Process) -> syscalls::GuestTask {
    let pid = proc.pid;
    let tid = match syscalls::current_tid_for_process(proc) {
        0 => pid,
        tid => tid,
    };
    syscalls::GuestTask {
        pid,
        tid,
        pointer_width: proc.pointer_width,
    }
}

/// Turn a waiting syscall's outcome into the channel dispatcher's `i32`.
///
/// A park is reported as `-PARKED_ERRNO`; the generation it minted is picked
/// up by `handle_owned_channel_allocation` for the channel's return slot.
fn report_park(outcome: Result<syscalls::ParkOutcome, Errno>) -> i32 {
    match outcome {
        Ok(syscalls::ParkOutcome::Done(n)) => n,
        Ok(syscalls::ParkOutcome::Parked(generation)) => {
            crate::wait_park::note_parked_result(generation);
            -(wasm_posix_shared::wait_completion_wire::PARKED_ERRNO as i32)
        }
        Err(e) => -(e as i32),
    }
}

/// wait4 / waitid from a channel: the kernel owns the wait (see
/// `runtime_core::wait_child`). Answers now when a child is ready (or under
/// `WNOHANG`), otherwise parks the caller until [`settle_child_waits`]
/// decides it.
fn channel_wait_child(wait: Result<crate::wait_child::ChildWait, Errno>) -> i32 {
    // WHY scoped: reaping a child removes a ProcessTable entry, which may move
    // other entries, so no `&mut Process` may live across the decision.
    let (task, caller_pgid) = {
        let (_gkl, proc) = unsafe { get_process() };
        (channel_guest_task(proc), proc.pgid)
    };
    let mut host = WasmHostIO;
    announce_exits();
    let outcome = wait.and_then(|wait| {
        let wait = wait.freeze_caller_group(caller_pgid);
        wait.probe(&mut host, task)?;
        if let Some(value) = decide_child_wait(&mut host, task, &wait)? {
            return Ok(syscalls::ParkOutcome::Done(value));
        }
        if wait.nohang {
            return wait.report_nothing(&mut host, task).map(syscalls::ParkOutcome::Done);
        }
        let generation = crate::wait_park::with(|parks| {
            parks.park(
                task.pid,
                task.tid,
                crate::wait_queue::WaitKind::ChildWait { options: 0 },
                alloc::vec![crate::wait_queue::WakeSource::ChildEvent { parent: task.pid }],
                None,
                crate::wait_park::Resume::Child(wait),
            )
        })?;
        Ok(syscalls::ParkOutcome::Parked(generation))
    });
    let result = report_park(outcome);
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Poll `wait` for `task` once: `Ok(Some(value))` when a child reported
/// (its answer is already written to the caller, and an exited child that was
/// consumed is reaped), `Ok(None)` when a matching child has nothing yet.
fn decide_child_wait(
    host: &mut WasmHostIO,
    task: syscalls::GuestTask,
    wait: &crate::wait_child::ChildWait,
) -> Result<Option<i32>, Errno> {
    let selected = {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        wait.poll(table, task)?
    };
    let Some((child, event)) = selected else {
        return Ok(None);
    };
    let value = wait.report(host, task, child, &event);
    if wait.reaps(&event) {
        let reaped = reap_process_and_cleanup(child);
        if reaped < 0 {
            return Err(Errno::from_u32(reaped.unsigned_abs()).unwrap_or(Errno::EIO));
        }
    }
    value.map(Some)
}

/// Tell each parent about its children's recorded exits: SIGCHLD, or the
/// SA_NOCLDWAIT/SIG_IGN auto-reap (`runtime_core::wait_child::announce_exit`).
///
/// Runs before any wait is decided -- at the start of every settle and of
/// every wait4/waitid -- so a wait can never report an exit whose SIGCHLD the
/// parent has not been sent. A reap here marks the children changed, so a
/// waiter parked on the reaped child is then decided ECHILD.
fn announce_exits() {
    let notices = crate::wait_park::take_exit_notices();
    if notices.is_empty() {
        return;
    }
    let mut deferred = Vec::new();
    for child in notices {
        // A default-ignored SIGCHLD is never queued (the generation discards
        // it, `SignalState::raise_internal`), so it cannot linger as a
        // reason to interrupt the parent's parked waits; a caught one stays
        // pending for the guest glue to run its handler.
        let notice = {
            let table = unsafe { &mut *PROCESS_TABLE.0.get() };
            crate::wait_child::announce_exit(table, child)
        };
        match notice {
            crate::wait_child::ExitNotice::Done => {}
            crate::wait_child::ExitNotice::AutoReap => {
                let _ = reap_process_and_cleanup(child);
            }
            crate::wait_child::ExitNotice::Defer => deferred.push(child),
        }
    }
    crate::wait_park::requeue_exit_notices(deferred);
}

/// Revisit child waits if the signal sweep recorded a new stop.
fn settle_parks() -> bool {
    if crate::wait_park::settle_signals(unsafe { &mut *PROCESS_TABLE.0.get() }) {
        settle_child_waits();
    }
    crate::wait_park::with(|parks| parks.pending_completions() != 0)
}

/// Re-decide every parked `wait4`/`waitid` once a child's waitable state has
/// changed (`wait_park::note_children_changed`). Runs at the start of every
/// wake-event and completion drain; with no change since the last pass it is
/// one flag read. A pass that reaps a child marks the state changed again,
/// so the loop ends only when a pass decided nothing new.
fn settle_child_waits() {
    announce_exits();
    while let Some(waiters) = crate::wait_park::with(|p| p.take_dirty_child_waiters()) {
        let mut host = WasmHostIO;
        for (id, pid, tid, wait) in waiters {
            let pointer_width = {
                let table = unsafe { &*PROCESS_TABLE.0.get() };
                match table.get(pid) {
                    Some(proc) => proc.pointer_width,
                    // The signal sweep retires parks of vanished processes.
                    None => continue,
                }
            };
            let task = syscalls::GuestTask { pid, tid, pointer_width };
            let value = match decide_child_wait(&mut host, task, &wait) {
                Ok(None) => continue,
                Ok(Some(value)) => value,
                Err(error) => -(error as i32),
            };
            crate::wait_park::with(|p| p.finish_child_waiter(id, pid, value));
        }
    }
}

/// rt_sigtimedwait from a channel: the kernel owns the wait (see
/// `runtime_core::wait_signal`). A signal in the set already pending is taken
/// now; otherwise the caller parks until [`settle_signal_waits`] takes one,
/// a caught signal outside the set interrupts it, or the timeout passes.
fn channel_sigtimedwait(set: u64, info: u64, timeout: u64) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let task = channel_guest_task(proc);
    let mut host = WasmHostIO;
    let outcome = (|| -> Result<syscalls::ParkOutcome, Errno> {
        let mut raw = [0u8; 8];
        if set == 0 || host.proc_read_bytes(task.pid as i32, set, &mut raw) < 0 {
            return Err(Errno::EFAULT);
        }
        let timeout_ns = if timeout == 0 {
            None
        } else {
            Some(syscalls::read_guest_timespec_ns(&mut host, task, timeout)?)
        };
        let wait = crate::wait_signal::SigWait {
            mask: u64::from_le_bytes(raw),
            info,
            timeout_ns: timeout_ns.map(|ns| ns as u64),
        };
        wait.probe(&mut host, task)?;
        if let Some(taken) = crate::wait_signal::take_signal_for(proc, task.tid, wait.mask) {
            return wait.report(&mut host, task, &taken).map(syscalls::ParkOutcome::Done);
        }
        if timeout_ns == Some(0) {
            return Err(Errno::EAGAIN);
        }
        let deadline = match timeout_ns {
            Some(ns) => Some(crate::wait_park::now_ns(&mut host)?.saturating_add(ns)),
            None => None,
        };
        let generation = crate::wait_park::with(|parks| {
            parks.park(
                task.pid,
                task.tid,
                crate::wait_queue::WaitKind::SigTimedWait { mask: wait.mask },
                alloc::vec![crate::wait_queue::WakeSource::Signal { pid: task.pid, tid: task.tid }],
                deadline,
                crate::wait_park::Resume::SigTimed(wait),
            )
        })?;
        Ok(syscalls::ParkOutcome::Parked(generation))
    })();
    let result = report_park(outcome);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// fcntl lock commands from a channel. The `struct flock` is the caller's
/// address: read once at entry, written back for F_GETLK. A blocking set-lock
/// that conflicts parks the caller with the request; the kernel re-executes
/// it whenever advisory-lock state changes (`settle_retry_waits`).
fn channel_fcntl_lock(fd: i32, cmd: u32, flock_addr: u64) -> i32 {
    const FLOCK_BYTES: usize = core::mem::size_of::<wasm_posix_shared::WasmFlock>();
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let task = channel_guest_task(proc);
    let mut host = WasmHostIO;
    let outcome = (|| -> Result<syscalls::ParkOutcome, Errno> {
        let mut raw = [0u8; FLOCK_BYTES];
        if flock_addr == 0 || host.proc_read_bytes(task.pid as i32, flock_addr, &mut raw) < 0 {
            return Err(Errno::EFAULT);
        }
        // SAFETY: WasmFlock is repr(C), plain integers, exactly FLOCK_BYTES.
        let mut flock: wasm_posix_shared::WasmFlock =
            unsafe { core::ptr::read_unaligned(raw.as_ptr().cast()) };
        match syscalls::sys_fcntl_lock(proc, advisory_locks, fd, cmd, &mut flock, &mut host) {
            Ok(()) => {
                // Only a get-lock reports through the struct; a set or
                // unlock leaves it as the program passed it.
                if syscalls::fcntl_lock_reports(cmd) {
                    let out: [u8; FLOCK_BYTES] = unsafe { core::mem::transmute(flock) };
                    if host.proc_write_bytes(task.pid as i32, flock_addr, &out) < 0 {
                        return Err(Errno::EFAULT);
                    }
                }
                Ok(syscalls::ParkOutcome::Done(0))
            }
            Err(Errno::EAGAIN) if crate::wait_retry::fcntl_lock_blocks(cmd) => {
                let token = syscalls::ensure_blocking_retry_ofd_binding(
                    proc, advisory_locks, &mut host, task.tid, 10, fd, None,
                )?;
                park_retry_pinned(
                    proc,
                    advisory_locks,
                    task,
                    crate::wait_retry::RetryOp::FcntlLock { fd, cmd, flock, token },
                )
            }
            Err(error) => Err(error),
        }
    })();
    let result = report_park(outcome);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// flock(2) from a channel; a blocking request that conflicts parks like
/// `channel_fcntl_lock`.
fn channel_flock(fd: i32, operation: u32) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let task = channel_guest_task(proc);
    let mut host = WasmHostIO;
    let outcome = match syscalls::sys_flock(proc, advisory_locks, fd, operation, &mut host) {
        Ok(()) => Ok(syscalls::ParkOutcome::Done(0)),
        Err(Errno::EAGAIN) if crate::wait_retry::flock_blocks(operation) => {
            syscalls::ensure_blocking_retry_ofd_binding(
                proc,
                advisory_locks,
                &mut host,
                task.tid,
                wasm_posix_shared::abi::extended_syscalls::SYS_FLOCK,
                fd,
                None,
            )
            .and_then(|token| {
                park_retry_pinned(
                    proc,
                    advisory_locks,
                    task,
                    crate::wait_retry::RetryOp::Flock { fd, operation, token },
                )
            })
        }
        Err(error) => Err(error),
    };
    let result = report_park(outcome);
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// Park a re-executable call whose target `op.token()` already pins. If the
/// park itself fails, the pin is released here: nothing else owns it yet.
fn park_retry_pinned(
    proc: &mut Process,
    advisory_locks: &mut crate::lock::AdvisoryLockManager,
    task: syscalls::GuestTask,
    op: crate::wait_retry::RetryOp,
) -> Result<syscalls::ParkOutcome, Errno> {
    let parked = crate::wait_park::with(|parks| {
        parks.park(
            task.pid,
            task.tid,
            crate::wait_queue::WaitKind::AdvisoryLock,
            alloc::vec![op.source()],
            None,
            crate::wait_park::Resume::Retry(op),
        )
    });
    match parked {
        Ok(generation) => Ok(syscalls::ParkOutcome::Parked(generation)),
        Err(error) => {
            let _ = syscalls::release_blocking_retry_binding(
                proc,
                advisory_locks,
                &mut WasmHostIO,
                task.tid,
                op.token(),
            );
            Err(error)
        }
    }
}

/// Release the blocked-retry binding of every re-executable park that
/// completed (`wait_retry`). Runs before completions are published, so a
/// guest never resumes while its finished call still pins a file.
fn release_completed_retry_bindings() {
    let released = crate::wait_park::with(|p| p.take_released_retry_bindings());
    if released.is_empty() {
        return;
    }
    let mut host = WasmHostIO;
    for (pid, tid, token) in released {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        if let Some((proc, locks)) = table.process_and_advisory_locks(pid) {
            // ENOENT: exec or thread exit already released it.
            let _ = syscalls::release_blocking_retry_binding(proc, locks, &mut host, tid, token);
        }
    }
}

/// The kernel pipe whose readiness decides a blocking receive on `fd`: a
/// kernel pipe's read end, or a socket's receive buffer.
fn transfer_recv_pipe(proc: &Process, fd: i32) -> Option<u32> {
    use crate::ofd::FileType;
    let entry = proc.fd_table.get(fd).ok()?;
    let ofd = proc.ofd_table.get(entry.ofd_ref.0)?;
    match ofd.file_type {
        FileType::Pipe if ofd.host_handle < 0 => Some((-(ofd.host_handle + 1)) as u32),
        FileType::Socket => proc
            .sockets
            .get((-(ofd.host_handle + 1)) as usize)
            .and_then(|sock| sock.recv_buf_idx)
            .map(|idx| idx as u32),
        _ => None,
    }
}

/// The kernel pipe whose readiness decides a blocking send on `fd`.
fn transfer_send_pipe(proc: &Process, fd: i32) -> Option<u32> {
    use crate::ofd::FileType;
    let entry = proc.fd_table.get(fd).ok()?;
    let ofd = proc.ofd_table.get(entry.ofd_ref.0)?;
    match ofd.file_type {
        FileType::Pipe if ofd.host_handle < 0 => Some((-(ofd.host_handle + 1)) as u32),
        FileType::Socket => proc
            .sockets
            .get((-(ofd.host_handle + 1)) as usize)
            .and_then(|sock| sock.send_buf_idx)
            .map(|idx| idx as u32),
        _ => None,
    }
}

/// Park a `read`/`write`/`recv`/`send` (or `recvfrom`/`sendto` with no
/// address) that answered EAGAIN for a blocking caller on a kernel pipe or
/// pipe-backed socket. Returns the dispatch result to publish instead (the
/// park, or the error that prevented it), or `None` when the EAGAIN is the
/// caller's own answer: a non-blocking descriptor, `MSG_DONTWAIT`, or an
/// endpoint whose readiness the kernel does not see (a host-delegated
/// socket, a PCM stream, a terminal), which stays on the host's retry path
/// for now.
///
/// The first attempt ran on the host's staged copy of the buffer. The park
/// keeps the caller's own buffer address instead, read from the caller's
/// request in its channel (`Process::task_channel_addr`), so nothing staged
/// outlives this call: the re-execution (`wait_retry::transfer_once`) reads
/// or writes the caller's memory directly. The open file description is
/// pinned, as for a parked lock.
fn park_blocked_transfer(syscall_nr: u32, staged: &[i64; 6]) -> Option<i32> {
    use crate::wait_retry::{
        transfer_reads, MAX_PARKED_TRANSFER, SYS_READ, SYS_RECVFROM, SYS_SENDTO, SYS_WRITE,
    };
    use wasm_posix_shared::channel::{ARGS_COUNT, ARGS_OFFSET, ARG_SIZE};

    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let tid = table.current_tid();
    let (proc, locks) = table.current_process_and_advisory_locks()?;
    let fd = staged[0] as i32;
    let flags = if syscall_nr == SYS_READ || syscall_nr == SYS_WRITE {
        0
    } else {
        staged[3] as u32
    };
    if flags & wasm_posix_shared::socket::MSG_DONTWAIT != 0 {
        return None;
    }
    // An address argument (a datagram's peer) stays on the host's path; with
    // none, sendto/recvfrom are send/recv.
    let has_address = match syscall_nr {
        SYS_RECVFROM => staged[4] != 0 || staged[5] != 0,
        SYS_SENDTO => staged[4] != 0,
        _ => false,
    };
    if has_address {
        return None;
    }
    let ofd = proc
        .fd_table
        .get(fd)
        .ok()
        .and_then(|entry| proc.ofd_table.get(entry.ofd_ref.0))?;
    if ofd.status_flags() & wasm_posix_shared::flags::O_NONBLOCK != 0 {
        return None;
    }
    let reads = transfer_reads(syscall_nr);
    // SO_RCVTIMEO / SO_SNDTIMEO, in nanoseconds; 0 when unset or not a socket.
    let timeout_ns: u64 = if ofd.file_type == crate::ofd::FileType::Socket {
        proc.sockets
            .get((-(ofd.host_handle + 1)) as usize)
            .map(|sock| if reads { sock.recv_timeout_us } else { sock.send_timeout_us })
            .map(|us| (us as u64).saturating_mul(1_000))
            .unwrap_or(0)
    } else {
        0
    };
    let pipe = if reads {
        transfer_recv_pipe(proc, fd)
    } else {
        transfer_send_pipe(proc, fd)
    }?;
    // The park re-reads the caller's request from its channel; a task without
    // one here (a pthread) stays on the host's retry path.
    let channel = proc.task_channel_addr(tid)?;

    let mut host = WasmHostIO;
    let task = channel_guest_task(proc);
    let outcome = (|| -> Result<syscalls::ParkOutcome, Errno> {
        // The caller's request as it wrote it. Its descriptor and count must
        // be the ones the host staged; anything else is a broken channel.
        let mut raw = [0u8; ARGS_COUNT * ARG_SIZE];
        if host.proc_read_bytes(task.pid as i32, channel + ARGS_OFFSET as u64, &mut raw) < 0 {
            return Err(Errno::EIO);
        }
        let arg = |i: usize| {
            let v = u64::from_le_bytes(raw[i * ARG_SIZE..(i + 1) * ARG_SIZE].try_into().unwrap());
            if task.pointer_width == 4 { v as u32 as u64 } else { v }
        };
        let (caller_fd, buf, count) = (arg(0) as u32 as i32, arg(1), arg(2));
        if caller_fd != fd || count != staged[2] as u64 || count > MAX_PARKED_TRANSFER {
            return Err(Errno::EIO);
        }
        let token = syscalls::ensure_blocking_retry_ofd_binding(
            proc, locks, &mut host, tid, syscall_nr, fd, None,
        )?;
        let deadline = if timeout_ns > 0 {
            Some(crate::wait_park::now_ns(&mut host)?.saturating_add(timeout_ns as i64))
        } else {
            None
        };
        let op = crate::wait_retry::RetryOp::Transfer {
            syscall: syscall_nr,
            fd,
            buf,
            count,
            flags,
            pipe,
            token,
            restartable: timeout_ns == 0,
        };
        let operation = crate::blocked_retry::BlockingRetryOperation::from_syscall(syscall_nr)?;
        let parked = crate::wait_park::with(|parks| {
            parks.park(
                task.pid,
                task.tid,
                crate::wait_queue::WaitKind::Transfer { operation },
                alloc::vec![op.source()],
                deadline,
                crate::wait_park::Resume::Retry(op),
            )
        });
        match parked {
            Ok(generation) => Ok(syscalls::ParkOutcome::Parked(generation)),
            Err(error) => {
                let _ = syscalls::release_blocking_retry_binding(proc, locks, &mut host, tid, token);
                Err(error)
            }
        }
    })();
    Some(report_park(outcome))
}

/// Re-execute every parked call whose source fired (`wait_retry`). A call
/// that would still block stays parked; anything else is its answer.
fn settle_retry_waits() {
    // A re-executed transfer can itself change a pipe's readiness (a read
    // frees room a parked writer needs), so loop until a pass decides
    // nothing new. Every pass that continues consumed a readiness change; a
    // pass with nothing dirty ends it.
    for _ in 0..64 {
        if !settle_retry_waits_once() {
            return;
        }
    }
}

/// One re-execution pass; returns whether anything was dirty.
/// Publish a parked transfer's successful result straight into the task's
/// channel, from inside the kernel entry that made it ready, and return the
/// completion flags to queue (`FLAG_PUBLISHED`, or 0 when the host must
/// publish it as for any other park).
///
/// WHY: a blocked reader or writer used to resume only after the host's
/// completion drain ran and its deferred publication happened at the end of
/// the entry -- two extra hops on every wake of a pipe that keeps filling
/// and emptying. Measured on the pipe benchmark that is most of the cost a
/// kernel park adds over a running transfer (docs/plans/
/// 2026-09-27-guest-waits-into-rust.md, step 5b).
///
/// The result is published only when nothing later can change it or needs
/// the host's publication path; otherwise this returns 0 and the queued path
/// runs unchanged:
/// - Final outcome. The transfer has happened: the bytes moved and the
///   value is the count. Nothing later in this entry can undo that. A signal
///   already pending for the task must ride with this completion (the host
///   attaches it at publication), so one targeting it forces the queued
///   path. A signal generated later in the entry is generated after the call
///   completed and is delivered at the task's next syscall, exactly as one
///   generated just after a host publication; and the task's next park sees
///   it at once (its process is swept when it parks). A task has one park at
///   a time and `finish` removes it, so no second completion can exist.
/// - Cancellation, decided here without asking the host. A `pthread_cancel`
///   of a request that came through `__syscall_cp` with cancellation wake
///   allowed is applied to this park by the kernel's exact-task cleanup
///   (SYS_THREAD_CANCEL on the target's channel), in the cancel's own entry,
///   so the park is gone (`FLAG_CANCELLED`) before any completion can exist.
///   Any other cancel -- a plain syscall, or cancellation disabled -- stays
///   pending in the host for the thread's next cancellation point, and the
///   queued path does nothing with it at completion either: the host acts
///   on a pending cancel only before a request parks
///   (`interruptPendingCancellationBeforeRegistration`) and in that cleanup.
///   Publishing here therefore gives the same result and leaves the cancel
///   armed exactly as the queued path does.
/// - The park is the authority. The completion being decided belongs to
///   the task's one live park; a channel the host retired (exit, exec,
///   teardown) has no park, because those paths retire it here first.
///   Stopped is the kernel's own process state, which the host mirrors.
/// - Shared memory. A process with any `MAP_SHARED` mapping or SysV
///   attachment or a mapped DRI buffer needs the host's coherence step at
///   the syscall boundary, so it takes the queued path.
/// - A stopped process, a dead or unknown task, or an unregistered channel
///   address takes the queued path.
fn publish_transfer_directly(pid: u32, tid: u32, op: &crate::wait_retry::RetryOp, value: i32) -> u32 {
    if !matches!(op, crate::wait_retry::RetryOp::Transfer { .. }) || value < 0 {
        return 0;
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(pid) else { return 0 };
    if proc.state != crate::process::ProcessState::Running
        // Grouped publication has its own retained ProcessTable completion
        // identity and physical hold. It must finish through that owner.
        || table.memory_group_task(pid, tid).ok().flatten().is_some()
        || !proc.is_live_explicit_tid(tid)
        || crate::wait_park::signal_targets_task(proc, tid)
        || proc.memory.has_shared_mapping()
        || !proc.dri_bindings.is_empty()
        || unsafe { crate::memory::global_shared_mapping_table() }.sysv_mapping_count_for(pid) != 0
    {
        return 0;
    }
    let Some(channel) = proc.task_channel_addr(tid) else { return 0 };
    if unsafe { host_publish_wait_completion(pid as i32, channel, value as i64, 0) } == 0 {
        wasm_posix_shared::wait_completion_wire::FLAG_PUBLISHED
    } else {
        0
    }
}

fn settle_retry_waits_once() -> bool {
    let waiters = crate::wait_park::with(|p| p.take_dirty_retry_waiters());
    if waiters.is_empty() {
        return false;
    }
    let mut host = WasmHostIO;
    for (id, pid, tid, op) in waiters {
        let outcome = {
            let table = unsafe { &mut *PROCESS_TABLE.0.get() };
            let Some((proc, locks)) = table.process_and_advisory_locks(pid) else { continue };
            if !proc.is_live_explicit_tid(tid) {
                continue;
            }
            let outcome = op.attempt(proc, locks, &mut host, tid);
            syscalls::finish_scm_rights_cleanup(locks, &mut host);
            outcome
        };
        let value = match outcome {
            Err(Errno::EAGAIN) => continue,
            Ok(value) => value,
            Err(error) => -(error as i32),
        };
        let flags = match op {
            crate::wait_retry::RetryOp::Transfer { .. } => publish_transfer_directly(pid, tid, &op, value),
            _ => 0,
        };
        crate::wait_park::with(|p| p.finish_retry_waiter_with_flags(id, op, value, flags));
    }
    true
}

/// Offer every parked `rt_sigtimedwait` the signals in its set, after a signal
/// generation and before the generic sweep (which would otherwise deliver a
/// set member that happens to be unblocked). With no generation since the
/// last sweep it is one flag read.
fn settle_signal_waits() {
    let waiters = crate::wait_park::with(|p| p.dirty_signal_waiters());
    if waiters.is_empty() {
        return;
    }
    let mut host = WasmHostIO;
    for (id, pid, tid, wait) in waiters {
        let (taken, pointer_width) = {
            let table = unsafe { &mut *PROCESS_TABLE.0.get() };
            let Some(proc) = table.get_mut(pid) else { continue };
            if !proc.is_live_explicit_tid(tid) {
                continue;
            }
            (crate::wait_signal::take_signal_for(proc, tid, wait.mask), proc.pointer_width)
        };
        let Some(taken) = taken else { continue };
        let task = syscalls::GuestTask { pid, tid, pointer_width };
        let value = wait
            .report(&mut host, task, &taken)
            .unwrap_or_else(|error| -(error as i32));
        crate::wait_park::with(|p| p.finish_signal_waiter(id, pid, tid, value));
    }
}

/// nanosleep / clock_nanosleep / usleep from a channel: the kernel owns the
/// sleep (see `syscalls::sys_nanosleep`). Pending default-action signals are
/// still applied on the way out, as for every other syscall.
fn channel_sleep(
    sleep: impl FnOnce(&mut WasmHostIO, syscalls::GuestTask) -> Result<syscalls::ParkOutcome, Errno>,
) -> i32 {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    let task = channel_guest_task(proc);
    let mut host = WasmHostIO;
    let result = report_park(sleep(&mut host, task));
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// ppoll / pselect6
// ---------------------------------------------------------------------------

/// ppoll — poll with atomic signal mask swap.
/// has_mask: 1 if a signal mask was provided (even if all-zero), 0 if NULL.
pub fn kernel_ppoll(
    fds_ptr: *mut u8,
    nfds: u32,
    timeout_ms: i32,
    has_mask: u32,
    mask_lo: u32,
    mask_hi: u32,
) -> i32 {
    let (_gkl, proc, mut peers, advisory_locks) = unsafe { get_process_peers_and_locks() };
    let fds = unsafe {
        slice::from_raw_parts_mut(fds_ptr as *mut wasm_posix_shared::WasmPollFd, nfds as usize)
    };
    let mask = if has_mask != 0 {
        Some(((mask_hi as u64) << 32) | (mask_lo as u64))
    } else {
        None
    };
    let mut host = WasmHostIO;
    let result = match syscalls::sys_ppoll_with_peers(proc, &mut host, fds, timeout_ms, mask, &mut peers) {
        Ok(n) => n,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

/// pselect6 — select with atomic signal mask swap.
/// has_mask: 1 if a signal mask was provided (even if all-zero), 0 if NULL.
pub fn kernel_pselect6(
    nfds: i32,
    readfds_ptr: *mut u8,
    writefds_ptr: *mut u8,
    exceptfds_ptr: *mut u8,
    timeout_ms: i32,
    has_mask: u32,
    mask_lo: u32,
    mask_hi: u32,
) -> i32 {
    let (_gkl, proc, mut peers, advisory_locks) = unsafe { get_process_peers_and_locks() };
    let Ok(fd_set_bytes) = wasm_posix_shared::select::slot_bytes(nfds as i64) else {
        return -(Errno::EINVAL as i32);
    };

    let readfds = if readfds_ptr.is_null() {
        None
    } else {
        Some(unsafe {
            core::slice::from_raw_parts_mut(readfds_ptr, fd_set_bytes)
        })
    };
    let writefds = if writefds_ptr.is_null() {
        None
    } else {
        Some(unsafe {
            core::slice::from_raw_parts_mut(writefds_ptr, fd_set_bytes)
        })
    };
    let exceptfds = if exceptfds_ptr.is_null() {
        None
    } else {
        Some(unsafe {
            core::slice::from_raw_parts_mut(exceptfds_ptr, fd_set_bytes)
        })
    };

    let mask = if has_mask != 0 {
        Some(((mask_hi as u64) << 32) | (mask_lo as u64))
    } else {
        None
    };

    let mut host = WasmHostIO;
    let result = match syscalls::sys_pselect6_with_peers(
        proc, &mut host, nfds, readfds, writefds, exceptfds, timeout_ms, mask, &mut peers,
    ) {
        Ok(n) => n,
        Err(e) => -(e as i32),
    };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut host);
    result
}

// ---------------------------------------------------------------------------
// TCP bridge exports — used by the host to inject external TCP connections
// into the kernel's pipe-buffer-backed socket system.
// ---------------------------------------------------------------------------

/// Inject an external TCP connection into a listening socket's backlog.
///
/// Called by the host when a real TCP connection arrives. Pre-allocates
/// pipe buffers in the global pipe table and pushes a `PendingConnection`
/// onto the listener's shared accept queue. Any process that has the
/// listener fd open (the original bound process or any fork-inherited
/// copy) can then pop the entry via `accept()` and create its own
/// accepted SocketInfo, matching POSIX shared-listener semantics.
///
/// `pid`+`listener_fd` are still required so the host can locate the
/// listener (and so we can fail with ESRCH/EBADF/ENOTSOCK if the host
/// passed something stale), but the routing of which process eventually
/// accepts is no longer determined here — workers race for it via accept().
///
/// Returns the recv_pipe_idx on success (host derives send_pipe_idx = recv_pipe_idx + 1),
/// or negative errno on error.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_inject_connection(
    pid: u32,
    listener_fd: i32,
    peer_addr_a: u32,
    peer_addr_b: u32,
    peer_addr_c: u32,
    peer_addr_d: u32,
    peer_port: u32,
    local_addr: u32,
) -> i32 {
    use crate::ofd::FileType;
    use crate::pipe::PipeBuffer;
    use crate::socket::{PendingConnection, SocketState};

    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let proc = match table.get_mut(pid) {
        Some(p) => p,
        None => return -(Errno::ESRCH as i32),
    };

    // Look up the listener socket via fd
    let entry = match proc.fd_table.get(listener_fd) {
        Ok(e) => e,
        Err(e) => return -(e as i32),
    };
    let ofd = match proc.ofd_table.get(entry.ofd_ref.0) {
        Some(o) => o,
        None => return -(Errno::EBADF as i32),
    };
    if ofd.file_type != FileType::Socket {
        return -(Errno::ENOTSOCK as i32);
    }
    let listener_idx = (-(ofd.host_handle + 1)) as usize;

    let sock = match proc.sockets.get(listener_idx) {
        Some(s) => s,
        None => return -(Errno::EBADF as i32),
    };
    if sock.state != SocketState::Listening {
        return -(Errno::EINVAL as i32);
    }
    // The injected transport does not yet carry the listener's linger
    // contract through final close. Leave its accept queue untouched.
    if sock.linger_onoff != 0 {
        return -(Errno::EOPNOTSUPP as i32);
    }
    let shared_idx = match sock.shared_backlog_idx {
        Some(i) => i,
        // Should always be set for AF_INET/AF_INET6 listeners (sys_listen allocates
        // it). Defensive: refuse the inject rather than fall back to a
        // per-process backlog that fork siblings can't see.
        None => return -(Errno::EINVAL as i32),
    };
    let accept_wake_idx = sock.accept_wake_idx;

    if let Err(error) = unsafe { crate::socket::shared_listener_backlog_table().prepare_push(shared_idx) } {
        return -(error as i32);
    }

    // Allocate the recv/send pipes in the GLOBAL pipe table so any process
    // sharing this listener can read/write them after accept(). The host
    // TCP bridge assumes the indices are consecutive (it derives
    // sendPipeIdx as recvPipeIdx + 1), so use alloc_pair which preserves
    // that invariant even when the free list is in play.
    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let (recv_pipe_idx, send_pipe_idx) = match pipe_table.alloc_tcp_pair(65536) {
        Ok(pair) => pair,
        Err(error) => return -(error as i32),
    };

    let pc = PendingConnection {
        local_addr: local_addr.to_be_bytes(),
        peer_addr: [
            peer_addr_a as u8,
            peer_addr_b as u8,
            peer_addr_c as u8,
            peer_addr_d as u8,
        ],
        peer_addr6: [0; 16],
        peer_is_ipv6: false,
        peer_port: peer_port as u16,
        peer_cred: None,
        recv_pipe_idx,
        send_pipe_idx,
        host_connection_id: pipe_table.get(recv_pipe_idx).unwrap().tcp_connection_id(),
    };
    let pushed = unsafe { crate::socket::shared_listener_backlog_table().publish_prepared(shared_idx, pc) };
    if !pushed {
        // Slot was freed (last listener closed concurrently) — release pipes
        pipe_table.discard_unclaimed(recv_pipe_idx);
        pipe_table.discard_unclaimed(send_pipe_idx);
        return -(Errno::EBADF as i32);
    }

    if let Some(idx) = accept_wake_idx {
        crate::wakeup::push_accept(idx);
    }

    recv_pipe_idx as i32
}

/// Return the identity minted with this pair while the injection still owns
/// both slots. The host retains it alongside its copied pipe indexes.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_tcp_connection_id(recv: u32, send: u32) -> u32 {
    if recv.checked_add(1) != Some(send) {
        return 0;
    }
    let table = unsafe { crate::pipe::global_pipe_table() };
    let token = table
        .get(recv as usize)
        .map(|pipe| pipe.tcp_connection_id())
        .unwrap_or(0);
    if table
        .get(send as usize)
        .is_some_and(|pipe| pipe.tcp_connection_id() == token)
    {
        token
    } else {
        0
    }
}
/// Reset only backing still carrying this connection's identity. A half-close
/// may have released one pipe; its index must not authorize its replacement.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_reset_tcp_connection(recv: u32, send: u32, token: u32) -> i32 {
    let pipes = unsafe { crate::pipe::global_pipe_table() };
    let result = match pipes.reset_tcp_connection(recv as usize, send as usize, token) {
        Ok(()) => {
            unsafe { crate::socket::shared_listener_backlog_table() }
                .cancel_injected_connection(pipes, recv as usize, send as usize, token);
            0
        }
        Err(error) => -(error as i32),
    };
    finish_machine_scm_rights_cleanup_if_pending();
    result
}

/// Report a transport-observed reset without canceling an established
/// connection in the accept queue. The bridge can continue writing bytes
/// already delivered to it until it reports that its receive side is drained.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_report_tcp_peer_reset(
    recv: u32,
    send: u32,
    token: u32,
    receive_drained: u32,
) -> i32 {
    let receive_drained = match receive_drained {
        0 => false,
        1 => true,
        _ => return -(Errno::EINVAL as i32),
    };
    let pipes = unsafe { crate::pipe::global_pipe_table() };
    match pipes.report_tcp_peer_reset(recv as usize, send as usize, token, receive_drained) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Inject a UDP datagram into the kernel's AF_INET SOCK_DGRAM receive path.
///
/// The host virtual-network backend calls this after routing a datagram to a
/// machine. The datagram is delivered only to sockets owned by `pid` whose
/// bound address/port and connected-peer filter accept the source.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_inject_datagram(
    pid: u32,
    dst_addr_a: u32,
    dst_addr_b: u32,
    dst_addr_c: u32,
    dst_addr_d: u32,
    dst_port: u32,
    src_addr_a: u32,
    src_addr_b: u32,
    src_addr_c: u32,
    src_addr_d: u32,
    src_port: u32,
    data_ptr: *const u8,
    data_len: u32,
) -> i32 {
    let data = unsafe { slice::from_raw_parts(data_ptr, data_len as usize) };
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let proc = match table.get_mut(pid) {
        Some(p) => p,
        None => return -(Errno::ESRCH as i32),
    };
    syscalls::inject_udp_datagram_into(
        proc,
        [
            dst_addr_a as u8,
            dst_addr_b as u8,
            dst_addr_c as u8,
            dst_addr_d as u8,
        ],
        dst_port as u16,
        [
            src_addr_a as u8,
            src_addr_b as u8,
            src_addr_c as u8,
            src_addr_d as u8,
        ],
        src_port as u16,
        data,
        WasmHostIO
            .host_network_interface()
            .map(|iface| iface.address)
            .unwrap_or([0; 4]),
    )
}

/// Read data from a pipe buffer into kernel memory.
/// Returns number of bytes read, or negative errno.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_read(
    _pid: u32,
    pipe_idx: u32,
    buf_ptr: *mut u8,
    buf_len: u32,
) -> i32 {
    let buf = unsafe { slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    let read = {
        let pipe_table = unsafe { crate::pipe::global_pipe_table() };
        let pipe = match pipe_table.get_mut(pipe_idx as usize) {
            Some(p) => p,
            None => return -(Errno::EBADF as i32),
        };
        pipe.recv_plain(buf, false)
    };
    // WHY: this trusted host path normally addresses only host-injected TCP
    // pipes, but using the message-aware primitive keeps a future caller from
    // silently leaking SCM_RIGHTS if that ownership boundary broadens. The
    // table borrow above must end before cleanup re-enters it.
    finish_machine_scm_rights_cleanup_if_pending();
    read.bytes_read as i32
}

/// Write data from kernel memory into a pipe buffer.
/// Returns number of bytes written, or negative errno.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_write(
    _pid: u32,
    pipe_idx: u32,
    buf_ptr: *const u8,
    buf_len: u32,
) -> i32 {
    let buf = unsafe { slice::from_raw_parts(buf_ptr, buf_len as usize) };
    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let pipe = match pipe_table.get_mut(pipe_idx as usize) {
        Some(p) => p,
        None => return -(Errno::EBADF as i32),
    };
    match pipe.try_write(buf) {
        Ok(written) => written as i32,
        Err(error) => -(error as i32),
    }
}

/// Close the write end of a pipe buffer (signals EOF to the reader).
/// Returns 0 on success, negative errno on error.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_close_write(_pid: u32, pipe_idx: u32) -> i32 {
    {
        let pipe_table = unsafe { crate::pipe::global_pipe_table() };
        let pipe = match pipe_table.get_mut(pipe_idx as usize) {
            Some(p) => p,
            None => return -(Errno::EBADF as i32),
        };
        pipe.close_write_end();
        // free_if_closed also collects ancillary queues whose only remaining
        // readers are themselves in flight.
        pipe_table.free_if_closed(pipe_idx as usize);
    }
    // WHY: collection can recursively drop SCM_RIGHTS even though closing a
    // write end does not directly consume a message. Re-enter resource tables
    // only after the pipe-table borrow above has ended.
    finish_machine_scm_rights_cleanup_if_pending();
    0
}

/// Close the read end of a pipe buffer (signals to the writer that nobody is reading).
/// Returns 0 on success, negative errno on error.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_close_read(_pid: u32, pipe_idx: u32) -> i32 {
    {
        let pipe_table = unsafe { crate::pipe::global_pipe_table() };
        let pipe = match pipe_table.get_mut(pipe_idx as usize) {
            Some(p) => p,
            None => return -(Errno::EBADF as i32),
        };
        pipe.close_read_end();
        pipe_table.free_if_closed(pipe_idx as usize);
    }
    // WHY: close_read_end drops any stream rights that can no longer be
    // received. Defer host/backing cleanup until the pipe-table borrow has
    // ended, while keeping the ordinary host-TCP path to one queue check.
    finish_machine_scm_rights_cleanup_if_pending();
    0
}

/// Check if a pipe's write end is still open.
/// Returns 1 if open, 0 if closed, negative errno on error.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_is_write_open(_pid: u32, pipe_idx: u32) -> i32 {
    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let pipe = match pipe_table.get(pipe_idx as usize) {
        Some(p) => p,
        None => return -(Errno::EBADF as i32),
    };
    if pipe.is_write_end_open() {
        1
    } else {
        0
    }
}

/// Check if a pipe accepts writes through a real reader or TCP discard sink.
/// Returns 1 if open, 0 if closed, negative errno on error.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_is_read_open(_pid: u32, pipe_idx: u32) -> i32 {
    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let pipe = match pipe_table.get(pipe_idx as usize) {
        Some(p) => p,
        None => return -(Errno::EBADF as i32),
    };
    if pipe.is_read_end_open() {
        1
    } else {
        0
    }
}

/// Check if a pipe has at least one application-owned reader.
/// Returns 1 for a real reader, 0 for a TCP discard sink or closed read end,
/// and negative errno on error.
///
/// `pid` is ignored for ABI compatibility; `pipe_idx` addresses the global
/// pipe table.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pipe_has_readers(_pid: u32, pipe_idx: u32) -> i32 {
    let pipe_table = unsafe { crate::pipe::global_pipe_table() };
    let pipe = match pipe_table.get(pipe_idx as usize) {
        Some(p) => p,
        None => return -(Errno::EBADF as i32),
    };
    if pipe.has_readers() {
        1
    } else {
        0
    }
}

/// The `index`-th fd watched by a live epoll registration of `pid` (across
/// all its epoll instances), or -1 past the end. A parked epoll_wait
/// registers targeted wakeups on these fds; the host reads them from the
/// kernel's registrations instead of mirroring epoll_ctl.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_epoll_watched_fd(pid: u32, index: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(pid) else { return -1 };
    syscalls::epoll_watched_fd(proc, index as usize).unwrap_or(-1)
}

/// Look up the recv pipe index for a socket fd.
/// Returns the recv_buf_idx or -1 if the fd is not a connected socket.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_socket_recv_pipe(pid: u32, fd: i32) -> i32 {
    use crate::ofd::FileType;

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = match table.get(pid) {
        Some(p) => p,
        None => return -1,
    };
    let entry = match proc.fd_table.get(fd) {
        Ok(e) => e,
        Err(_) => return -1,
    };
    let ofd = match proc.ofd_table.get(entry.ofd_ref.0) {
        Some(o) => o,
        None => return -1,
    };
    if ofd.file_type != FileType::Socket {
        return -1;
    }
    let sock_idx = (-(ofd.host_handle + 1)) as usize;
    let sock = match proc.sockets.get(sock_idx) {
        Some(s) => s,
        None => return -1,
    };
    match sock.recv_buf_idx {
        Some(idx) => idx as i32,
        None => -1,
    }
}

/// Look up the pipe/buffer index for a fd (for reading).
/// For pipe fds: returns the pipe index.
/// For socket fds: returns recv_buf_idx.
/// Returns -1 if the fd is not a pipe or connected socket.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fd_pipe_idx(pid: u32, fd: i32) -> i32 {
    use crate::ofd::FileType;

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = match table.get(pid) {
        Some(p) => p,
        None => return -1,
    };
    let entry = match proc.fd_table.get(fd) {
        Ok(e) => e,
        Err(_) => return -1,
    };
    let ofd = match proc.ofd_table.get(entry.ofd_ref.0) {
        Some(o) => o,
        None => return -1,
    };
    match ofd.file_type {
        FileType::Pipe if ofd.host_handle < 0 => (-(ofd.host_handle + 1)) as i32,
        FileType::Socket => {
            let sock_idx = (-(ofd.host_handle + 1)) as usize;
            match proc.sockets.get(sock_idx) {
                Some(sock) => match sock.recv_buf_idx {
                    Some(idx) => idx as i32,
                    None => -1,
                },
                None => -1,
            }
        }
        _ => -1,
    }
}

/// Look up the accept-readiness wake token for a listening socket fd.
/// Returns -1 if the fd is not a listening socket with a wake token.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fd_accept_wake_idx(pid: u32, fd: i32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(pid) else {
        return -1;
    };
    let Ok(entry) = proc.fd_table.get(fd) else {
        return -1;
    };
    syscalls::listener_accept_wake_for_entry(proc, entry)
        .map(|idx| idx as i32)
        .unwrap_or(-1)
}

/// Collect the targeted wake tokens an `epoll_pwait` on `epfd` should register
/// against, resolved from the kernel's own interest list.
///
/// # Why this is a kernel export and not a host loop
///
/// The host used to keep a `"pid:epfd"` -> interest-array mirror in
/// TypeScript, seeded from `epoll_create1` and replayed from every
/// `epoll_ctl`, purely so it could call `kernel_get_socket_recv_pipe` and
/// `kernel_get_fd_accept_wake_idx` once per interest. Since the epoll instance
/// became owned by the open file description rather than the process
/// (`descriptor_backing::with_epolls`), that mirror was not merely redundant
/// but a *weaker model*: it was per-process and keyed on numeric descriptors,
/// where an interest is shared across `fork` and keyed on `(fd, OfdId)`. The
/// join belongs where the interest list lives.
///
/// `kind` selects the token family, because the two are separate host wake
/// domains and the caller keys them separately:
///
/// * `0` — pipe/socket receive-buffer indices, for every interest.
/// * `1` — listener accept-wake tokens, for interests that asked for
///   `EPOLLIN`.
///
/// Writes up to `out_len` bytes as little-endian `i32` values at `out_ptr` and
/// returns the number of values written, or a negative errno. A buffer too
/// small for the whole set is `-E2BIG`: a truncated wake set would silently
/// lose a wakeup, which is a hang, so it must be a loud failure rather than a
/// partial answer.
///
/// The tokens are an optimization, not a correctness requirement — the caller
/// also re-checks readiness on a timer — but an interest resolved here is one
/// the *calling* process can currently reach, matching what `sys_epoll_pwait`
/// itself will evaluate.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_epoll_wake_indices(
    pid: u32,
    epfd: i32,
    kind: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    use wasm_posix_shared::epoll::EPOLLIN;

    const KIND_PIPE: u32 = 0;
    const KIND_ACCEPT: u32 = 1;
    // Validated before any work, so an unknown `kind` is EINVAL even when the
    // interest list is empty and the loop below would never see it.
    if kind != KIND_PIPE && kind != KIND_ACCEPT {
        return -(Errno::EINVAL as i32);
    }

    // The borrow ends with this block: the resolved interests are owned, and
    // the per-fd lookups below re-derive their own process reference.
    let interests = {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        let Some(proc) = table.get(pid) else {
            return -(Errno::ESRCH as i32);
        };
        match syscalls::epoll_wait_resolved_interests(proc, epfd) {
            Ok(interests) => interests,
            Err(e) => return -(e as i32),
        }
    };

    let index_for = |fd: i32, events: u32| {
        if kind == KIND_PIPE {
            kernel_get_socket_recv_pipe(pid, fd)
        } else if events & EPOLLIN != 0 {
            kernel_get_fd_accept_wake_idx(pid, fd)
        } else {
            -1
        }
    };
    let count = interests.iter().filter(|(fd, interest)| index_for(*fd, interest.events) >= 0).count();

    let needed = match count.checked_mul(core::mem::size_of::<i32>()) {
        Some(needed) => needed,
        None => return -(Errno::EOVERFLOW as i32),
    };
    if needed > out_len as usize {
        return -(Errno::E2BIG as i32);
    }
    if count != 0 {
        if out_ptr.is_null() {
            return -(Errno::EFAULT as i32);
        }
        let mut offset = 0;
        for (fd, interest) in &interests {
            let index = index_for(*fd, interest.events);
            if index >= 0 {
                let bytes = index.to_le_bytes();
                unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr.add(offset), bytes.len()); }
                offset += bytes.len();
            }
        }
    }
    count as i32
}

/// Find the lowest live listener fd carrying `wake_idx` in `pid`.
///
/// The wake token identifies the shared listener/open-description state across
/// descriptor aliases. Iterating the kernel fd table lets the host remap a
/// listener mirror after exec closes a CLOEXEC alias without guessing the
/// process's current `RLIMIT_NOFILE` ceiling.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_find_listener_fd_by_accept_wake(pid: u32, wake_idx: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    table
        .get(pid)
        .and_then(|proc| syscalls::find_listener_fd_by_accept_wake(proc, wake_idx))
        .unwrap_or(-1)
}

/// Check if a file descriptor has O_NONBLOCK set.
/// Returns 1 if non-blocking, 0 if blocking, -1 if fd not found.
///
/// Recognizes regular fds from the process fd/ofd tables AND mqueue
/// descriptors (from the global MqueueTable; descriptor numbers are in the
/// 0x40000000+ range and not in any `proc.fd_table`). This lets the host's
/// handleBlockingRetry use a single nonblock check for both real fds and
/// mq_timedsend/mq_timedreceive.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_is_fd_nonblock(pid: u32, fd: i32) -> i32 {
    // mqueue descriptors live in a separate global table.
    let mq_table = unsafe { crate::mqueue::global_mqueue_table() };
    if let Some(nb) = mq_table.is_nonblock(fd as u32) {
        return if nb { 1 } else { 0 };
    }

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = match table.get(pid) {
        Some(p) => p,
        None => return -1,
    };
    let entry = match proc.fd_table.get(fd) {
        Ok(e) => e,
        Err(_) => return -1,
    };
    let ofd = match proc.ofd_table.get(entry.ofd_ref.0) {
        Some(o) => o,
        None => return -1,
    };
    if ofd.file_type == crate::ofd::FileType::PcmPlayback {
        return match crate::audio::is_nonblock(ofd.host_handle) {
            Ok(true) => 1,
            Ok(false) => 0,
            Err(_) => -1,
        };
    }
    if ofd.status_flags() & wasm_posix_shared::flags::O_NONBLOCK != 0 {
        1
    } else {
        0
    }
}

/// Get socket timeout in milliseconds for a fd.
/// is_recv: 1 = SO_RCVTIMEO, 0 = SO_SNDTIMEO.
/// Returns timeout in ms, 0 if no timeout, -1 if fd is not a socket.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_socket_timeout_ms(pid: u32, fd: i32, is_recv: i32) -> i64 {
    use crate::ofd::FileType;

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = match table.get(pid) {
        Some(p) => p,
        None => return -1,
    };
    let entry = match proc.fd_table.get(fd) {
        Ok(e) => e,
        Err(_) => return -1,
    };
    let ofd = match proc.ofd_table.get(entry.ofd_ref.0) {
        Some(o) => o,
        None => return -1,
    };
    if ofd.file_type != FileType::Socket {
        return -1;
    }
    let sock_idx = (-(ofd.host_handle + 1)) as usize;
    let sock = match proc.sockets.get(sock_idx) {
        Some(s) => s,
        None => return -1,
    };
    let timeout_us = if is_recv != 0 {
        sock.recv_timeout_us
    } else {
        sock.send_timeout_us
    };
    // Convert microseconds to milliseconds (round up to avoid 0ms for non-zero timeouts)
    if timeout_us == 0 {
        0
    } else {
        ((timeout_us + 999) / 1000) as i64
    }
}

/// Look up the send pipe/buffer index for a fd (for writing).
/// For pipe fds: returns the pipe index.
/// For socket fds: returns send_buf_idx. For PCM playback: returns the
/// stream's writable-capacity wake token.
/// Returns -1 if the fd has no targeted writable wake token.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_get_fd_send_pipe_idx(pid: u32, fd: i32) -> i32 {
    use crate::ofd::FileType;

    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let proc = match table.get(pid) {
        Some(p) => p,
        None => return -1,
    };
    let entry = match proc.fd_table.get(fd) {
        Ok(e) => e,
        Err(_) => return -1,
    };
    let ofd = match proc.ofd_table.get(entry.ofd_ref.0) {
        Some(o) => o,
        None => return -1,
    };
    match ofd.file_type {
        FileType::Pipe if ofd.host_handle < 0 => (-(ofd.host_handle + 1)) as i32,
        FileType::Socket => {
            let sock_idx = (-(ofd.host_handle + 1)) as usize;
            match proc.sockets.get(sock_idx) {
                Some(sock) => match sock.send_buf_idx {
                    Some(idx) => idx as i32,
                    None => -1,
                },
                None => -1,
            }
        }
        FileType::PcmPlayback => crate::audio::wake_token_for_handle(ofd.host_handle)
            .map(|token| token as i32)
            .unwrap_or(-1),
        _ => -1,
    }
}

// ── PTY host exports ──
// These exports allow the host to create and drive PTY pairs from outside
// the kernel's syscall channel (e.g. for browser xterm.js integration).

/// Create a PTY pair and wire fds 0/1/2 of `pid` to the slave side.
/// Returns the PTY index on success, or negative errno on failure.
///
/// This replaces the current stdin/stdout/stderr OFDs with a PtySlave so that
/// `isatty()` returns true and the process gets a real terminal.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pty_create(pid: u32) -> i32 {
    use crate::fd::OpenFileDescRef;
    use crate::ofd::FileType;
    use wasm_posix_shared::flags::O_RDWR;

    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let (proc, advisory_locks) = match table.process_and_advisory_locks(pid) {
        Some(fields) => fields,
        None => return -(Errno::ESRCH as i32),
    };

    // Allocate a new PTY pair
    let pty_idx = match crate::pty::alloc_pty(proc.effective_uid(), proc.effective_gid()) {
        Some(idx) => idx,
        None => return -(Errno::ENOSPC as i32),
    };

    // Configure the PTY pair
    {
        let pty = crate::pty::get_pty(pty_idx).unwrap();
        pty.locked = false; // unlockpt equivalent
        pty.slave_refs = 1; // one OFD references the slave
        pty.master_refs = 1; // host holds the master side

        // Set controlling terminal
        pty.terminal.session_id = pid as i32;
        pty.terminal.foreground_pgid = pid as i32;
    }

    // Create a PtySlave OFD. host_handle stores pty_idx for the kernel's
    // read/write handlers to find the right PTY pair.
    let path = {
        extern crate alloc;
        use alloc::format;
        format!("/dev/pts/{}", pty_idx).into_bytes()
    };
    let prepared = match proc.ofd_table.prepare(FileType::PtySlave, O_RDWR, &path) {
        Ok(prepared) => prepared,
        Err(error) => {
            crate::pty::free_pty(pty_idx);
            return -(error as i32);
        }
    };
    let ofd_idx = proc.ofd_table.publish(prepared, pty_idx as i64);

    // Close the existing stdio descriptors through the normal machine path.
    // Directly replacing fd-table entries would bypass POSIX close-any-fd
    // cleanup, final-OFD/flock cleanup, and host/backing release.
    let mut host = WasmHostIO;
    for fd in 0..3i32 {
        if proc.fd_table.get(fd).is_ok() {
            if let Err(err) = syscalls::sys_close_with_locks(proc, advisory_locks, &mut host, fd) {
                // The close operation may already have consumed the old fd,
                // just as close(2) may report a late I/O failure. Drop the
                // not-yet-installed PTY OFD and its resource references.
                proc.ofd_table.dec_ref(ofd_idx);
                let should_free = if let Some(pty) = crate::pty::get_pty(pty_idx) {
                    if pty.slave_refs > 0 {
                        pty.slave_refs -= 1;
                    }
                    if pty.master_refs > 0 {
                        pty.master_refs -= 1;
                    }
                    !pty.is_alive()
                } else {
                    false
                };
                if should_free {
                    crate::pty::free_pty(pty_idx);
                }
                return -(err as i32);
            }
        }
    }

    // Point fds 0, 1, 2 to the shared PtySlave OFD (ref_count = 3)
    // The OFD was created with ref_count=1, so inc_ref twice more
    proc.ofd_table.inc_ref(ofd_idx);
    proc.ofd_table.inc_ref(ofd_idx);
    let _ = proc.fd_table.set_at(0, OpenFileDescRef(ofd_idx), 0);
    let _ = proc.fd_table.set_at(1, OpenFileDescRef(ofd_idx), 0);
    let _ = proc.fd_table.set_at(2, OpenFileDescRef(ofd_idx), 0);

    // Set the session ID on the process itself. kernel_pty_create implicitly
    // claims a new session (equivalent to setsid() + TIOCSCTTY in POSIX), so
    // mark the process as a session leader — this is what gates the setpgid
    // EPERM check and what forked children correctly DON'T inherit.
    proc.sid = pid;
    proc.is_session_leader = true;

    pty_idx as i32
}

/// Write data from the host (master side) to a PTY's input, processing
/// it through the line discipline. Returns bytes consumed.
///
/// If ISIG is enabled and a signal character is received (Ctrl-C, Ctrl-\,
/// Ctrl-Z), the corresponding signal is raised on the foreground process group.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pty_master_write(pty_idx: u32, buf_ptr: *const u8, buf_len: u32) -> i32 {
    let pty = match crate::pty::get_pty(pty_idx as usize) {
        Some(p) => p,
        None => return -(Errno::ENOENT as i32),
    };

    let data = unsafe { core::slice::from_raw_parts(buf_ptr, buf_len as usize) };

    // Collect signals generated by ISIG processing.
    // We need the foreground pgid from the PTY before we borrow the process table.
    let mut pending_signals: [(u32, i32); 3] = [(0, 0); 3];
    let mut signal_count = 0usize;

    for &byte in data {
        if let Some(signum) = pty.process_master_input(byte) {
            let fg_pgid = pty.terminal.foreground_pgid;
            if signal_count < pending_signals.len() {
                pending_signals[signal_count] = (signum, fg_pgid);
                signal_count += 1;
            }
        }
    }

    // Hand input signals to the process table after the PTY borrow ends.
    if signal_count > 0 {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        for &(signum, fg_pgid) in &pending_signals[..signal_count] {
            if fg_pgid > 0 {
                table.signal_pty_foreground_group(fg_pgid as u32, signum);
            }
        }
    }

    // After writing input, wake any slave reader by ensuring data is available.
    // The host is responsible for calling scheduleWakeBlockedRetries().
    buf_len as i32
}

/// Read data from the PTY output buffer (master side reads slave's output).
/// Returns bytes read, or 0 if the output buffer is empty.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pty_master_read(pty_idx: u32, buf_ptr: *mut u8, buf_len: u32) -> i32 {
    let pty = match crate::pty::get_pty(pty_idx as usize) {
        Some(p) => p,
        None => return -(Errno::ENOENT as i32),
    };

    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, buf_len as usize) };
    pty.master_read(buf) as i32
}

/// Set the window size of a PTY and send SIGWINCH to the foreground process group.
/// Returns 0 on success, negative errno on failure.
///
/// SIGWINCH is only raised when the new dimensions differ from the stored
/// dimensions. POSIX SIGWINCH semantics are "on actual size change", and
/// raising it on no-op calls would mid-render-interrupt TUIs that subscribe
/// to it (ink/blessed re-render on 'resize'), corrupting cursor accounting.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pty_set_winsize(pty_idx: u32, rows: u32, cols: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.set_pty_winsize(pty_idx as usize, rows as u16, cols as u16, &mut WasmHostIO) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

// ---------------------------------------------------------------------------
// /dev/input/mice — host-injected PS/2 packets
// ---------------------------------------------------------------------------

/// Push a single mouse motion / button event into the kernel-side queue
/// for `/dev/input/mice`. The host calls this when a canvas mouse event
/// fires; user processes consume the resulting PS/2 packets via `read()`.
///
/// `dx` / `dy` are in the PS/2 sense (positive dy = mouse moved up — the
/// host inverts browser deltaY before calling). Out-of-range values are
/// clamped to signed 8-bit by the kernel-side encoder. `buttons` is a
/// bitmask: bit 0 = left, 1 = right, 2 = middle.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_inject_mouse_event(dx: i32, dy: i32, buttons: u32) {
    crate::mouse::inject_event(dx, dy, buttons);
}

// ---------------------------------------------------------------------------
// /dev/dsp — host-drained PCM samples
// ---------------------------------------------------------------------------

/// Drain up to `out_len` bytes of PCM audio from the kernel-side ring
/// into the host-provided buffer. Returns the number of bytes copied.
///
/// This compatibility pull path is retained for hosts that do not claim the
/// shared-clock transport. Browser AudioWorklets and the Node clocked sink
/// consume the shared ring directly, and an exclusive transport claim prevents
/// this export from racing them. Reads stop on whole-frame boundaries so a
/// caller never receives a torn PCM frame.
///
/// `out_ptr` points into kernel-wasm memory — same pattern as
/// `kernel_drain_wakeup_events`. The host's scratch allocation is the
/// canonical landing zone.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_drain_audio(out_ptr: *mut u8, out_len: u32) -> u32 {
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    crate::audio::drain_into(out) as u32
}

/// Read the currently configured `/dev/dsp` sample rate (Hz). Defaults
/// to 48000 Hz before the user program calls `SNDCTL_DSP_SPEED`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_audio_sample_rate() -> u32 {
    crate::audio::current_config().0
}

/// Read the currently configured `/dev/dsp` channel count. Defaults to
/// 2 (stereo) before the user program calls `SNDCTL_DSP_STEREO` /
/// `SNDCTL_DSP_CHANNELS`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_audio_channels() -> u32 {
    crate::audio::current_config().1
}

/// Bytes currently buffered in the `/dev/dsp` ring. Lets the host
/// estimate how much audio is queued ahead of the AudioContext clock.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_audio_pending() -> u32 {
    crate::audio::pending_bytes() as u32
}

/// Base pointer and length of the versioned PCM shared transport.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pcm_transport_ptr() -> u32 {
    crate::audio::transport_ptr() as usize as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_pcm_transport_len() -> u32 {
    crate::audio::transport_len()
}

/// Claim the single PCM consumer mode (legacy pull or shared audio clock).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pcm_claim_transport(mode: u32) -> i32 {
    match crate::audio::claim_transport(mode) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Reconcile a host-written consumer cursor and publish writer wakeups.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pcm_reconcile() -> i32 {
    crate::audio::reconcile()
}

/// Advance the Node/headless sink by an audio-clock frame budget.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_pcm_clock_update(frames: u32) -> u32 {
    crate::audio::clock_update(frames)
}

// ---------------------------------------------------------------------------
// Wakeup event drain
// ---------------------------------------------------------------------------

/// Drain pending wakeup events into the output buffer.
///
/// Each event is `wakeup_event_wire::RECORD_BYTES`: wake index (u32 LE) +
/// wake_type (u8). Returns the number of events written.
///
/// Before draining, kernel-owned parks are settled: if a signal was generated
/// since the last settle, the parked set is swept, and if any parked task's
/// result has been decided a `TYPE_WAIT_COMPLETE` event tells the host to
/// collect it with [`kernel_drain_wait_completions`]. With no park and no
/// signal this costs two field reads. After each syscall the host first calls
/// [`kernel_settle_wakeup_events`], which settles without leasing scratch, and
/// drains only when that reports queued records.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_drain_wakeup_events(
    out_ptr: *mut u8,
    out_len: u32,
    max_events: u32,
) -> u32 {
    settle_wakeup_sources();
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    crate::wakeup::drain(out, max_events)
}

/// Settle every parked wait, exactly as a drain would, and report how many
/// wake records are queued without draining them. The host calls this after
/// each syscall and leases scratch for `kernel_drain_wakeup_events` only when
/// the count is nonzero.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_settle_wakeup_events() -> u32 {
    settle_wakeup_sources();
    crate::wakeup::pending()
}

/// Note one syscall the host is about to run from a channel, with the
/// arguments as the program passed them (each `i64` as its low and high
/// 32 bits, so the call needs no BigInt), for the syscall trace and the
/// process's failure history (`crate::syscall_trace`). The in-thread
/// kernel's direct entry notes its own calls.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn kernel_trace_syscall(
    pid: u32,
    tid: u32,
    nr: u32,
    a0_lo: u32,
    a0_hi: u32,
    a1_lo: u32,
    a1_hi: u32,
    a2_lo: u32,
    a2_hi: u32,
    a3_lo: u32,
    a3_hi: u32,
    a4_lo: u32,
    a4_hi: u32,
    a5_lo: u32,
    a5_hi: u32,
) {
    let join = |lo: u32, hi: u32| (((hi as u64) << 32) | lo as u64) as i64;
    let args = [
        join(a0_lo, a0_hi),
        join(a1_lo, a1_hi),
        join(a2_lo, a2_hi),
        join(a3_lo, a3_hi),
        join(a4_lo, a4_hi),
        join(a5_lo, a5_hi),
    ];
    crate::syscall_trace::note(&mut WasmHostIO, pid, tid, nr, args);
}

/// Turn the live syscall trace on (1) or off (0); off drops what it held.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_trace_set(enabled: u32) {
    crate::syscall_trace::set_enabled(enabled != 0);
}

/// Move whole live-trace records (`wasm_posix_shared::syscall_trace_wire`)
/// into `out`, oldest first; returns how many. The rest stay queued.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_trace_drain(out_ptr: *mut u8, out_len: u32) -> u32 {
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    crate::syscall_trace::drain(out).0
}

/// Copy `pid`'s recent syscalls, one indented line each, into `out` (as
/// much as fits); returns the full length in bytes.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_history(pid: u32, out_ptr: *mut u8, out_len: u32) -> u32 {
    let text = crate::syscall_trace::history(&mut WasmHostIO, pid);
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    let copied = text.len().min(out.len());
    out[..copied].copy_from_slice(&text.as_bytes()[..copied]);
    text.len() as u32
}

/// The host retired `pid`'s registration: drop its syscall history.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_syscall_history_forget(pid: u32) {
    crate::syscall_trace::forget_process(pid);
}

/// Re-decide parked waits and queue the records their outcomes produce.
/// Each step is a flag read when nothing changed since the last pass.
fn settle_wakeup_sources() {
    settle_child_waits();
    settle_signal_waits();
    release_orphaned_ofd_locks();
    settle_retry_waits();
    settle_kgpu_waits();
    settle_memory_groups();
    if crate::wait_park::with(|parks| parks.epoll_ready()) {
        if let Ok(now) = crate::wait_park::now_ns(&mut WasmHostIO) {
            settle_epoll_waits(now);
        }
    }
    // A direct sleeper's park with a deadline (in-thread kernel) also needs
    // the host's park timer re-armed, which the completion settle does.
    let direct_deadlines = crate::wait_park::with(|parks| parks.take_direct_deadlines_changed());
    if settle_parks() || direct_deadlines {
        crate::wakeup::push(0, wasm_posix_shared::wakeup_event_wire::TYPE_WAIT_COMPLETE);
    }
}

/// Recheck retained epoll descriptions before expiring guest deadlines.
fn settle_epoll_waits(now: i64) {
    let waiters = crate::wait_park::with(|parks| parks.take_epoll_waiters(now));
    let mut host = WasmHostIO;
    for (id, pid, tid, request) in waiters {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        if table.bind_current_tid(pid, tid).is_err() {
            continue;
        }
        let result = match table.current_process_peers_and_locks() {
            Some((proc, mut peers, _)) if proc.state != crate::process::ProcessState::Stopped => {
                request.retry(proc, &mut peers, &mut host, tid)
            }
            _ => Err(Errno::EAGAIN),
        };
        table.clear_current_tid_binding();
        let value = match result {
            Ok(value) => value,
            Err(Errno::EAGAIN) => continue,
            Err(error) => -(error as i32),
        };
        crate::wait_park::with(|parks| parks.finish_epoll_waiter(id, value));
    }
}

fn release_finished_epoll_waits() {
    let finished = crate::wait_park::with(|parks| parks.take_finished_epoll());
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    for (pid, tid, token, restore_mask) in finished {
        if let Some(proc) = table.get_mut(pid) {
            let released = crate::epoll::finish_wait_token(proc, tid, token);
            if released && restore_mask {
                proc.finish_signal_mask_wait_for(tid, crate::signal::SignalMaskWaitKind::EpollPwait);
            }
        }
    }
}

/// Collect the results the kernel decided for parked tasks.
///
/// Expires every park whose deadline has passed (reading `CLOCK_MONOTONIC`
/// once, in `wait_park::now_ns`), sweeps for signals, then writes whole
/// `wait_completion_wire::RECORD_BYTES` records -- at most `max_records` and
/// as many as fit in `out_len` -- and returns how many. Records that do not
/// fit stay queued in order. Hosts call this on `TYPE_WAIT_COMPLETE` and when
/// the timer armed from [`kernel_wait_next_timeout_ns`] fires; the native
/// host calls it once per pump iteration.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_drain_wait_completions(
    out_ptr: *mut u8,
    out_len: u32,
    max_records: u32,
) -> i32 {
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    // The clock is a host call: read it only when a deadline could expire or
    // a decision owes a `rem` (`Parks::needs_clock`). An untimed park -- a
    // pipe transfer, a lock -- is decided without it.
    let now = if crate::wait_park::with(|parks| parks.needs_clock()) {
        match crate::wait_park::now_ns(&mut WasmHostIO) {
            Ok(now) => Some(now),
            Err(error) => return -(error as i32),
        }
    } else {
        None
    };
    // Account timerfds before rechecking epoll. Their expiration also raises
    // a wake record for poll/select/read, which still have host-owned waits.
    if syscalls::timerfd_fire_due(&mut WasmHostIO) {
        crate::wakeup::push_timer_expired();
    }
    settle_child_waits();
    settle_signal_waits();
    release_orphaned_ofd_locks();
    settle_retry_waits();
    settle_kgpu_waits();
    settle_memory_groups();
    if let Some(now) = now {
        settle_epoll_waits(now);
        crate::wait_park::with(|parks| {
            for (pid, tid, ns) in parks.expire(now) {
                crate::image_build_determinism::credit_task_wait(pid, tid, ns);
            }
        });
    }
    settle_parks();
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    let drained = crate::wait_park::with(|parks| {
        // Nothing decided: no record to write and no pin to release.
        if parks.pending_completions() == 0 {
            return 0;
        }
        // A `rem` is owed only by a sleep, which had a deadline, so `now` was
        // read above; read it here anyway rather than measure against 0.
        let now = match now {
            Some(now) => now,
            None if parks.needs_clock() => {
                crate::wait_park::now_ns(&mut WasmHostIO).unwrap_or(0)
            }
            None => 0,
        };
        // An interrupted sleep's `rem` is stored now, before the host can
        // publish the result the guest will read it beside.
        parks.drain(out, max_records, now, &mut |pid, addr, bytes| {
            WasmHostIO.proc_write_bytes(pid as i32, addr, bytes) == 0
        }) as i32
    });
    // Every decision above, the sweep's EINTRs included, is unpublished
    // until this returns: release the finished calls' pins first.
    release_completed_retry_bindings();
    release_finished_epoll_waits();
    drained
}

/// Nanoseconds until the earliest kernel-owned park deadline or armed
/// timerfd expiry, `0` if one has already passed (or, once, if an accounted
/// expiry's wake record is queued and undrained), or `-1` if nothing is
/// timed.
///
/// Relative on purpose: a host sleeps this long and re-enters through
/// [`kernel_drain_wait_completions`], and never computes in the kernel's clock
/// domain -- which is what lets a deterministic scheduler replace that clock
/// without touching any host. A timerfd expiry is included because it is a
/// readiness event: the drain accounts it and wakes its waiters.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_next_timeout_ns() -> i64 {
    // An expiry already accounted, whose wake record the host has not
    // drained yet, is due now: the host must re-enter to deliver it. Reported
    // once (see take_unreported_timer_expiry).
    if crate::wakeup::take_unreported_timer_expiry() {
        return 0;
    }
    let mut host = WasmHostIO;
    let timer = syscalls::timerfd_next_timeout_ns(&mut host);
    // No timed park: answer without the clock read (a host call).
    let park = if crate::wait_park::with(|parks| parks.has_deadline()) {
        let now = match crate::wait_park::now_ns(&mut host) {
            Ok(now) => now,
            Err(error) => return -(error as i64),
        };
        crate::wait_park::with(|parks| parks.next_timeout_ns(now))
    } else {
        None
    };
    match (park, timer) {
        (Some(park), Some(timer)) => park.min(timer),
        (Some(ns), None) | (None, Some(ns)) => ns,
        (None, None) => -1,
    }
}

/// What the host must do right after a syscall parked (`PARKED_ERRNO`):
/// `-2` when some park has already been decided -- a signal or cancellation
/// that was pending when the thread parked -- so the host collects
/// completions now; otherwise what [`kernel_wait_next_timeout_ns`] answers
/// (`-1` for no timed park, else nanoseconds until the earliest deadline).
///
/// WHY one call: a fresh park is almost never decided at once, and collecting
/// completions to find that out costs the host a scratch lease and a record
/// copy. This runs the same signal sweep the drain would and only reports.
/// It is optional and additive: a host facing a kernel without it collects
/// as before.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_wait_park_followup() -> i64 {
    if settle_parks() {
        return -2;
    }
    match kernel_wait_next_timeout_ns() {
        // A clock failure: let the host's ordinary collection report it.
        ns if ns < -1 => -2,
        ns => ns,
    }
}

/// Consume the coalesced PTY readiness notification. PTY queues are not pipe
/// slots; keep their notification separate from the packed pipe wake stream.
/// Additive export: older hosts retain their existing retry-timer fallback.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_take_pty_readiness_changed() -> u32 {
    u32::from(crate::wakeup::take_pty_readiness_changed())
}

// ---------------------------------------------------------------------------
// DRI / KMS
// ---------------------------------------------------------------------------

/// Count one vblank of the host's present pump, stamped with the time of the
/// call, and return the new (low 32 bits of the) sequence. Equivalent to
/// [`kernel_vblank_elapsed`]`(0)`; kept for hosts that predate it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_vblank() -> u32 {
    kernel_vblank_elapsed(0)
}

/// Count one vblank that happened `elapsed_us` microseconds before this call
/// and return the new (low 32 bits of the) sequence.
///
/// The host's vblank pump in the kernel worker calls this once per vblank:
/// a display frame (`requestAnimationFrame`) in the browser, whose age is
/// the time since the frame's timestamp, and a timer at the mode's refresh
/// where there is no display (Node, or a hidden page), whose age is 0. The
/// tick completes the CRTC's pending page flip, queues
/// `DRM_EVENT_FLIP_COMPLETE` / `DRM_EVENT_VBLANK` records, signals the
/// commit's out-fence and releases parked `DRM_IOCTL_WAIT_VBLANK` callers,
/// all stamped with the vblank's `CLOCK_MONOTONIC` time; the host learns
/// that it must retry parked callers from [`kernel_kms_take_vblank_wake`].
#[unsafe(no_mangle)]
pub extern "C" fn kernel_vblank_elapsed(elapsed_us: u32) -> u32 {
    let mut host = WasmHostIO;
    let now_us = match host.host_clock_gettime(wasm_posix_shared::clock::CLOCK_MONOTONIC) {
        Ok((sec, nsec)) => (sec as u64) * 1_000_000 + (nsec as u64) / 1000,
        Err(_) => 0,
    };
    let (tv_sec, tv_usec) = crate::dri::vblank_time_elapsed(now_us, elapsed_us);
    crate::dri::retire_vblank(&mut host, tv_sec, tv_usec) as u32
}

/// Take the coalesced "a vblank queued a DRM event or released a
/// `WAIT_VBLANK` waiter" notification: `1` when the host must retry its
/// parked callers (card0 readers and pollers, `WAIT_VBLANK` ioctls), `0`
/// otherwise. A tick that retired nothing leaves parked waits alone.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kms_take_vblank_wake() -> u32 {
    u32::from(crate::dri::take_vblank_wake())
}

// ---------------------------------------------------------------------------
// Kandelo exchange — files into and out of the machine (crate::exchange)
// ---------------------------------------------------------------------------

/// Every exchange ID crosses the boundary as a pointer and its length, which
/// must be exactly 16 bytes.
fn exchange_id_at(id_ptr: *const u8, id_len: u32) -> Result<crate::exchange::ids::ExchangeId, Errno> {
    if id_ptr.is_null() {
        return Err(Errno::EFAULT);
    }
    if id_len != 16 {
        return Err(Errno::EINVAL);
    }
    // SAFETY: the host passes 16 bytes of a scratch lease it filled.
    let bytes = unsafe { slice::from_raw_parts(id_ptr, 16) };
    bytes.try_into().map_err(|_| Errno::EFAULT)
}

fn write_exchange_id(out_ptr: *mut u8, out_len: u32, id: &crate::exchange::ids::ExchangeId) -> Result<(), Errno> {
    if out_ptr.is_null() {
        return Err(Errno::EFAULT);
    }
    if out_len != 16 {
        return Err(Errno::EINVAL);
    }
    // SAFETY: the host passes 16 writable bytes of a scratch lease.
    unsafe { slice::from_raw_parts_mut(out_ptr, 16) }.copy_from_slice(id);
    Ok(())
}

fn errno_result(result: Result<i32, Errno>) -> i32 {
    result.unwrap_or_else(|error| -(error as i32))
}

/// Start this boot's exchange state with a nonce from the host's random
/// source, so exchange IDs from different boots never validate.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_init(nonce_lo: u32, nonce_hi: u32) -> i32 {
    crate::exchange::batches::init((u64::from(nonce_hi) << 32) | u64::from(nonce_lo));
    0
}

/// Set the bytes `work/` and `outbox/` may hold (the host's quota).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_configure(limit_lo: u32, limit_hi: u32) -> i32 {
    let limit = (u64::from(limit_hi) << 32) | u64::from(limit_lo);
    errno_result(crate::tmpfs::set_byte_limit(crate::exchange::MOUNT_PATH, Some(limit)).map(|()| 0))
}

/// Whether a host output listener exists (nonzero) or not. The consumer is
/// told with an `outputs` line.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_set_listener(present: i32) -> i32 {
    crate::exchange::device::set_outputs_accepting(present != 0);
    0
}

/// 1 while a consumer holds `events`, else 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_consumer_present() -> i32 {
    i32::from(crate::exchange::device::consumer_present())
}

/// Begin staging a batch offered by `label` (`drop`, `picker`, `paste`,
/// `share`, `api`). Writes its 16-byte ID at `out_id_ptr`. Each pointer is
/// followed by its byte length, as every scratch-lease export's is.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_begin(
    label_ptr: *const u8,
    label_len: u32,
    out_id_ptr: *mut u8,
    out_id_len: u32,
    now_lo: u32,
    now_hi: u32,
) -> i32 {
    if label_ptr.is_null() && label_len != 0 {
        return -(Errno::EFAULT as i32);
    }
    // SAFETY: the host passes a range of a scratch lease it filled.
    let label = if label_len == 0 { &[][..] } else { unsafe { slice::from_raw_parts(label_ptr, label_len as usize) } };
    let now = (u64::from(now_hi) << 32) | u64::from(now_lo);
    errno_result(crate::exchange::batches::begin(label, now).and_then(|id| write_exchange_id(out_id_ptr, out_id_len, &id)).map(|()| 0))
}

/// Stage one entry record (see `exchange::wire`). Writes the entry's
/// 16-byte ID at `out_id_ptr`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_add_entry(
    record_ptr: *const u8,
    record_len: u32,
    out_id_ptr: *mut u8,
    out_id_len: u32,
    now_lo: u32,
    now_hi: u32,
) -> i32 {
    if record_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    // SAFETY: the host passes a range of a scratch lease it filled.
    let record = unsafe { slice::from_raw_parts(record_ptr, record_len as usize) };
    let now = (u64::from(now_hi) << 32) | u64::from(now_lo);
    errno_result(
        crate::exchange::wire::decode_entry(record)
            .and_then(|(batch, entry)| crate::exchange::batches::add_entry(&batch, entry, now))
            .and_then(|id| write_exchange_id(out_id_ptr, out_id_len, &id))
            .map(|()| 0),
    )
}

/// Commit a staged batch: 0 when it is visible now, 1 when it waits for a
/// consumer. `-ENXIO` when nothing could ever consume it: the exchange is
/// not mounted, or activation is on, no executable is at the agent path, and
/// no consumer holds `events`. The host wakes parked readers afterwards.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_commit(id_ptr: *const u8, id_len: u32) -> i32 {
    if !crate::exchange::is_mounted() {
        return -(Errno::ENXIO as i32);
    }
    if !crate::exchange::device::consumer_present()
        && crate::exchange::activation::mode() == crate::exchange::activation::Mode::OnDemand
    {
        match exchange_agent_available(&mut WasmHostIO) {
            Ok(true) => {},
            Ok(false) => return -(Errno::ENXIO as i32),
            Err(error) => return -(error as i32),
        }
    }
    errno_result(exchange_id_at(id_ptr, id_len).and_then(|id| crate::exchange::batches::commit(&id)).map(|committed| match committed {
        crate::exchange::batches::Committed::Now => 0,
        crate::exchange::batches::Committed::Pending => 1,
    }))
}

/// Whether an executable is at the agent path: ordinary path resolution and
/// exec permission, as root, from `/`.
fn exchange_agent_available(host: &mut WasmHostIO) -> Result<bool, Errno> {
    let init = inspection_init()?;
    Ok(crate::syscalls::inspect_namespace_stat(init, host, crate::exchange::activation::AGENT_PATH, true)
        .and_then(|stat| crate::syscalls::check_prepared_exec_stat(init, &stat))
        .is_ok())
}

/// Create the agent's process record and ask for its program: a child of init,
/// argv the agent path, stdin, stdout and stderr on `/dev/null`.
fn create_exchange_agent(host: &mut WasmHostIO) -> Result<u32, Errno> {
    use crate::exchange::activation;
    use wasm_posix_shared::flags::{O_RDONLY, O_WRONLY};
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let pid = table.create_init_child(alloc::vec![activation::AGENT_PATH.to_vec()])?;
    let opened = (|| {
        let child = table.get_mut(pid).ok_or(Errno::ESRCH)?;
        for (fd, flags) in [(0, O_RDONLY), (1, O_WRONLY), (2, O_WRONLY)] {
            if crate::syscalls::sys_open(child, host, b"/dev/null", flags, 0)? != fd {
                return Err(Errno::EIO);
            }
        }
        child.environ = crate::process::ProcessStrings::copy_from(activation::AGENT_ENVIRONMENT)?;
        let init = crate::process_table::SYNTHETIC_INIT_PID;
        table.request_spawn_program(init, pid, activation::AGENT_PATH)
    })();
    if let Err(error) = opened {
        let _ = remove_process_and_cleanup(pid);
        return Err(error);
    }
    Ok(pid)
}

/// The embedder's `exchange.activation`: 0 off, 1 on demand.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_configure_activation(mode: i32) -> i32 {
    use crate::exchange::activation::{configure, Mode};
    match mode {
        0 => configure(Mode::Off),
        1 => configure(Mode::OnDemand),
        _ => return -(Errno::EINVAL as i32),
    }
    0
}

/// Decide about activation at `now`: returns the pid of an agent process the
/// host must launch (a pending spawn child of init), or 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_activate(now_lo: u32, now_hi: u32) -> i32 {
    use crate::exchange::activation::{self, Decision};
    let now = (u64::from(now_hi) << 32) | u64::from(now_lo);
    let mut host = WasmHostIO;
    let available = match exchange_agent_available(&mut host) {
        Ok(available) => available,
        Err(error) => return -(error as i32),
    };
    let decision = activation::decide(
        now,
        available,
        crate::exchange::batches::awaiting_consumer(),
        crate::exchange::device::consumer_present(),
    );
    match decision {
        Decision::Launch => match create_exchange_agent(&mut host) {
            Ok(pid) => {
                activation::launched(pid);
                pid as i32
            }
            Err(error) => {
                activation::on_create_failed(error as u32);
                0
            }
        },
        Decision::Nothing => 0,
    }
}

/// The host could not launch agent `pid` and removed its process record.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_agent_failed(pid: u32, errno: u32) -> i32 {
    crate::exchange::activation::on_launch_failed(pid, errno);
    0
}

/// Cancel a batch at any stage.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_cancel(id_ptr: *const u8, id_len: u32) -> i32 {
    errno_result(exchange_id_at(id_ptr, id_len).and_then(|id| crate::exchange::batches::cancel(&id)).map(|()| 0))
}

/// 1 when notifications are waiting (and clears the flag), else 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_take_pending() -> i32 {
    i32::from(crate::wakeup::take_exchange_pending())
}

/// Write as many whole notification records as fit; returns the bytes
/// written, 0 when none remain.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_drain_notifications(out_ptr: *mut u8, out_len: u32) -> i32 {
    if out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    // SAFETY: the host passes a writable range of a scratch lease.
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    i32::try_from(crate::exchange::batches::drain_into(out)).unwrap_or(i32::MAX)
}

/// Read a published output's bytes at `offset`; returns the count, 0 at its
/// end, `-ENOENT` once it is gone.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_read_output(
    id_ptr: *const u8,
    id_len: u32,
    offset_lo: u32,
    offset_hi: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    if out_ptr.is_null() && out_len != 0 {
        return -(Errno::EFAULT as i32);
    }
    let offset = (u64::from(offset_hi) << 32) | u64::from(offset_lo);
    let out: &mut [u8] = if out_len == 0 {
        &mut []
    } else {
        // SAFETY: the host passes a writable range of a scratch lease.
        unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) }
    };
    errno_result(
        exchange_id_at(id_ptr, id_len)
            .and_then(|id| crate::exchange::outputs::read_output(&id, offset, out))
            .map(|count| i32::try_from(count).unwrap_or(i32::MAX)),
    )
}

/// Write host bytes into input stream `source`'s FIFO: returns how many fit
/// (possibly 0), `-ENOENT` once the source is released, `-EPIPE` after the
/// host ended it. The host wakes parked readers afterwards.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_stream_push(
    data_ptr: *const u8,
    data_len: u32,
    source_lo: u32,
    source_hi: u32,
) -> i32 {
    if data_ptr.is_null() && data_len != 0 {
        return -(Errno::EFAULT as i32);
    }
    // SAFETY: the host passes a range of a scratch lease it filled.
    let data = if data_len == 0 { &[][..] } else { unsafe { slice::from_raw_parts(data_ptr, data_len as usize) } };
    let source = (u64::from(source_hi) << 32) | u64::from(source_lo);
    errno_result(
        crate::exchange::streams::push_input(source, data).map(|count| i32::try_from(count).unwrap_or(i32::MAX)),
    )
}

/// The host stream behind input `source` ended: cleanly (`failed` 0; readers
/// see end-of-file) or with an error (readers see EIO).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_stream_end(source_lo: u32, source_hi: u32, failed: i32) -> i32 {
    let source = (u64::from(source_hi) << 32) | u64::from(source_lo);
    errno_result(crate::exchange::streams::end_input(source, failed != 0).map(|()| 0))
}

/// The host starts reading a streamed output: it becomes the FIFO's reader.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_stream_start(id_ptr: *const u8, id_len: u32) -> i32 {
    errno_result(exchange_id_at(id_ptr, id_len).and_then(|id| crate::exchange::streams::start_output(&id)).map(|()| 0))
}

/// Read a streamed output: the byte count, 0 at its end (the writers
/// closed), `-EAGAIN` while a writer may still write.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_stream_read(id_ptr: *const u8, id_len: u32, out_ptr: *mut u8, out_len: u32) -> i32 {
    if out_ptr.is_null() || out_len == 0 {
        return -(Errno::EINVAL as i32);
    }
    // SAFETY: the host passes a writable range of a scratch lease.
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    errno_result(exchange_id_at(id_ptr, id_len).and_then(|id| {
        match crate::exchange::streams::read_output(&id, out)? {
            crate::exchange::streams::OutputRead::Bytes(count) => Ok(i32::try_from(count).unwrap_or(i32::MAX)),
            crate::exchange::streams::OutputRead::End => Ok(0),
            crate::exchange::streams::OutputRead::Wait => Err(Errno::EAGAIN),
        }
    }))
}

/// Copy a streamed output's `user.kandelo.end` into `out`: its length,
/// `-ENODATA` when the writer set none, `-ERANGE` if `out` is too small.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_output_end(id_ptr: *const u8, id_len: u32, out_ptr: *mut u8, out_len: u32) -> i32 {
    if out_ptr.is_null() && out_len != 0 {
        return -(Errno::EFAULT as i32);
    }
    errno_result(exchange_id_at(id_ptr, id_len).and_then(|id| {
        let value = crate::exchange::outputs::end_state(&id)?.ok_or(Errno::ENODATA)?;
        if value.len() > out_len as usize {
            return Err(Errno::ERANGE);
        }
        // SAFETY: the host passes a writable range of a scratch lease.
        unsafe { slice::from_raw_parts_mut(out_ptr, value.len()) }.copy_from_slice(&value);
        Ok(i32::try_from(value.len()).unwrap_or(i32::MAX))
    }))
}

/// The host's lease on an output ended: remove it from `outbox/`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_exchange_release_output(id_ptr: *const u8, id_len: u32) -> i32 {
    errno_result(exchange_id_at(id_ptr, id_len).and_then(|id| crate::exchange::outputs::release_output(&id)).map(|()| 0))
}

// ---------------------------------------------------------------------------
// /dev/kandelo/clipboard — host clipboard text for the guest's agent
// ---------------------------------------------------------------------------

/// Copy `len` bytes of host clipboard text from kernel address `text_ptr` (a
/// scratch lease the host filled) into the staging buffer at byte `offset`.
/// An offer can be larger than one scratch lease, so the host stages it in
/// chunks inside one kernel entry and then calls `kernel_clipboard_offer`.
/// Offset 0 starts over. Returns 0, `-EINVAL` for an out-of-order chunk,
/// or `-EMSGSIZE` past the cap.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clipboard_stage(text_ptr: *const u8, len: u32, offset: u32) -> i32 {
    if text_ptr.is_null() && len != 0 {
        return -(Errno::EFAULT as i32);
    }
    let chunk = if len == 0 {
        &[][..]
    } else {
        // SAFETY: the host passes a range inside a kernel scratch
        // allocation it leased and filled for this call.
        unsafe { slice::from_raw_parts(text_ptr, len as usize) }
    };
    match crate::clipboard::stage(chunk, offset as usize) {
        Ok(()) => 0,
        Err(e) => -(e as i32),
    }
}

/// Offer the staged text as the new host clipboard contents. Returns the
/// offer's sequence number (> 0), or a negative errno: `-ENXIO` when no
/// agent holds the device, `-EMSGSIZE` over the cap, `-EINVAL` for text
/// that is not UTF-8. The host wakes parked readers afterwards.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clipboard_offer() -> i32 {
    match crate::clipboard::offer_staged() {
        Ok(seq) => seq as i32,
        Err(e) => -(e as i32),
    }
}

/// Changes each time the guest agent reports a new desktop selection
/// (copy-out); 0 until the first. The host samples it when a copy gesture
/// starts and polls it until it moves.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clipboard_guest_generation() -> i32 {
    crate::clipboard::guest_generation() as i32
}

/// Copy up to `out_capacity` bytes of the latest reported desktop
/// selection, from byte `offset`, to kernel address `out_ptr` (a scratch
/// lease the host reads back). Returns the bytes copied — 0 at the end —
/// or `-ENOENT` when there is no text: the agent has reported nothing, or
/// it released the device, which drops what it reported.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clipboard_guest_read(
    out_ptr: *mut u8,
    out_capacity: u32,
    offset: u32,
) -> i32 {
    if out_ptr.is_null() && out_capacity != 0 {
        return -(Errno::EFAULT as i32);
    }
    let out: &mut [u8] = if out_capacity == 0 {
        &mut []
    } else {
        // SAFETY: the host passes a range inside a kernel scratch
        // allocation it leased for this call.
        unsafe { slice::from_raw_parts_mut(out_ptr, out_capacity as usize) }
    };
    match crate::clipboard::guest_read(out, offset as usize) {
        Some(n) => n as i32,
        None => -(Errno::ENOENT as i32),
    }
}

/// The agent's answer to offer `seq`: `ACK_PENDING` (1) until it answers,
/// then 0 or a negative errno (see `wasm_posix_shared::clipboard`). The
/// host polls this on a timer only while an offer is pending.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clipboard_ack(seq: u32) -> i32 {
    crate::clipboard::ack_status(seq)
}

/// Fan one translated DOM input event out to every open OFD bound to
/// `/dev/input/event{0,1}`. Stamped with CLOCK_MONOTONIC so libinput /
/// SDL2 see a single monotonic timeline across vblank + input streams.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_input_event(
    device: u32,
    ev_type: u32,
    code: u32,
    value: i32,
) {
    let mut host = WasmHostIO;
    let (tv_sec, tv_usec) = match host.host_clock_gettime(
        wasm_posix_shared::clock::CLOCK_MONOTONIC,
    ) {
        Ok((sec, nsec)) => (sec, (nsec / 1000) as i32),
        Err(_) => (0i64, 0i32),
    };
    crate::input::dispatch::push_event(
        device as u8,
        ev_type as u16,
        code as u16,
        value,
        tv_sec,
        tv_usec,
    );
}

/// Cache the canvas pixel dimensions advertised by
/// `EVIOCGABS(ABS_X/ABS_Y)` on `/dev/input/event1`. Without this the
/// first SDL2 / libinput probe sees the 1280×720 fallback.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_set_input_canvas_dims(width: u32, height: u32) {
    crate::input::set_canvas_dims(width, height);
}

/// Number of successful page-flip commits on the given crtc.
///
/// Useful for the host-side stats UI ("how many frames has the
/// compositor produced since boot"). Today only `crtc_id == 1` is
/// tracked; any other value returns 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kms_commit_count(crtc_id: u32) -> u64 {
    crate::dri::kms_commit_count(crtc_id)
}

/// Report the display a CRTC is shown on, and answer the preferred mode the
/// connector now advertises, packed as `width << 16 | height`, or 0 for a
/// CRTC this device does not have.
///
/// The host reports facts; the kernel decides the mode
/// (`runtime_core::dri::modes::preferred_mode_size`):
/// - `width_q8`, `height_q8`: the pane's size in 1/256 pixel. Device
///   pixels for a native display; for a reference grid (`flags` bit 0),
///   CSS pixels over the image's scale. 0 x 0 (a hidden pane) changes
///   nothing and only answers the current mode.
/// - `max_width`, `max_height`: the image's declared maximum mode, or 0.
/// - `mm_width`, `mm_height`: the display's physical size in millimetres,
///   or 0 when unknown. A reference grid has none: the connector reports
///   its mode at the CSS reference density.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kms_report_display(
    crtc_id: u32,
    width_q8: u32,
    height_q8: u32,
    max_width: u32,
    max_height: u32,
    mm_width: u32,
    mm_height: u32,
    flags: u32,
) -> u32 {
    let reference = flags & 1 != 0;
    let report = crate::dri::modes::DisplayReport {
        width: width_q8,
        height: height_q8,
        maximum: (max_width != 0 && max_height != 0).then_some((max_width, max_height)),
        mm: if reference { (0, 0) } else { (mm_width, mm_height) },
        reference,
    };
    match crate::dri::kms::report_display(crtc_id, report) {
        Some((width, height)) => (width << 16) | height,
        None => 0,
    }
}

/// Whether `crtc_id` scans out a framebuffer now (lit, with a primary
/// plane): 1 or 0. A kgpu display machine's host has no presenter state
/// to tell it (Rust GPU slice 5 Task 8a), so its stats read this.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kms_crtc_scanning(crtc_id: u32) -> u32 {
    u32::from(crtc_id == crate::dri::kms::CRTC_ID && crate::dri::atomic::presented_primary().0 != 0)
}

/// Microseconds between the two most recent successful page-flip
/// commits on the given crtc. Returns 0 if fewer than two flips have
/// landed. Lets the host expose a real wasm-side frame rate without
/// having to sample its own clock.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_kms_last_frame_us(crtc_id: u32) -> u64 {
    crate::dri::kms_last_frame_us(crtc_id)
}

/// Enable notifications for one canonical absolute guest prefix. No host path
/// is resolved here: events come from the operations that own filesystem state.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_watch_fs_changes(path_ptr: *const u8, path_len: u32, enabled: i32) -> i32 {
    if path_ptr.is_null() || path_len == 0 || path_len > 4096 { return -(Errno::EINVAL as i32); }
    let path = unsafe { slice::from_raw_parts(path_ptr, path_len as usize) };
    match crate::fs_changes::watch(path, enabled != 0) {
        Ok(()) => 0,
        Err(error) => -(error as i32),
    }
}

/// Non-consuming readiness check. Hosts need not open a second ingress or
/// allocate a scratch lease when a watched filesystem has no queued changes.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fs_changes_pending() -> i32 {
    i32::from(crate::fs_changes::has_pending())
}

/// Drain complete records: kind byte (1 modify, 2 delete), u32 little-endian
/// path length, then path bytes. Overflow queues prefix refreshes, never a lie
/// that a dropped event's path did not change.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_drain_fs_changes(out_ptr: *mut u8, out_len: u32) -> i32 {
    if out_ptr.is_null() || out_len == 0 || out_len > i32::MAX as u32 { return -(Errno::EINVAL as i32); }
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, out_len as usize) };
    match crate::fs_changes::drain(out) {
        Ok(read) => read as i32,
        Err(error) => -(error as i32),
    }
}

/// The mounted KIFS format version, or zero when no KIFS image or volume is mounted.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_format_version() -> u32 {
    crate::rootfs::mounted_format_version().unwrap_or(0)
}

/// Whether the active root filesystem can certify cached stat results.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_supports_stat_lease() -> i32 {
    i32::from(crate::rootfs::is_enabled() && crate::rootfs::supports_stat_certification())
}

/// Take the certificate for the exact successful stat record request.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_rootfs_stat_lease(
    out_ptr: *mut u8,
    capacity: u32,
    pid: u32,
    tid: u32,
    syscall: u32,
) -> i32 {
    let len = capacity as usize;
    if len != wasm_posix_shared::stat_cache_wire::BYTES
        || out_ptr.is_null()
        || (out_ptr as usize).checked_add(len).is_none()
    {
        return -(Errno::EINVAL as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let Some(proc) = table.get(pid) else {
        return 0;
    };
    let output = unsafe { core::slice::from_raw_parts_mut(out_ptr, len) };
    match syscalls::stat_lease::take(proc, tid, syscall, output) {
        Ok(true) => capacity as i32,
        Ok(false) => 0,
        Err(error) => -(error as i32),
    }
}

#[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
pub mod direct;
