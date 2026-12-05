//! Bounded work per kernel entry for syscalls whose cost grows with data size.
//!
//! # Why this exists
//!
//! The JavaScript hosts run every process's syscalls, and the audio relay, on
//! one kernel Worker. A syscall that computes for 150 ms delays every other
//! process for 150 ms: measured on the browser host, the first `read` of a
//! large image file verified the whole file's SHA-256 in one call, and each
//! such call starved an audio stream playing at the same time.
//!
//! A bounded operation keeps its progress in kernel state, stops once it has
//! spent its budget, and fails with `EAGAIN` after recording a yield request.
//! The host takes the request ([`take_request`], exported to the host as
//! `kernel_take_syscall_yield_request`) and re-runs the same syscall on its
//! next turn, after other work queued on the Worker. The guest sees one call
//! that takes longer; it never sees the `EAGAIN`.
//!
//! A budget exists only inside [`bounded`]. Kernel work outside a syscall
//! scope (exec, mapping faults, host reads of the root filesystem) runs to
//! completion, so callers without a retry path never see a yield.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use wasm_posix_shared::Errno;

const UNBOUNDED: u64 = u64::MAX;

static REMAINING: AtomicU64 = AtomicU64::new(UNBOUNDED);
static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Run `operation` with `budget` units of bounded work. A nested scope keeps
/// the outer scope's remaining budget, so one syscall has one budget.
pub fn bounded<T>(budget: u64, operation: impl FnOnce() -> T) -> T {
    let outer = REMAINING.load(Ordering::Relaxed);
    if outer != UNBOUNDED {
        return operation();
    }
    REQUESTED.store(false, Ordering::Relaxed);
    REMAINING.store(budget, Ordering::Relaxed);
    let result = operation();
    REMAINING.store(UNBOUNDED, Ordering::Relaxed);
    result
}

/// Record `units` of completed work. Returns true when a bounded scope has
/// now used its budget, so the caller should save its progress and yield.
/// Outside a bounded scope this always returns false.
pub fn spend(units: u64) -> bool {
    let remaining = REMAINING.load(Ordering::Relaxed);
    if remaining == UNBOUNDED {
        return false;
    }
    let left = remaining.saturating_sub(units);
    REMAINING.store(left, Ordering::Relaxed);
    left == 0
}

/// Record that the current syscall stopped after bounded work, and return the
/// `EAGAIN` it fails with.
pub fn request() -> Errno {
    REQUESTED.store(true, Ordering::Relaxed);
    Errno::EAGAIN
}

/// Whether the last bounded syscall yielded. Clears the request.
pub fn take_request() -> bool {
    REQUESTED.swap(false, Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    REMAINING.store(UNBOUNDED, Ordering::Relaxed);
    REQUESTED.store(false, Ordering::Relaxed);
}
