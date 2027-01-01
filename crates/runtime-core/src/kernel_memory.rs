//! What is left of the kernel's memory, for the files that live in it.
//!
//! WHY files must leave some: most of the kernel's own allocations cannot
//! fail, and one that does ends every program in the computer. Without a limit
//! a program that filled `/tmp` did that. Files stop earlier, and the write
//! fails with `ENOSPC` as on any full disk.

use core::sync::atomic::{AtomicU64, Ordering};
use wasm_posix_shared::{Errno, WasmStatfs};

/// Bytes that no file can have: what lies below the heap, and the live
/// allocations.
static USED: AtomicU64 = AtomicU64::new(0);

/// The part of the memory that files leave to the rest of the kernel. It is
/// as much as the I/O budget lets pipes, sockets and mappings hold.
const KEPT_PART: u64 = 8;

/// For the kernel's allocator, which holds its lock meanwhile.
pub fn count_use(added: usize, removed: usize) {
    let used = USED.load(Ordering::Relaxed);
    USED.store((used + added as u64).saturating_sub(removed as u64), Ordering::Relaxed);
}

/// The most that the kernel's memory can hold, or 0 before the computer starts.
fn limit() -> u64 {
    #[cfg(test)]
    if TEST_ROOM.with(|room| room.get()).is_some() {
        return 1 << 20;
    }
    crate::computer_start::kernel_pages() as u64 * u64::from(wasm_posix_shared::process_memory::WASM_PAGE_SIZE)
}

/// How many more bytes files may take. `None` when there is no limit.
pub(crate) fn room_for_files() -> Option<u64> {
    #[cfg(test)]
    if let Some(room) = TEST_ROOM.with(|room| room.get()) {
        return Some(room);
    }
    match limit() {
        0 => None,
        limit => Some((limit - limit / KEPT_PART).saturating_sub(USED.load(Ordering::Relaxed))),
    }
}

/// Whether files may take `bytes` more.
pub(crate) fn has_room_for(bytes: usize) -> bool {
    room_for_files().is_none_or(|room| bytes as u64 <= room)
}

/// Whether what a file has already may change, which takes `bytes` for a
/// moment. A full disk still allows that, from half of what files leave.
pub(crate) fn has_room_to_change(bytes: usize) -> bool {
    room_for_files().is_none_or(|room| bytes as u64 <= room + limit() / (2 * KEPT_PART))
}

/// Give `bytes` a capacity for a file's contents, if files may take that much.
pub(crate) fn reserve(bytes: &mut alloc::vec::Vec<u8>, capacity: usize) -> Result<(), Errno> {
    if !has_room_for(capacity.saturating_sub(bytes.capacity())) {
        return Err(Errno::ENOSPC);
    }
    bytes.try_reserve_exact(capacity - bytes.len()).map_err(|_| Errno::ENOSPC)
}

/// Do an edit that a full disk refuses, once more if there was memory that the
/// kernel can spare. A refused edit changes nothing.
pub(crate) fn with_spare_memory<R>(mut edit: impl FnMut() -> Result<R, Errno>) -> Result<R, Errno> {
    match edit() {
        // `|`: each gives up what it has.
        Err(Errno::ENOSPC) if crate::tmpfs::give_up_spare_room() | crate::rootfs::drop_unpacked() => edit(),
        result => result,
    }
}

/// The size of a filesystem that holds `stored` bytes, and what is free of it,
/// in blocks of 4096 bytes. All filesystems in memory share what is free, as
/// the volumes of an APFS container or a ZFS pool do.
pub(crate) fn blocks_for_statfs(stored: u64) -> (u64, u64) {
    // With no limit, a nominal 1 GiB.
    let Some(room) = room_for_files() else { return (262_144, 262_144) };
    let free = (room + crate::rootfs::decoded_member_bytes()) / 4096;
    (stored.div_ceil(4096) + free, free)
}

/// Report no more of `/` as free than files may still take, when its changes
/// stay in memory.
pub(crate) fn limit_free_space(statfs: &mut WasmStatfs) {
    let Some(room) = room_for_files() else { return };
    let (was_free, files) = (statfs.f_bfree, statfs.f_ffree);
    let free = was_free.min((room + crate::rootfs::decoded_member_bytes()) / u64::from(statfs.f_bsize));
    statfs.f_blocks -= was_free - free;
    (statfs.f_bfree, statfs.f_bavail) = (free, free);
    statfs.f_ffree = (u128::from(files) * u128::from(free) / u128::from(was_free.max(1))) as u64;
    statfs.f_files -= files - statfs.f_ffree;
}

#[cfg(test)]
std::thread_local! {
    static TEST_ROOM: core::cell::Cell<Option<u64>> = const { core::cell::Cell::new(None) };
}

/// Pretend that files have `room` bytes left, whatever they take.
#[cfg(test)]
pub(crate) fn with_test_room<R>(room: u64, run: impl FnOnce() -> R) -> R {
    let previous = TEST_ROOM.with(|cell| cell.replace(Some(room)));
    let result = run();
    TEST_ROOM.with(|cell| cell.set(previous));
    result
}
