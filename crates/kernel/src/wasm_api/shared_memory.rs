//! The memory that processes share: anonymous regions, files mapped
//! `MAP_SHARED` and SysV segments.
//!
//! Each process owns a separate linear memory, so shared memory is a
//! publish/refresh protocol run at syscall boundaries
//! ([`crate::memory::SharedMappingTable`]). A process's stores to a file are
//! pulled when a peer's syscall completes or the file is used through a
//! descriptor, not at every boundary of its own. The calls that map, unmap,
//! move and synchronize memory do their part in [`super::mapping_calls`]. What
//! happens to a process as a whole is here.
//!
//! Process byte transfer uses `host_proc_read_bytes` / `host_proc_write_bytes`.
//! `host_proc_compare_bytes` adds a checked read-only comparison against a
//! Rust-owned snapshot; it changes no boundary or backing-refresh obligation.

use super::*;
use crate::memory::SharedMappingTable;

fn table() -> &'static mut SharedMappingTable {
    // SAFETY: the kernel is serialized, and nothing here holds it across a
    // call that takes it again.
    unsafe { crate::memory::global_shared_mapping_table() }
}

/// The process whose memory `pid` works in (`Process::memory_pid`). Everything
/// here is kept for that one: what a `vfork` child maps is its parent's, and
/// stays when the child ends. If the parent goes first, it is the child's.
pub(super) fn memory_pid(pid: u32) -> u32 {
    // SAFETY: the kernel is serialized, and callers hold no process.
    unsafe { &*PROCESS_TABLE.0.get() }.get(pid).map_or(pid, |proc| proc.memory_pid())
}

/// Whether process `pid` has anything that this keeps.
pub(super) fn shares(pid: u32) -> bool {
    let pid = memory_pid(pid);
    let table = table();
    table.maps(pid) || table.sysv_mapping_count_for(pid) != 0
}

/// The process makes a system call. Files need nothing here: the descriptor
/// fence publishes a file's mappings before a call touches its content, and
/// completions deliver the stores of others.
pub(super) fn publish_at_entry(pid: u32) -> Result<(), Errno> {
    let pid = memory_pid(pid);
    if !shares(pid) {
        return Ok(());
    }
    let _gkl = GklGuard::acquire();
    let table = table();
    let mut io = WasmSharedMappingIo::for_table(table);
    let anonymous = table.sync_anonymous_from_process(pid, false, &mut io);
    let sysv = table.sync_sysv_from_process(pid, false, &mut io);
    if anonymous.is_ok() && sysv { Ok(()) } else { Err(Errno::EIO) }
}

/// A system call of the process is answered, and it has not gone on yet. Every
/// other mapper of its files is pulled, and what is stale in its own memory is
/// refreshed ([`SharedMappingTable::sync_file_at_completion`]).
pub(super) fn exchange_at_completion(pid: u32) -> Result<(), Errno> {
    let pid = memory_pid(pid);
    if !shares(pid) {
        return Ok(());
    }
    let _gkl = GklGuard::acquire();
    let table = table();
    let mut io = WasmSharedMappingIo::for_table(table);
    let anonymous = table.sync_anonymous_from_process(pid, false, &mut io);
    let files = anonymous.and(table.sync_file_at_completion(pid, &mut io));
    let sysv = table.sync_sysv_from_process(pid, false, &mut io);
    if files.is_ok() && sysv { Ok(()) } else { Err(Errno::EIO) }
}

/// The process's own Worker finished a call, and all it shares is anonymous.
#[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
pub(super) fn exchange_in_thread(pid: u32) -> Result<(), Errno> {
    let pid = memory_pid(pid);
    let table = table();
    if !table.maps(pid) {
        return Ok(());
    }
    let mut io = WasmSharedMappingIo::for_table(table);
    table.sync_anonymous_from_process(pid, false, &mut io)
}

/// Everything that the process stored goes to what it shares, and to its files:
/// it is about to fork, to become another program, or to be gone.
pub(super) fn publish_all(pid: u32) -> Result<(), Errno> {
    let pid = memory_pid(pid);
    if !shares(pid) {
        return Ok(());
    }
    let _gkl = GklGuard::acquire();
    let table = table();
    let mut io = WasmSharedMappingIo::for_table(table);
    let mappings = table.flush_mappings(pid, 0, u64::MAX, &mut io);
    let sysv = table.sync_sysv_from_process(pid, true, &mut io);
    mappings.and(if sysv { Ok(()) } else { Err(Errno::EIO) })
}

/// The process has become another program, whose commit gave its SysV
/// attachments up. `publish_all` came first.
pub(super) fn forget_replaced(pid: u32) {
    if !shares(pid) {
        return;
    }
    let table = table();
    let mut io = WasmSharedMappingIo::for_table(table);
    table.release_all_for_process(pid, false, &mut io);
    release_orphaned_ofd_locks();
}

/// The process has ended, or its memory is about to go. A file that refuses its
/// last stores keeps the dirty pages, as with any writeback.
pub(super) fn give_up(pid: u32) {
    // A `vfork` child and its parent can each go first. The other has it all.
    let left = unsafe { &mut *PROCESS_TABLE.0.get() }.get_mut(pid)
        .is_some_and(|proc| syscalls::give_up_shared_memory(proc, &mut WasmHostIO));
    if left || !shares(pid) {
        return;
    }
    let _ = publish_all(pid);
    let table = table();
    for (addr, _, _, _) in table.sysv_attachments_for(pid) {
        let detached = ipc_shmdt_addr(pid, addr as usize);
        // It is only gone if its host removed it.
        assert!(matches!(detached, Ok(()) | Err(Errno::ESRCH)), "releasing shared memory of {pid}: {detached:?}");
    }
    forget_replaced(pid);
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
        ipc_record_shm_mapping(pid, addr, seg_id, size)
    }

    fn detach_segment(&mut self, pid: u32, seg_id: i32) {
        let ipc = unsafe { crate::ipc::global_ipc_table() };
        let _ = ipc.shmdt(seg_id, pid);
    }

    fn detach_addr(&mut self, pid: u32, addr: u64) -> Result<(), Errno> {
        let addr = usize::try_from(addr).map_err(|_| Errno::EOVERFLOW)?;
        ipc_shmdt_addr(pid, addr)
    }
}

/// Give a forked child its parent's shared mappings, atomically: SysV
/// attachments (the kernel's attachment records and the byte mirror together),
/// anonymous regions and files (a backing reference each). The host has made
/// the child's memory, a copy of its parent's, and does not let the child run
/// yet. A `vfork` child works in its parent's memory and gets nothing.
///
/// The attachment records (`nattch`, `MemoryManager::shm_mappings`) and the byte
/// mirror must commit or roll back together; see
/// [`crate::memory::SharedMappingTable::inherit_sysv_attachments`].
pub(super) fn inherit(parent_pid: u32, child_pid: u32) -> i32 {
    if memory_pid(child_pid) != child_pid {
        return 0;
    }
    let parent_pid = memory_pid(parent_pid);
    let _gkl = GklGuard::acquire();
    let table = table();
    let mut io = WasmSharedMappingIo::for_table(table);
    shared_mapping_errno(table.inherit_sysv_attachments(
        parent_pid,
        child_pid,
        &mut WasmSysvAttachmentOps,
        &mut io,
    ))
}
