//! Deadlines of the kernel's devices, which share the host's one kernel timer
//! with parked calls, timerfds and process timers (`kernel_wait_next_timeout_ns`).

use crate::process::HostIO;
use crate::process_table::ProcessTable;
use crate::wait_queue::MonotonicNs;

/// The earliest one, or `None` while no device waits for time to pass.
pub fn next(table: &mut ProcessTable) -> Option<MonotonicNs> {
    let gpu = table.kgpu_deadline().map(|ns| MonotonicNs::try_from(ns).unwrap_or(MonotonicNs::MAX));
    [crate::clipboard::next_deadline(), crate::audio::next_deadline(), gpu, crate::session::next_deadline()].into_iter().flatten().min()
}

pub fn expire(table: &mut ProcessTable, host: &mut dyn HostIO, now: MonotonicNs) {
    crate::clipboard::expire(now);
    crate::audio::play_silently(now);
    crate::session::expire(host, now);
    table.kgpu_expire(host, u64::try_from(now).unwrap_or(0));
}
