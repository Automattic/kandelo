//! Per-process CPU-time accounting.
//!
//! Kandelo cannot read a guest thread's CPU time from the engine, so it counts
//! an estimate. A thread's clock starts with its first call into the kernel,
//! which libc makes as soon as the thread runs, so what the host needs to start
//! a Worker does not count. From then on the thread is in one of three places
//! ([`At`]): in its program, which is user time; in a call that the kernel
//! Worker serves, which is system time; or waiting, which is neither. Both are
//! upper bounds on the CPU the thread used.
//!
//! A thread running the in-thread kernel (`docs/in-thread-kernel.md`) makes
//! most calls itself. Reading the clock for each would cost more than many of
//! them do, so such a call counts as user time unless it sleeps. So do the few
//! calls that the host takes part in.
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

/// Where a thread is, and since when on `CLOCK_MONOTONIC`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum At {
    Program(u64),
    Kernel(u64),
    #[default]
    Waiting,
}

/// A live thread's clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TaskClock {
    /// Up to where it is now.
    used: CpuTime,
    at: At,
}

impl TaskClock {
    /// What it has used at `now_ns`, which is read only if its clock runs.
    fn read(&self, now_ns: impl FnOnce() -> Option<u64>) -> CpuTime {
        let since = |since: u64| now_ns().map_or(0, |now| now.saturating_sub(since));
        self.used.saturating_add(match self.at {
            At::Program(start) => CpuTime::new(since(start), 0),
            At::Kernel(start) => CpuTime::new(0, since(start)),
            At::Waiting => CpuTime::default(),
        })
    }
}

/// A process's CPU time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessCpu {
    /// Threads that exited, the threads of images exec replaced and, once the
    /// process has exited, all of its threads.
    pub gone: CpuTime,
    /// Children reaped by `wait`, with the children they reaped.
    pub children: CpuTime,
    /// The live threads that have made a call, by thread ID.
    tasks: BTreeMap<u32, TaskClock>,
    /// When the process made its first call, on `CLOCK_MONOTONIC`.
    pub started_ns: Option<u64>,
}

impl ProcessCpu {
    /// Thread `tid` is somewhere else at `now_ns`. Its clock starts if it had
    /// none.
    pub fn moved(&mut self, tid: u32, at: impl FnOnce(u64) -> At, now_ns: u64) {
        self.started_ns.get_or_insert(now_ns);
        let task = self.tasks.entry(tid).or_default();
        *task = TaskClock { used: task.read(|| Some(now_ns)), at: at(now_ns) };
    }

    /// How many of its threads are not waiting.
    pub fn running(&self) -> usize {
        self.tasks.values().filter(|task| task.at != At::Waiting).count()
    }

    /// Whether each of its threads waits. One that has made no call yet does
    /// not.
    pub fn waits(&self) -> bool {
        !self.tasks.is_empty() && self.running() == 0
    }

    /// What it leaves behind when the process is removed. A process that was
    /// killed from outside may still have threads.
    pub fn at_removal(&self) -> CpuTime {
        self.tasks.values().fold(self.gone, |total, task| total.saturating_add(task.used))
    }

    pub fn has_clock(&self, tid: u32) -> bool {
        self.tasks.contains_key(&tid)
    }

    #[cfg(test)]
    pub(crate) fn set_used(&mut self, tid: u32, user_ns: u64, system_ns: u64) {
        self.tasks.insert(tid, TaskClock { used: CpuTime::new(user_ns, system_ns), at: At::Waiting });
    }
}

/// Thread `tid` of `proc` is somewhere else now. Not for one that is gone,
/// whose time the process has.
pub fn thread_moved(proc: &mut Process, host: &mut dyn HostIO, tid: u32, at: impl FnOnce(u64) -> At) {
    if matches!(proc.state, ProcessState::Exited | ProcessState::Limbo) || !live_tids(proc).any(|live| live == tid) {
        return;
    }
    if let Some(now) = now_ns(host) {
        proc.cpu.moved(tid, at, now);
    }
}

/// The clock that CPU time is measured on. No reading of it is in the
/// replication log: the time a program computes is its host's.
pub(crate) fn now_ns(host: &mut dyn HostIO) -> Option<u64> {
    host.host_monotonic_ns().ok().map(|ns| ns.max(0) as u64)
}

