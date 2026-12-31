//! Timers that send a process a signal: `alarm`, `setitimer(ITIMER_REAL)` and
//! `timer_create`. And one that sets two flags in a program's memory instead, for
//! a program that computes and so could take no signal ([`set_interrupt`]).
//!
//! A process keeps its own timers. This module keeps when each running one
//! expires, in order, so that the kernel can name the earliest
//! ([`next_timeout_ns`], part of `kernel_wait_next_timeout_ns`) and act when
//! it is due ([`expire`], part of `kernel_drain_wait_completions`).
//!
//! A process that ends takes its timers with it. What is still listed for it
//! here is dropped when it comes up: an entry counts only while its process
//! runs and holds the same deadline.

use alloc::collections::BTreeSet;
use core::cell::UnsafeCell;

use wasm_posix_shared::clock::{CLOCK_BOOTTIME, CLOCK_MONOTONIC, CLOCK_REALTIME};
use wasm_posix_shared::Errno;

use crate::lock::AdvisoryLockManager;
use crate::process::{HostIO, Process, ProcessState, SIGEV_NONE, SIGEV_THREAD_ID};
use crate::process_table::ProcessTable;

const SECOND: i64 = 1_000_000_000;

/// The clock a deadline is on. Only an absolute `CLOCK_REALTIME` timer follows
/// changes of that clock; a relative one counts time as it passes.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Clock {
    Monotonic,
    Realtime,
}

impl Clock {
    fn now(self, host: &mut dyn HostIO) -> Result<i64, Errno> {
        let (seconds, nanoseconds) = host.host_clock_gettime(match self {
            Clock::Monotonic => CLOCK_MONOTONIC,
            Clock::Realtime => CLOCK_REALTIME,
        })?;
        Ok(seconds.saturating_mul(SECOND).saturating_add(nanoseconds))
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Deadline {
    clock: Clock,
    at: i64,
}

/// Which of a process's timers.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Timer {
    /// `alarm` and `ITIMER_REAL`, which are one timer.
    Real,
    /// A `timer_create` timer's slot.
    Posix(u32),
    /// [`Interrupt`].
    Interrupt,
}

/// The timer with which a program interrupts itself, and the two flags that it
/// sets. An interpreter looks at the second between its instructions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Interrupt {
    schedule: Schedule,
    flags: [u64; 2],
}

impl Interrupt {
    /// Where the timer writes, if it runs.
    pub fn targets(&self) -> impl Iterator<Item = u64> + '_ {
        self.flags.iter().copied().filter(|_| self.schedule.next.is_some())
    }
}

/// When a timer expires next, and how often after that.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Schedule {
    next: Option<Deadline>,
    interval_ns: i64,
}

impl Schedule {
    /// What `getitimer` and `timer_gettime` report: the interval, and the time
    /// left, which is zero only for a timer that is not running.
    pub fn remaining(&self, host: &mut dyn HostIO) -> Result<(i64, i64), Errno> {
        let Some(next) = self.next else {
            return Ok((self.interval_ns, 0));
        };
        let left = next.at.saturating_sub(next.clock.now(host)?);
        let left = match (left > 0, self.interval_ns) {
            (true, _) => left,
            // Due, and about to be sent; or a `SIGEV_NONE` timer, which nobody
            // is told about and so nothing moves on.
            (false, 0) => return Ok((0, 0)),
            (false, interval) => interval - left.unsigned_abs().wrapping_rem(interval as u64) as i64,
        };
        Ok((self.interval_ns, left))
    }

    /// Move past `now`; returns how many expirations beyond the first that
    /// took.
    fn advance(&mut self, now: i64) -> u64 {
        let Some(next) = &mut self.next else { return 0 };
        if self.interval_ns == 0 {
            self.next = None;
            return 0;
        }
        let missed = now.saturating_sub(next.at).max(0) / self.interval_ns;
        next.at = next.at.saturating_add((missed + 1).saturating_mul(self.interval_ns));
        missed as u64
    }
}

/// `seconds` and `nanoseconds` as one count, or `EINVAL` for a value that is
/// not a time. One that is too long to count is as long as can be.
pub fn duration_ns(seconds: i64, nanoseconds: i64) -> Result<i64, Errno> {
    if seconds < 0 || !(0..SECOND).contains(&nanoseconds) {
        return Err(Errno::EINVAL);
    }
    Ok(seconds.saturating_mul(SECOND).saturating_add(nanoseconds))
}

