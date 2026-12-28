//! A host's way to the place of a program in a memory group
//! (`runtime_core::group_place`).

use super::*;
use runtime_core::group_place::Gone;
use runtime_core::memory_group::StorageReply;
use wasm_posix_shared::group_place::{LAYOUT_OFFSET, RESERVED_BYTES};
use wasm_posix_shared::group_storage::REPLY_BYTES;

/// Reserve a place in `group` for the exec target `target` of process `pid`,
/// or for the program the host attached to it if `target` is 0. The arguments
/// after it are what a program gets at most, as for
/// `kernel_exec_target_layout`.
///
/// Writes the record of `shared::group_place`. `-EINTR` when the group's pages
/// are just being handed out: ask again.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_place_reserve(
    pid: u32, target: u32, group: u32, maximum_pages: u32, thread_slots: u32, out_ptr: *mut u8, out_len: u32,
) -> i32 {
    if out_ptr.is_null() || out_len as usize != RESERVED_BYTES {
        return -(Errno::EFAULT as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match table.reserve_group_place(pid, target, group, maximum_pages, thread_slots, &mut WasmHostIO) {
        Ok(place) => {
            let out = unsafe { slice::from_raw_parts_mut(out_ptr, RESERVED_BYTES) };
            out[..8].copy_from_slice(&place.generation.to_le_bytes());
            out[8..LAYOUT_OFFSET].copy_from_slice(&place.resource.to_le_bytes());
            for (word, bytes) in place.layout().iter().zip(out[LAYOUT_OFFSET..].chunks_exact_mut(8)) {
                bytes.copy_from_slice(&word.to_le_bytes());
            }
            0
        }
        Err(error) => -(error as i32),
    }
}

/// The Worker of the program that `pid` runs is about to be made. Writes what
/// it has to know of its place, as `kernel_memory_group_storage_action` does. No
/// Worker of the program before may be left.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_place_open(pid: u32, out_ptr: *mut u8, out_len: u32) -> i32 {
    if out_ptr.is_null() || out_len as usize != REPLY_BYTES {
        return -(Errno::EFAULT as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let out = unsafe { slice::from_raw_parts_mut(out_ptr, REPLY_BYTES) };
    table
        .open_group_place(pid, &mut WasmHostIO)
        .and_then(|descriptor| StorageReply { descriptor: Some(descriptor), value: 0, wait: None }.encode(out))
        .map_or_else(|error| -(error as i32), |()| 0)
}

/// Tell every Worker of program `generation` of `pid` to leave. `-EINTR`
/// when one could not be told yet: ask again.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_place_stop(pid: u32, generation: u64) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.stop_group_place(pid, generation, &mut WasmHostIO).map_or_else(|error| -(error as i32), |()| 0)
}

/// Give back the place of program `generation` of `pid`. `surely` says that
/// none of its Workers is left. Otherwise nobody can use its pages again.
/// Returns whether the group got them. `-EINTR` when something still refers
/// to them: ask again.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_place_release(pid: u32, generation: u64, surely: u32) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    group_calls::end_those_of(pid, generation);
    let gone = if surely != 0 { Gone::Surely } else { Gone::Perhaps };
    table.release_group_place(pid, generation, gone, &mut WasmHostIO).map_or_else(|error| -(error as i32), i32::from)
}
