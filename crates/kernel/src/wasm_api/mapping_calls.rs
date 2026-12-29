//! `mmap`, `munmap`, `mremap`, `mprotect` and `msync`, with the steps that
//! keep a shared mapping equal to its file and to the other processes that
//! have it (`runtime_core::memory::SharedMappingTable`).
//!
//! The table asks for the memory of processes, which borrows the process
//! table, so nothing here holds a process while the table works.

use super::*;
use crate::memory::SharedMappingTable;
use wasm_posix_shared::flags::{O_ACCMODE, O_RDWR, O_WRONLY};
use wasm_posix_shared::mmap::{MAP_ANONYMOUS, MAP_FIXED, MAP_SHARED, PROT_WRITE};

const MREMAP_MAYMOVE: u32 = 1;
const MREMAP_FIXED: u32 = 2;

fn with_table<T>(work: impl FnOnce(&mut SharedMappingTable, &mut WasmSharedMappingIo) -> T) -> T {
    let _gkl = GklGuard::acquire();
    let table = unsafe { crate::memory::global_shared_mapping_table() };
    let mut io = WasmSharedMappingIo::for_table(table);
    work(table, &mut io)
}

fn caller() -> u32 {
    crate::process_table::current_pid()
}

/// The process whose memory the caller works in, which the table knows.
fn mapper() -> u32 {
    shared_memory::memory_pid(caller())
}

/// `len` in whole pages, or `None` where the call itself refuses the range.
fn pages(addr: usize, len: usize) -> Option<u64> {
    let end = len.checked_add(0xFFFF)? & !0xFFFF;
    (addr & 0xFFFF == 0 && end != 0).then_some(end as u64)
}

/// Write what the caller stored to the shared mappings in a range to their
/// files, while its memory and the mappings are still there.
fn publish(addr: usize, len: u64) -> Result<(), Errno> {
    with_table(|table, io| {
        if !table.maps(mapper()) {
            return Ok(());
        }
        table.flush_mappings(mapper(), addr as u64, len, io)
    })
}

/// The shared mappings in a range that the caller no longer has mapped.
fn forget(addr: usize, len: u64) {
    with_table(|table, io| table.cleanup_mappings(mapper(), addr as u64, len, io))
        .expect("the call that removed the range staged this");
}

fn deliver_signals() {
    let (_gkl, proc, advisory_locks) = unsafe { get_process_and_advisory_locks() };
    deliver_pending_signals_with_locks(proc, advisory_locks, &mut WasmHostIO);
}

/// The file that a shared mapping of `fd` maps: its handle, its key, and
/// whether the mapping may ever be written to. `None` for what is no file.
fn shared_file(fd: i32, writable: bool) -> Result<Option<(i64, alloc::string::String, bool)>, Errno> {
    use runtime_core::kernel_file_mapping;
    let (kernel_handle, host_handle, access) = {
        let processes = unsafe { &*PROCESS_TABLE.0.get() };
        let process = processes.get(caller()).ok_or(Errno::ESRCH)?;
        let entry = process.fd_table.get(fd)?;
        let description = process.ofd_table.get(entry.ofd_ref.0).ok_or(Errno::EBADF)?;
        if description.is_path_only() {
            return Err(Errno::EBADF);
        }
        let (file_type, handle) = (description.file_type, description.host_handle);
        (
            kernel_file_mapping::mapping_handle_for(file_type, handle),
            (file_type == FileType::Regular && handle >= 0).then_some(handle),
            description.status_flags() & O_ACCMODE,
        )
    };
    let Some(handle) = kernel_handle.or(host_handle) else { return Ok(None) };
    if access == O_WRONLY || (writable && access != O_RDWR) {
        return Err(Errno::EACCES);
    }
    let key = if kernel_handle.is_some() {
        kernel_file_mapping::identity_key(handle)
    } else {
        let stat = runtime_core::hostdir::fstat(&mut WasmHostIO, handle)?;
        if stat.st_mode & wasm_posix_shared::mode::S_IFMT != wasm_posix_shared::mode::S_IFREG {
            return Err(Errno::ENODEV);
        }
        crate::memory::file_identity_key(stat.st_dev, stat.st_ino)
    };
    Ok(Some((handle, key.ok_or(Errno::ENOTSUP)?, access == O_RDWR)))
}

pub(super) fn mmap(args: &[i64; 6], scratch_region: ChannelScratchRegion) -> Result<usize, Errno> {
    unsafe { validate_channel_scratch_arguments(46, args, scratch_region, current_caller_pointer_width()?) }?;
    let offset = checked_mmap_byte_offset(channel_scalar::i64_argument(46, args, 5))?;
    let addr = checked_channel_process_address(46, args, 0)?;
    let len = checked_channel_memory_length(46, args, 1)?;
    let (prot, flags, fd) = (args[2] as u32, args[3] as u32, args[4] as i32);
    let writable = prot & PROT_WRITE != 0;
    let shared = flags & MAP_SHARED != 0;
    let replaced = if flags & MAP_FIXED != 0 && addr != 0 { pages(addr, len) } else { None };
    if let Some(replaced) = replaced {
        publish(addr, replaced)?;
    }
    let file = if shared && flags & MAP_ANONYMOUS == 0 { shared_file(fd, writable)? } else { None };
    if let Some((handle, key, write_allowed)) = &file {
        with_table(|table, io| {
            table.prepare_file_mapping(mapper(), fd, key, *handle, offset as u64, len, writable, *write_allowed, io)
        })?;
    }
    let mapped = {
        let (_gkl, proc) = unsafe { get_process() };
        syscalls::sys_mmap(proc, &mut WasmHostIO, addr, len, prot, flags, fd, offset)
    };
    let mapped = mapped.and_then(|at| {
        if let Some(replaced) = replaced {
            forget(at, replaced);
        }
        if !shared {
            return Ok(at);
        }
        with_table(|table, io| {
            if file.is_some() {
                table.commit_file_mapping(mapper(), at as u64, io)
            } else if flags & MAP_ANONYMOUS != 0 {
                table.track_anonymous_mapping(mapper(), at as u64, len, writable, io)
            } else {
                Ok(())
            }
        })
        .map(|()| at)
        .inspect_err(|_| {
            let (_gkl, proc) = unsafe { get_process() };
            syscalls::sys_munmap(proc, &mut WasmHostIO, at, len).expect("the mapping was made just now");
        })
    });
    if mapped.is_err() && file.is_some() {
        with_table(|table, io| table.cancel_file_mapping(io));
    }
    deliver_signals();
    mapped
}