struct Running(UnsafeCell<BTreeSet<(Deadline, u32, Timer)>>);
// SAFETY: every access holds the kernel lock, as for the other machine-wide
// kernel state.
unsafe impl Sync for Running {}

#[cfg(not(test))]
fn with_running<R>(f: impl FnOnce(&mut BTreeSet<(Deadline, u32, Timer)>) -> R) -> R {
    static RUNNING: Running = Running(UnsafeCell::new(BTreeSet::new()));
    // SAFETY: see `Running`; no caller re-enters from `f`.
    f(unsafe { &mut *RUNNING.0.get() })
}

#[cfg(test)]
fn with_running<R>(f: impl FnOnce(&mut BTreeSet<(Deadline, u32, Timer)>) -> R) -> R {
    std::thread_local! {
        static RUNNING: Running = const { Running(UnsafeCell::new(BTreeSet::new())) };
    }
    RUNNING.with(|running| f(unsafe { &mut *running.0.get() }))
}

fn schedule_of(process: &mut Process, timer: Timer) -> Option<&mut Schedule> {
    match timer {
        Timer::Real => Some(&mut process.real_timer),
        Timer::Posix(id) => Some(&mut process.posix_timers.get_mut(id as usize)?.as_mut()?.schedule),
        Timer::Interrupt => Some(&mut process.interrupt.schedule),
    }
}

/// Set the bytes at `flags` in the memory of `process` to 1 in `seconds`, once.
/// The time replaces the one from before; none that is over 0 only stops that.
/// The program's successor (`exec`) and a child (`fork`) do not have it.
pub fn set_interrupt(process: &mut Process, host: &mut dyn HostIO, flags: [u64; 2], seconds: f64) -> Result<(), Errno> {
    let valid = flags.iter().all(|&flag| {
        host.proc_validate_range(process.pid as i32, flag, 1, wasm_posix_shared::ProcessMemoryAccess::Write) == 0
    });
    process.interrupt.flags = flags;
    // Too long a time saturates, and one that is no number is 0.
    let value = if valid { (seconds * SECOND as f64) as i64 } else { 0 };
    set(process, host, Timer::Interrupt, value.max(0), None, 0)?;
    if valid { Ok(()) } else { Err(Errno::EFAULT) }
}

/// Start `timer` again with a first expiration in `value` ns, or at `value` on
/// `absolute`'s clock, and then every `interval_ns`. A `value` of zero stops it.
pub fn set(
    process: &mut Process,
    host: &mut dyn HostIO,
    timer: Timer,
    value: i64,
    absolute: Option<Clock>,
    interval_ns: i64,
) -> Result<(), Errno> {
    let next = match absolute {
        _ if value == 0 => None,
        Some(clock) => Some(Deadline { clock, at: value }),
        None => {
            let clock = Clock::Monotonic;
            Some(Deadline { clock, at: clock.now(host)?.saturating_add(value) })
        }
    };
    let interval_ns = if next.is_some() { interval_ns } else { 0 };
    let silent = matches!(timer, Timer::Posix(id) if process
        .posix_timers.get(id as usize).and_then(Option::as_ref)
        .is_some_and(|timer| timer.sigev_notify == SIGEV_NONE));
    let pid = process.pid;
    let schedule = schedule_of(process, timer).ok_or(Errno::EINVAL)?;
    let old = core::mem::replace(schedule, Schedule { next, interval_ns });
    // The host has one timer, for the earliest deadline. It only has to hear of
    // one that is earlier still.
    let mut hears = next.is_some() && !silent;
    with_running(|running| {
        let earliest = running.iter().map(|(deadline, ..)| deadline).find(|deadline| Some(deadline.clock) == next.map(|next| next.clock));
        hears &= earliest.is_none_or(|earliest| Some(*earliest) > next);
        if let Some(old) = old.next {
            running.remove(&(old, pid, timer));
        }
        if let Some(next) = next.filter(|_| !silent) {
            running.insert((next, pid, timer));
        }
    });
    if hears {
        crate::wakeup::push_timer_deadline_changed();
    }
    Ok(())
}

/// The first timer still running on `clock`.
fn first(table: &mut ProcessTable, clock: Clock) -> Option<(Deadline, u32, Timer)> {
    let start = (Deadline { clock, at: i64::MIN }, 0, Timer::Real);
    loop {
        let entry = with_running(|running| {
            running.range(start..).next().copied().filter(|entry| entry.0.clock == clock)
        })?;
        let (deadline, pid, timer) = entry;
        let holds = table.get_mut(pid).is_some_and(|process| {
            !matches!(process.state, ProcessState::Exited | ProcessState::Limbo)
                && schedule_of(process, timer).is_some_and(|schedule| schedule.next == Some(deadline))
        });
        if holds {
            return Some(entry);
        }
        with_running(|running| running.remove(&entry));
    }
}