/// The live thread `tid`'s CPU time. One that has made no call yet has used
/// none.
pub fn thread_cpu(proc: &Process, host: &mut dyn HostIO, tid: u32) -> CpuTime {
    if crate::image_build_determinism::is_enabled() {
        return CpuTime::default();
    }
    proc.cpu.tasks.get(&tid).map_or(CpuTime::default(), |task| task.read(|| now_ns(host)))
}

/// The process's live thread IDs: the main thread, then the others.
fn live_tids(proc: &Process) -> impl Iterator<Item = u32> + '_ {
    core::iter::once(proc.pid).chain(proc.threads.iter().map(|thread| thread.tid))
}

/// The process's own CPU time: its live threads' and its gone threads'.
pub fn process_cpu(proc: &Process, host: &mut dyn HostIO) -> CpuTime {
    if matches!(proc.state, ProcessState::Exited | ProcessState::Limbo) {
        return proc.cpu.gone;
    }
    live_tids(proc).fold(proc.cpu.gone, |total, tid| total.saturating_add(thread_cpu(proc, host, tid)))
}

/// [`process_cpu`] at a moment that was read before.
pub fn process_cpu_at(proc: &Process, now_ns: u64) -> CpuTime {
    if matches!(proc.state, ProcessState::Exited | ProcessState::Limbo) || crate::image_build_determinism::is_enabled() {
        return proc.cpu.gone;
    }
    proc.cpu.tasks.values().fold(proc.cpu.gone, |total, task| total.saturating_add(task.read(|| Some(now_ns))))
}

/// Fold thread `tid`'s time into the process before the thread goes away.
pub fn fold_thread(proc: &mut Process, host: &mut dyn HostIO, tid: u32) {
    let time = thread_cpu(proc, host, tid);
    proc.cpu.gone = proc.cpu.gone.saturating_add(time);
    proc.cpu.tasks.remove(&tid);
}

/// Fold every live thread's time into the process: at exec, whose new image
/// starts its threads' clocks afresh, and at exit.
pub fn fold_all_threads(proc: &mut Process, host: &mut dyn HostIO) {
    let total = live_tids(proc).fold(CpuTime::default(), |total, tid| total.saturating_add(thread_cpu(proc, host, tid)));
    proc.cpu.gone = proc.cpu.gone.saturating_add(total);
    proc.cpu.tasks.clear();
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
    fn a_clock_starts_with_the_first_call_and_stops_while_its_thread_waits() {
        let mut cpu = ProcessCpu::default();
        let used = |cpu: &ProcessCpu, now| cpu.tasks[&5].read(|| Some(now));
        // A first call through the kernel Worker, 1000 ns after the start.
        cpu.moved(5, At::Kernel, 1_000);
        assert_eq!(used(&cpu, 1_030), CpuTime::new(0, 30));
        cpu.moved(5, At::Program, 1_050);
        assert_eq!(used(&cpu, 3_050), CpuTime::new(2_000, 50));
        // It sleeps in a call of its own, and goes on.
        cpu.moved(5, |_| At::Waiting, 4_050);
        assert_eq!(cpu.tasks[&5].read(|| panic!("its clock stands")), CpuTime::new(3_000, 50));
        cpu.moved(5, At::Program, 9_000);
        cpu.moved(5, At::Kernel, 9_100);
        // A call that waits, and is answered later.
        cpu.moved(5, |_| At::Waiting, 9_120);
        cpu.moved(5, At::Program, 20_000);
        assert_eq!(used(&cpu, 20_001), CpuTime::new(3_101, 70));
        assert!(cpu.has_clock(5) && !cpu.has_clock(6));
    }

    #[test]
    fn a_thread_that_is_gone_starts_no_clock() {
        let mut proc = Process::new(1);
        let mut host = crate::process::test_host::NoopHost;
        thread_moved(&mut proc, &mut host, 2, At::Program);
        proc.state = ProcessState::Exited;
        thread_moved(&mut proc, &mut host, 1, At::Program);
        assert!(!proc.cpu.has_clock(1) && !proc.cpu.has_clock(2));
    }

    #[test]
    fn sums_saturate() {
        let big = CpuTime::new(u64::MAX - 1, 5);
        assert_eq!(big.saturating_add(CpuTime::new(9, 1)), CpuTime::new(u64::MAX, 6));
    }
}