pub(super) fn munmap(addr: usize, len: usize) -> i32 {
    let range = pages(addr, len);
    let result = range.map_or(Ok(()), |range| publish(addr, range)).and_then(|()| {
        let (_gkl, proc) = unsafe { get_process() };
        syscalls::sys_munmap(proc, &mut WasmHostIO, addr, len)
    });
    if let (Ok(()), Some(range)) = (result, range) {
        forget(addr, range);
    }
    deliver_signals();
    shared_mapping_errno(result)
}

pub(super) fn mremap(args: &[i64; 6], scratch_region: ChannelScratchRegion) -> Result<usize, Errno> {
    unsafe { validate_channel_scratch_arguments(126, args, scratch_region, current_caller_pointer_width()?) }?;
    let old_addr = checked_channel_process_address(126, args, 0)?;
    // No mapping is that long.
    let old_len = channel_process_size(126, args, 1)?.ok_or(Errno::EFAULT)?;
    let new_len = checked_channel_memory_length(126, args, 2)?;
    let flags = args[3] as u32;
    // MREMAP_FIXED's destination is the fifth argument. The host validated
    // and canonicalized it to the caller's pointer width; without the flag
    // the slot carries no meaning and is ignored, as on Linux.
    let new_addr = if flags & MREMAP_FIXED != 0 {
        let bits = u32::from(current_caller_pointer_width()?) * 8;
        let raw = checked_channel_pointer_bits(args[4], bits)?;
        usize::try_from(raw).map_err(|_| Errno::EINVAL)?
    } else {
        0
    };
    let replaced =
        if flags & (MREMAP_FIXED | MREMAP_MAYMOVE) == MREMAP_FIXED | MREMAP_MAYMOVE { pages(new_addr, new_len) } else { None };
    if let Some(replaced) = replaced {
        publish(new_addr, replaced)?;
    }
    with_table(|table, io| table.prepare_remap_mapping(mapper(), old_addr as u64, new_len, io))?;
    let moved = {
        let (_gkl, proc) = unsafe { get_process() };
        syscalls::sys_mremap(proc, &mut WasmHostIO, old_addr, old_len, new_len, flags, new_addr)
    };
    let moved = match moved {
        Ok(at) => {
            if let Some(replaced) = replaced {
                forget(at, replaced);
            }
            with_table(|table, io| table.remap_mapping(mapper(), old_addr as u64, at as u64, new_len, io)).map(|()| at)
        }
        Err(error) => {
            with_table(|table, _| table.cancel_remap_mapping());
            Err(error)
        }
    };
    deliver_signals();
    moved
}

pub(super) fn mprotect(addr: usize, len: usize, prot: u32) -> i32 {
    let range = (prot & PROT_WRITE != 0).then(|| len.saturating_add(0xFFFF) as u64 & !0xFFFF);
    if let Some(range) = range {
        // A mapping may become writable if its descriptor was opened so.
        if let Err(error) = with_table(|table, io| table.prepare_file_mappings_for_write(mapper(), addr as u64, range, io)) {
            return -(error as i32);
        }
    }
    let result = {
        let (_gkl, proc) = unsafe { get_process() };
        let result = syscalls::sys_mprotect(proc, addr, len, prot);
        // WHY here: a request that removes read or write access succeeds without
        // effect (Wasm memory has no page protection). libc refuses it with
        // ENOTSUP unless the program declared the mprotect fiction, so a success
        // here is that fiction (or a raw syscall) in use; the log says so, once
        // per process image.
        const READ_WRITE: u32 = 0x1 | 0x2;
        if result.is_ok() && prot & READ_WRITE != READ_WRITE && proc.memory.take_first_unenforced_protection() {
            crate::kmsg::klog_protection_not_enforced(&mut WasmHostIO, proc.pid, addr, len, prot);
        }
        result
    };
    if let (Ok(()), Some(range)) = (result, range) {
        with_table(|table, _| table.update_mapping_protection(mapper(), addr as u64, range, true));
    }
    deliver_signals();
    shared_mapping_errno(result)
}

/// `msync` answers a write to the file that failed since these mappings last
/// heard of one, once, as Linux does.
pub(super) fn msync(addr: usize, len: usize, flags: u32) -> i32 {
    const MS_SYNC: u32 = 4;
    let result = publish(addr, len as u64).and_then(|()| {
        if flags & MS_SYNC != 0 && crate::rootfs::is_enabled() { crate::rootfs::sync_persistence() } else { Ok(()) }
    });
    shared_mapping_errno(result)
}
