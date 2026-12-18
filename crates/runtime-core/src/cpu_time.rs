//! Per-process CPU-time accounting.
//!
//! Kandelo cannot read a guest thread's CPU time from the host engine, so it
//! counts an estimate. The host measures each live thread
//! ([`HostIO::task_cpu_time`]): user time runs from one syscall's completion
//! to the thread's next syscall, system time is the time the kernel spends
//! serving the thread's syscalls, and time parked in a blocking syscall
//! counts as neither. Both are upper bounds on the CPU the thread used.
//!
//! A thread running the in-thread kernel (`docs/in-thread-kernel.md`) makes
//! direct calls between channel requests, which the host sees as user time.
//! The kernel subtracts the time such a thread spent asleep in a direct call
//! ([`ProcessCpu::begin_direct_sleep`], [`ProcessCpu::end_direct_sleep`]), so
//! a blocked direct read or futex wait counts as neither, like a parked
//! channel call. The kernel work a direct call does stays in user time.
//!
//! The kernel owns the totals. A thread's time is folded into its process's
//! [`ProcessCpu::gone`] when the thread exits, when exec discards the old
//! image's threads, and when the process exits. A parent that reaps a child
//! with `wait` adds the child's own and reaped children's time to
//! [`ProcessCpu::children`], as Linux does.
//!
//! An image-build kernel (`image_build_determinism`) reads every CPU time
//! as zero, so build output cannot depend on timing.

use alloc::collections::BTreeMap;

use crate::process::{HostIO, Process, ProcessState};
use wasm_posix_shared::{Errno, KernelRusage};

/// CPU time in nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTime {
    pub user_ns: u64,
    pub system_ns: u64,
}

impl CpuTime {
    pub const fn new(user_ns: u64, system_ns: u64) -> Self {
        Self { user_ns, system_ns }
    }

    pub fn saturating_add(self, other: CpuTime) -> CpuTime {
        CpuTime {
            user_ns: self.user_ns.saturating_add(other.user_ns),
            system_ns: self.system_ns.saturating_add(other.system_ns),
        }
    }

    pub fn total_ns(self) -> u64 {
        self.user_ns.saturating_add(self.system_ns)
    }

    /// A resource-usage record carrying this time. Kandelo maintains only the
    /// user and system times; every other field reads 0.
    pub fn to_rusage(self) -> KernelRusage {
        let (user_sec, user_usec) = sec_usec(self.user_ns);
        let (system_sec, system_usec) = sec_usec(self.system_ns);
        KernelRusage {
            ru_utime_sec: user_sec,
            ru_utime_usec: user_usec,
            ru_stime_sec: system_sec,
            ru_stime_usec: system_usec,
            ..KernelRusage::default()
        }
    }

    /// The time this resource-usage record carries.
    pub fn from_rusage(rusage: &KernelRusage) -> CpuTime {
        CpuTime {
            user_ns: ns(rusage.ru_utime_sec, rusage.ru_utime_usec),
            system_ns: ns(rusage.ru_stime_sec, rusage.ru_stime_usec),
        }
    }
}

fn sec_usec(ns: u64) -> (i64, i64) {
    ((ns / 1_000_000_000) as i64, ((ns % 1_000_000_000) / 1_000) as i64)
}

fn ns(sec: i64, usec: i64) -> u64 {
    (sec.max(0) as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add((usec.max(0) as u64).saturating_mul(1_000))
}

/// A process's CPU time that no live thread carries any more, and the time
/// its live threads spent asleep in direct calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessCpu {
    /// Threads that exited, the threads of images exec replaced and, once the
    /// process has exited, all of its threads.
    pub gone: CpuTime,
    /// Children reaped by `wait`, with the children they reaped.
    pub children: CpuTime,
    /// Live threads' time asleep in direct calls, by thread ID.
    direct_sleep: BTreeMap<u32, DirectSleep>,
}

/// One thread's time asleep in direct calls since its channel's CPU count
/// began (its image's start).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DirectSleep {
    total_ns: u64,
    /// The `CLOCK_MONOTONIC` time the current sleep began.
    since_ns: Option<u64>,
}

impl ProcessCpu {
    /// Thread `tid` goes to sleep in a direct call at `now_ns`.
    pub fn begin_direct_sleep(&mut self, tid: u32, now_ns: u64) {
        self.direct_sleep.entry(tid).or_default().since_ns = Some(now_ns);
    }

    /// Thread `tid` woke from its direct-call sleep at `now_ns`.
    pub fn end_direct_sleep(&mut self, tid: u32, now_ns: u64) {
        if let Some(sleep) = self.direct_sleep.get_mut(&tid) {
            if let Some(since) = sleep.since_ns.take() {
                sleep.total_ns = sleep.total_ns.saturating_add(now_ns.saturating_sub(since));
            }
        }
    }