/// Nanoseconds until the next timer expires, zero if one is due. A clock the
/// host cannot read keeps only its own timers from expiring.
pub fn next_timeout_ns(table: &mut ProcessTable, host: &mut dyn HostIO) -> Option<i64> {
    [Clock::Monotonic, Clock::Realtime]
        .into_iter()
        .filter_map(|clock| {
            let (deadline, ..) = first(table, clock)?;
            Some(deadline.at.saturating_sub(clock.now(host).ok()?).max(0))
        })
        .min()
}

/// Send the signal of every timer that is due.
pub fn expire(table: &mut ProcessTable, host: &mut dyn HostIO) {
    let mut sent = false;
    for clock in [Clock::Monotonic, Clock::Realtime] {
        let mut now = None;
        while let Some(entry) = first(table, clock) {
            let (deadline, pid, timer) = entry;
            let now = match now {
                Some(now) => now,
                None => match clock.now(host) {
                    Ok(read) => *now.insert(read),
                    Err(_) => break,
                },
            };
            if deadline.at > now {
                break;
            }
            let Some((process, locks)) = table.process_and_advisory_locks(pid) else { break };
            let Some(schedule) = schedule_of(process, timer) else { break };
            let missed = schedule.advance(now);
            let next = schedule.next;
            with_running(|running| {
                running.remove(&entry);
                if let Some(next) = next {
                    running.insert((next, pid, timer));
                }
            });
            send(process, locks, host, timer, missed);
            sent = true;
        }
    }
    if sent {
        crate::wakeup::push_signal_queued();
    }
}

fn send(
    process: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    timer: Timer,
    missed: u64,
) {
    let target = match timer {
        Timer::Real => {
            let signal = wasm_posix_shared::signal::SIGALRM;
            let (pid, uid) = (process.pid, process.real_uid());
            process.raise_signal_with_metadata(signal, 0, 0, pid, uid);
            process.pick_thread_for_shared_signal(signal)
        }
        Timer::Posix(id) => queue_posix(process, id, missed),
        Timer::Interrupt => {
            let [why, interrupt] = process.interrupt.flags;
            // The program sees the second only after the first. Both can be
            // written: `set_interrupt` made sure, and `fork` shares neither
            // page (`Process::words_the_kernel_writes`).
            for flag in [why, interrupt] {
                host.proc_write_bytes(process.pid as i32, flag, &[1]);
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            }
            None
        }
    };
    // Its default action does not wait for the process to make a call.
    if let Some(tid) = target {
        let _ = crate::signal::deliver_pending_signals_for_tid_with_locks(process, locks, host, tid);
    }
}

/// Queue a `timer_create` timer's signal, or count an overrun if the last one
/// has not been accepted. Returns the thread to interrupt.
fn queue_posix(process: &mut Process, id: u32, missed: u64) -> Option<u32> {
    let slot = id as usize;
    let missed = i32::try_from(missed).unwrap_or(i32::MAX);
    let timer = process.posix_timers.get_mut(slot)?.as_mut()?;
    let (notify, tid, signal, value) =
        (timer.sigev_notify, timer.sigev_tid, timer.sigev_signo, timer.sigev_value_bits);
    if notify == SIGEV_NONE
        || crate::signal::should_discard_pending(signal, &process.signals.get_handler(signal))
    {
        return None;
    }
    if timer.notification_pending {
        timer.overrun_current = timer.overrun_current.saturating_add(missed).saturating_add(1);
        return None;
    }
    timer.notification_pending = true;
    timer.overrun_current = missed;
    if notify != SIGEV_THREAD_ID {
        process.raise_process_timer(signal, value, id);
        return process.pick_thread_for_shared_signal(signal);
    }
    if process.raise_timer_for_thread(tid, signal, value, id) {
        return Some(tid);
    }
    // Its thread is gone.
    process.posix_timers.get_mut(slot)?.as_mut()?.notification_pending = false;
    None
}

