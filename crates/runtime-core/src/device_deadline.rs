//! Deadlines of the kernel's devices, which share the host's one kernel timer
//! with parked calls and timerfds (`kernel_wait_next_timeout_ns`).

use crate::wait_queue::MonotonicNs;

/// The earliest one, or `None` while no device waits for time to pass.
pub fn next() -> Option<MonotonicNs> {
    crate::clipboard::next_deadline().into_iter().chain(crate::audio::next_deadline()).min()
}

pub fn expire(now: MonotonicNs) {
    crate::clipboard::expire(now);
    crate::audio::play_silently(now);
}