    /// Thread `tid`'s time asleep in direct calls, with a sleep in progress
    /// counted up to `now_ns` (read only when one is).
    fn direct_sleep_ns(&self, tid: u32, now_ns: impl FnOnce() -> Option<u64>) -> u64 {
        let Some(sleep) = self.direct_sleep.get(&tid) else { return 0 };
        let current = match sleep.since_ns {
            Some(since) => now_ns().map_or(0, |now| now.saturating_sub(since)),
            None => 0,
        };
        sleep.total_ns.saturating_add(current)
    }
}

/// The live thread `tid`'s CPU time: the host's estimate, less the time it
/// spent asleep in direct calls. A thread the host has no channel for yet
/// has used none.
pub fn thread_cpu(proc: &Process, host: &mut dyn HostIO, tid: u32) -> Result<CpuTime, Errno> {
    if crate::image_build_determinism::is_enabled() {
        return Ok(CpuTime::default());
    }
    let (user_ns, system_ns) = match host.task_cpu_time(proc.pid, tid) {
        Ok(time) => time,
        Err(Errno::ESRCH) => return Ok(CpuTime::default()),
        Err(error) => return Err(error),
    };
    let asleep = proc.cpu.direct_sleep_ns(tid, || {
        crate::wait_park::now_ns(host).ok().map(|ns| ns.max(0) as u64)
    });
    Ok(CpuTime::new(user_ns.saturating_sub(asleep), system_ns))
}

/// The process's live thread IDs: the main thread, then the others.
fn live_tids(proc: &Process) -> impl Iterator<Item = u32> + '_ {
    core::iter::once(proc.pid).chain(proc.threads.iter().map(|thread| thread.tid))
}

/// The process's own CPU time: its live threads' and its gone threads'.
pub fn process_cpu(proc: &Process, host: &mut dyn HostIO) -> Result<CpuTime, Errno> {
    let mut total = proc.cpu.gone;
    if matches!(proc.state, ProcessState::Exited | ProcessState::Limbo) {
        return Ok(total);
    }
    for tid in live_tids(proc) {
        total = total.saturating_add(thread_cpu(proc, host, tid)?);
    }
    Ok(total)
}

/// Fold thread `tid`'s time into the process before the thread goes away.
/// Exit cannot fail, so a host that cannot answer contributes nothing.
pub fn fold_thread(proc: &mut Process, host: &mut dyn HostIO, tid: u32) {
    let time = thread_cpu(proc, host, tid).unwrap_or_default();
    proc.cpu.gone = proc.cpu.gone.saturating_add(time);
    proc.cpu.direct_sleep.remove(&tid);
}

/// Fold every live thread's time into the process: at exec, whose new image
/// starts its threads' counts afresh, and at exit.
pub fn fold_all_threads(proc: &mut Process, host: &mut dyn HostIO) {
    let mut total = CpuTime::default();
    for tid in live_tids(proc) {
        total = total.saturating_add(thread_cpu(proc, host, tid).unwrap_or_default());
    }
    proc.cpu.gone = proc.cpu.gone.saturating_add(total);
    proc.cpu.direct_sleep.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rusage_round_trips_at_microsecond_resolution() {
        let time = CpuTime::new(3_000_456_789, 1_999_999);
        let rusage = time.to_rusage();
        assert_eq!((rusage.ru_utime_sec, rusage.ru_utime_usec), (3, 456));
        assert_eq!((rusage.ru_stime_sec, rusage.ru_stime_usec), (0, 1_999));
        assert_eq!(rusage.ru_maxrss, 0);
        assert_eq!(CpuTime::from_rusage(&rusage), CpuTime::new(3_000_456_000, 1_999_000));
    }

    #[test]
    fn direct_sleeps_add_up_per_thread() {
        let mut cpu = ProcessCpu::default();
        cpu.begin_direct_sleep(5, 1_000);
        cpu.end_direct_sleep(5, 4_000);
        cpu.begin_direct_sleep(5, 10_000);
        // A sleep in progress counts up to now, read only then.
        assert_eq!(cpu.direct_sleep_ns(5, || Some(12_500)), 5_500);
        cpu.end_direct_sleep(5, 11_000);
        assert_eq!(cpu.direct_sleep_ns(5, || panic!("no sleep in progress")), 4_000);
        assert_eq!(cpu.direct_sleep_ns(6, || panic!("never slept")), 0);
        // A wake without a recorded start changes nothing.
        cpu.end_direct_sleep(6, 20_000);
        assert_eq!(cpu.direct_sleep_ns(6, || None), 0);
    }

    #[test]
    fn sums_saturate() {
        let big = CpuTime::new(u64::MAX - 1, 5);
        assert_eq!(big.saturating_add(CpuTime::new(9, 1)), CpuTime::new(u64::MAX, 6));
    }
}