/// `timer_settime`. Returns what `timer_gettime` said until now.
pub fn set_posix(
    process: &mut Process,
    host: &mut dyn HostIO,
    id: i32,
    absolute: bool,
    value_ns: i64,
    interval_ns: i64,
) -> Result<(i64, i64), Errno> {
    let old = remaining_posix(process, host, id)?;
    let clock_id = posix(process, id)?.1.clock_id;
    let mut value_ns = value_ns;
    if absolute && clock_id == CLOCK_BOOTTIME && value_ns != 0 {
        value_ns = value_ns.saturating_add(crate::kmsg::booted_at(host).ok_or(Errno::EIO)? as i64);
    }
    let absolute = absolute.then_some(if clock_id == CLOCK_REALTIME { Clock::Realtime } else { Clock::Monotonic });
    set(process, host, Timer::Posix(id as u32), value_ns, absolute, interval_ns)?;
    Ok(old)
}

/// `timer_gettime`: the interval and the time left.
pub fn remaining_posix(process: &Process, host: &mut dyn HostIO, id: i32) -> Result<(i64, i64), Errno> {
    posix(process, id)?.1.schedule.remaining(host)
}

pub fn delete_posix(process: &mut Process, host: &mut dyn HostIO, id: i32) -> Result<(), Errno> {
    let (slot, _) = posix(process, id)?;
    set(process, host, Timer::Posix(slot as u32), 0, None, 0)?;
    process.remove_posix_timer_notification(slot as u32);
    process.posix_timers[slot] = None;
    Ok(())
}

