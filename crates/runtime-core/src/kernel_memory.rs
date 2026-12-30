//! What is left of the kernel's memory, for the files that live in it.
//!
//! WHY files must leave some: most of the kernel's own allocations cannot
//! fail, and one that does ends every program in the machine. Without a limit
//! a program that filled `/tmp` did that. Files stop earlier, and the write
//! fails with `ENOSPC` as on any full disk.

use core::sync::atomic::{AtomicU64, Ordering};

/// The memory's maximum size, or 0 when the host set none.
static LIMIT: AtomicU64 = AtomicU64::new(0);
/// Bytes that no file can have: what lies below the heap, and the live
/// allocations.
static USED: AtomicU64 = AtomicU64::new(0);

/// The part of the memory that files leave to the rest of the kernel. It is
/// as much as the I/O budget lets pipes, sockets and mappings hold.
const KEPT_PART: u64 = 8;

pub(crate) fn set_limit(bytes: u64) {
    LIMIT.store(bytes, Ordering::Relaxed);
}

/// For the kernel's allocator, which holds its lock meanwhile.
pub fn count_use(added: usize, removed: usize) {
    let used = USED.load(Ordering::Relaxed);
    USED.store((used + added as u64).saturating_sub(removed as u64), Ordering::Relaxed);
}

/// How many more bytes files may take. `None` when there is no limit.
pub(crate) fn room_for_files() -> Option<u64> {
    #[cfg(test)]
    if let Some(room) = TEST_ROOM.with(|room| room.get()) {
        return Some(room);
    }
    match LIMIT.load(Ordering::Relaxed) {
        0 => None,
        limit => Some((limit - limit / KEPT_PART).saturating_sub(USED.load(Ordering::Relaxed))),
    }
}

/// Whether files may take `bytes` more.
pub(crate) fn has_room_for(bytes: usize) -> bool {
    room_for_files().is_none_or(|room| bytes as u64 <= room)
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