fn posix(process: &Process, id: i32) -> Result<(usize, &crate::process::PosixTimerState), Errno> {
    let slot = usize::try_from(id).map_err(|_| Errno::EINVAL)?;
    let timer = process.posix_timers.get(slot).and_then(Option::as_ref);
    Ok((slot, timer.ok_or(Errno::EINVAL)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{PosixTimerState, ThreadInfo};
    use crate::signal::SignalHandler;
    use crate::syscalls::{sys_alarm, sys_getitimer, sys_setitimer};
    use crate::test_fixtures::ClockHost;
    use wasm_posix_shared::signal::{SIGALRM, SIGUSR1};

    const MS: i64 = 1_000_000;

    fn machine() -> (ProcessTable, u32, ClockHost) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        for signal in [SIGALRM, SIGUSR1] {
            let process = table.get_mut(pid).unwrap();
            process.signals.set_handler(signal, SignalHandler::Handler(1)).unwrap();
        }
        (table, pid, ClockHost::at(100, 0))
    }

    fn at(host: &mut ClockHost, ns: i64) {
        host.monotonic = Ok((100 + ns / SECOND, ns % SECOND));
    }

    fn timer(process: &mut Process, clock_id: u32, notify: u32, tid: u32) -> i32 {
        process.alloc_posix_timer(PosixTimerState {
            clock_id,
            sigev_signo: SIGUSR1,
            sigev_value_bits: 7,
            sigev_notify: notify,
            sigev_tid: tid,
            schedule: Default::default(),
            notification_pending: false,
            overrun_current: 0,
            overrun_last: 0,
        }).unwrap() as i32
    }

    #[test]
    fn fork_hears_which_words_the_kernel_writes_unasked() {
        let mut host = crate::process::test_host::GuestMemoryHost::new(0x100, 0x100);
        let mut process = Process::new(7);
        let words = |process: &Process| process.words_the_kernel_writes().unwrap().to_vec();
        assert!(words(&process).is_empty());
        process.add_thread(crate::process::ThreadInfo::new(8, 0x180, 0, 0));
        process.add_thread(crate::process::ThreadInfo::new(9, 0, 0, 0));
        set_interrupt(&mut process, &mut host, [0x110, 0x120], 1.0).unwrap();
        assert_eq!(words(&process), [0x180, 0x110, 0x120]);
        set_interrupt(&mut process, &mut host, [0x110, 0x120], 0.0).unwrap();
        assert_eq!(words(&process), [0x180], "a timer that does not run writes nothing");
    }

    #[test]
    fn alarm_rings_once_and_reports_the_rest_of_the_last_one() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        assert_eq!(sys_alarm(process, &mut host, 10), Ok(0));
        at(&mut host, 3 * SECOND + 1);
        assert_eq!(sys_alarm(process, &mut host, 5), Ok(7));
        assert_eq!(next_timeout_ns(&mut table, &mut host), Some(5 * SECOND));
        at(&mut host, 8 * SECOND);
        expire(&mut table, &mut host);
        assert!(!table.get_mut(pid).unwrap().signals.is_pending(SIGALRM));
        at(&mut host, 8 * SECOND + 1);
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert!(process.signals.is_pending(SIGALRM));
        assert_eq!(sys_alarm(process, &mut host, 0), Ok(0));
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);
    }

    #[test]
    fn an_interval_timer_repeats_and_is_exact_below_a_second() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        assert_eq!(sys_setitimer(process, &mut host, 0, 0, 20_000, 0, 5_000), Ok((0, 0, 0, 0)));
        assert_eq!(sys_getitimer(process, &mut host, 0), Ok((0, 20_000, 0, 5_000)));
        for due in [5, 25, 45] {
            at(&mut host, due * MS - 1);
            assert_eq!(next_timeout_ns(&mut table, &mut host), Some(1));
            at(&mut host, due * MS);
            assert_eq!(next_timeout_ns(&mut table, &mut host), Some(0));
            expire(&mut table, &mut host);
            let signals = &mut table.get_mut(pid).unwrap().signals;
            assert!(signals.is_pending(SIGALRM));
            signals.consume_one(SIGALRM);
        }
        // Stopping it also forgets the interval.
        let process = table.get_mut(pid).unwrap();
        sys_setitimer(process, &mut host, 0, 1, 0, 0, 0).unwrap();
        assert_eq!(sys_getitimer(process, &mut host, 0), Ok((0, 0, 0, 0)));
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);
    }

    #[test]
    fn other_interval_timers_do_nothing_and_bad_times_are_refused() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        assert_eq!(sys_setitimer(process, &mut host, 1, 1, 0, 1, 0), Ok((0, 0, 0, 0)));
        assert_eq!(sys_getitimer(process, &mut host, 1), Ok((0, 0, 0, 0)));
        assert_eq!(sys_getitimer(process, &mut host, 3), Err(Errno::EINVAL));
        for (seconds, microseconds) in [(-1, 0), (0, -1), (0, 1_000_000)] {
            assert_eq!(sys_setitimer(process, &mut host, 0, 0, 0, seconds, microseconds), Err(Errno::EINVAL));
        }
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);
    }

    #[test]
    fn expirations_nobody_accepted_are_overruns() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        let id = timer(process, CLOCK_MONOTONIC, 0, 0);
        assert_eq!(set_posix(process, &mut host, id, false, 10 * MS, 10 * MS), Ok((0, 0)));
        assert_eq!(remaining_posix(process, &mut host, id), Ok((10 * MS, 10 * MS)));
        // Three have passed when the host comes back.
        at(&mut host, 35 * MS);
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert_eq!(remaining_posix(process, &mut host, id), Ok((10 * MS, 5 * MS)));
        assert_eq!(process.posix_timers[0].as_ref().unwrap().overrun_current, 2);
        // Two more before the program looks.
        at(&mut host, 50 * MS);
        expire(&mut table, &mut host);
        assert_eq!(table.get_mut(pid).unwrap().accept_posix_timer_notification(id as u32), Some(4));
    }

    #[test]
    fn an_absolute_real_time_timer_follows_that_clock() {
        let (mut table, pid, mut host) = machine();
        host.realtime = Some(Ok((5_000, 0)));
        let process = table.get_mut(pid).unwrap();
        let absolute = timer(process, CLOCK_REALTIME, 0, 0);
        let relative = timer(process, CLOCK_REALTIME, 0, 0);
        set_posix(process, &mut host, absolute, true, 5_010 * SECOND, 0).unwrap();
        set_posix(process, &mut host, relative, false, 60 * SECOND, 0).unwrap();
        assert_eq!(next_timeout_ns(&mut table, &mut host), Some(10 * SECOND));
        host.realtime = Some(Ok((5_010, 0)));
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert!(process.posix_timers[absolute as usize].as_ref().unwrap().notification_pending);
        assert!(!process.posix_timers[relative as usize].as_ref().unwrap().notification_pending);
        assert_eq!(next_timeout_ns(&mut table, &mut host), Some(60 * SECOND));
    }

    #[test]
    fn a_timer_for_one_thread_reaches_that_thread_only_while_it_lives() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        process.add_thread(ThreadInfo::new(pid + 50, 0, 0, 0));
        let main = timer(process, CLOCK_MONOTONIC, SIGEV_THREAD_ID, pid);
        let other = timer(process, CLOCK_MONOTONIC, SIGEV_THREAD_ID, pid + 50);
        set_posix(process, &mut host, main, false, MS, 0).unwrap();
        set_posix(process, &mut host, other, false, 2 * MS, 2 * MS).unwrap();
        at(&mut host, MS);
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert!(process.main_thread_signals.is_pending(SIGUSR1));
        assert!(!process.get_thread(pid + 50).unwrap().signals.is_pending(SIGUSR1));
        at(&mut host, 2 * MS);
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert!(process.get_thread(pid + 50).unwrap().signals.is_pending(SIGUSR1));
        process.accept_posix_timer_notification(other as u32);
        process.remove_thread(pid + 50);
        at(&mut host, 4 * MS);
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert!(!process.posix_timers[other as usize].as_ref().unwrap().notification_pending);
    }

    #[test]
    fn the_host_hears_only_of_a_deadline_before_all_others() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        let mut hears = |value: i64| {
            crate::wakeup::take_host_work();
            set(process, &mut host, Timer::Real, value, None, 0).unwrap();
            crate::wakeup::host_work() != 0
        };
        assert!(hears(5_000));
        assert!(!hears(6_000), "it wakes at the old time, and asks again");
        assert!(!hears(7_000) && hears(1_000));
        // Without any, the host may sleep for ever.
        assert!(!hears(0) && hears(9_000) && !hears(0));
    }

    #[test]
    fn a_silent_timer_runs_without_waking_anyone() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        let id = timer(process, CLOCK_MONOTONIC, SIGEV_NONE, 0);
        set_posix(process, &mut host, id, false, 10 * MS, 10 * MS).unwrap();
        at(&mut host, 23 * MS);
        assert_eq!(remaining_posix(process, &mut host, id), Ok((10 * MS, 7 * MS)));
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);
    }

    #[test]
    fn a_timer_ends_with_its_owner() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        let id = timer(process, CLOCK_MONOTONIC, 0, 0);
        set_posix(process, &mut host, id, false, 10 * MS, 0).unwrap();
        delete_posix(process, &mut host, id).unwrap();
        assert_eq!(delete_posix(process, &mut host, id), Err(Errno::EINVAL));
        assert_eq!(set_posix(process, &mut host, -1, false, 1, 0), Err(Errno::EINVAL));
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);
        sys_alarm(table.get_mut(pid).unwrap(), &mut host, 1).unwrap();
        assert_eq!(next_timeout_ns(&mut table, &mut host), Some(SECOND));
        table.get_mut(pid).unwrap().state = ProcessState::Exited;
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);
    }

    #[test]
    fn an_alarm_nobody_catches_ends_the_process() {
        let (mut table, pid, mut host) = machine();
        let process = table.get_mut(pid).unwrap();
        process.signals.set_handler(SIGALRM, SignalHandler::Default).unwrap();
        sys_alarm(process, &mut host, 1).unwrap();
        at(&mut host, SECOND);
        expire(&mut table, &mut host);
        let process = table.get_mut(pid).unwrap();
        assert_eq!((process.state, process.exit_signal), (ProcessState::Exited, SIGALRM));
    }

    #[test]
    fn a_program_interrupts_itself_once_by_two_flags() {
        let (mut table, pid, mut host) = machine();
        host.memory = alloc::vec![0; 4];
        let set = |table: &mut ProcessTable, host: &mut ClockHost, seconds| {
            set_interrupt(table.get_mut(pid).unwrap(), host, [1, 3], seconds)
        };
        set(&mut table, &mut host, 5.0).unwrap();
        set(&mut table, &mut host, 0.5).unwrap();
        assert_eq!(next_timeout_ns(&mut table, &mut host), Some(SECOND / 2), "the last time counts");
        expire(&mut table, &mut host);
        assert_eq!(host.memory, [0; 4]);
        at(&mut host, SECOND);
        expire(&mut table, &mut host);
        assert_eq!(host.memory, [0, 1, 0, 1]);
        assert_eq!(next_timeout_ns(&mut table, &mut host), None);

        for none in [0.0, -1.0, f64::NAN] {
            set(&mut table, &mut host, 1.0).unwrap();
            set(&mut table, &mut host, none).unwrap();
            assert_eq!(next_timeout_ns(&mut table, &mut host), None, "{none}");
        }
        set(&mut table, &mut host, f64::INFINITY).unwrap();
        assert!(next_timeout_ns(&mut table, &mut host) > Some(SECOND), "as long as can be");
        let outside = set_interrupt(table.get_mut(pid).unwrap(), &mut host, [1, 4], 1.0);
        assert_eq!(outside, Err(Errno::EFAULT));
        assert_eq!(next_timeout_ns(&mut table, &mut host), None, "nor does the old one go on");
    }
}
