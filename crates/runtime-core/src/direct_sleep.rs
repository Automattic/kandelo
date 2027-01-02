//! nanosleep and clock_nanosleep in the in-thread kernel
//! (docs/in-thread-kernel.md).
//!
//! A sleep on the channel parks in `wait_park`: the kernel Worker owns the
//! deadline and decides what ends the sleep, because the sleeping thread runs
//! no kernel code. A thread in a direct syscall can run it, so it keeps the
//! sleep to itself. It waits on its own wake word for the time left and, each
//! time it wakes, takes the kernel lock and asks [`DirectSleep::step`] what to
//! do. The answers are the ones the park gives.
//!
//! # Why it does not park
//!
//! A direct futex wait claims a park because other threads end it. Only the
//! sleeper's own clock, a signal or a lifecycle change ends a sleep, and all
//! of them reach the thread through its wake word (`sleepq`). A park would add
//! only costs: the kernel Worker's timer, which cannot fire in less than a
//! millisecond on some engines, would have to cover the deadline, and every
//! pipe write in the computer would wake that Worker while anyone slept.
//!
//! The sleeper decides signals for its own thread alone. It must not run
//! `wait_park`'s sweep: that sweep covers every process, and consumes the mark
//! the kernel Worker's `rt_sigtimedwait` pass needs to see first.
use crate::process::ProcessState;
use crate::process_table::ProcessTable;
use crate::syscalls::SleepRequest;
use crate::wait_park::{targeted_signal, Remainder};
use crate::wait_queue::MonotonicNs;

/// One thread's sleep.
#[derive(Clone, Copy, Debug)]
pub struct DirectSleep {
    deadline: MonotonicNs,
    remainder: Option<u64>,
}

/// What a sleeper does next.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SleepStep {
    /// Sleep for at most `timeout_ns`, then ask again.
    Wait { timeout_ns: i64 },
    /// The process is stopped: sleep until a wakeup, whatever the deadline.
    /// `newly` when this step applied the stop, which the parent must hear of.
    Stopped { newly: bool },
    /// The deadline passed: success.
    Done,
    /// A signal ends the sleep: `EINTR`, with [`DirectSleep::remainder_at`]
    /// stored. Never restarted, whatever `SA_RESTART` says.
    Interrupted,
    /// The thread no longer exists.
    Gone,
}

impl DirectSleep {
    pub fn new(request: &SleepRequest) -> Self {
        Self { deadline: request.deadline, remainder: request.remainder }
    }

    /// Decide the sleep of thread `tid` of `pid` at time `now`, applying a
    /// default-action stop directed at it.
    ///
    /// A stop does not end the sleep. The deadline keeps running through it,
    /// and a sleep whose deadline passed meanwhile ends when the process
    /// continues. An ignored signal does nothing. A deadline that has passed
    /// wins over a signal, which is then delivered as the call returns.
    pub fn step(&self, table: &mut ProcessTable, pid: u32, tid: u32, now: MonotonicNs) -> SleepStep {
        let Some(proc) = table.get_mut(pid).filter(|proc| proc.is_live_explicit_tid(tid)) else {
            return SleepStep::Gone;
        };
        let signal = targeted_signal(proc, tid);
        let newly = signal.is_some_and(|signum| crate::signal::deliver_default_stop(proc, tid, signum));
        if proc.state == ProcessState::Stopped {
            return SleepStep::Stopped { newly };
        }
        if self.deadline <= now {
            return SleepStep::Done;
        }
        if signal.is_some() {
            return SleepStep::Interrupted;
        }
        SleepStep::Wait { timeout_ns: self.deadline - now }
    }

    /// The `rem` write an interruption at `now` owes: its guest address and
    /// `struct timespec` bytes.
    pub fn remainder_at(&self, now: MonotonicNs) -> Option<(u64, [u8; 16])> {
        let addr = self.remainder?;
        Some((addr, Remainder { addr, deadline: self.deadline }.timespec_at(now)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel_sync::WakeWord;
    use crate::process::ThreadInfo;
    use crate::signal::SignalHandler;
    use crate::sleepq::{self, WaitChannel};
    use wasm_posix_shared::signal::{SIGCHLD, SIGCONT, SIGTERM, SIGTSTP, SIGUSR1};

    const WORKER: u32 = 99;
    const SLEEP: DirectSleep = DirectSleep { deadline: 1_000, remainder: Some(0x40) };

    fn sleeping_process() -> (ProcessTable, u32) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().expect("process");
        table.get_mut(pid).unwrap().add_thread(ThreadInfo::new(WORKER, 0, 0, 0));
        (table, pid)
    }

    fn set_handler(table: &mut ProcessTable, pid: u32, signum: u32, handler: SignalHandler) {
        table
            .get_mut(pid)
            .unwrap()
            .signals
            .set_handler(signum, handler)
            .unwrap();
    }

    #[test]
    fn a_sleep_waits_for_the_time_left_then_succeeds() {
        let (mut table, pid) = sleeping_process();
        assert_eq!(SLEEP.step(&mut table, pid, pid, 0), SleepStep::Wait { timeout_ns: 1_000 });
        assert_eq!(SLEEP.step(&mut table, pid, pid, 999), SleepStep::Wait { timeout_ns: 1 });
        assert_eq!(SLEEP.step(&mut table, pid, pid, 1_000), SleepStep::Done);
        assert_eq!(SLEEP.step(&mut table, pid, 12_345, 0), SleepStep::Gone, "no such thread");
        assert_eq!(SLEEP.step(&mut table, 54_321, 54_321, 0), SleepStep::Gone, "no such process");
    }

    #[test]
    fn a_caught_or_fatal_signal_ends_the_sleep_of_the_thread_it_targets() {
        for (signum, caught) in [(SIGUSR1, true), (SIGTERM, false)] {
            let (mut table, pid) = sleeping_process();
            if caught {
                set_handler(&mut table, pid, signum, SignalHandler::Handler(7));
            }
            assert!(table.get_mut(pid).unwrap().raise_for_thread(WORKER, signum));
            assert_eq!(SLEEP.step(&mut table, pid, WORKER, 250), SleepStep::Interrupted);
            assert_eq!(SLEEP.step(&mut table, pid, pid, 250), SleepStep::Wait { timeout_ns: 750 });
            assert_eq!(SLEEP.step(&mut table, pid, WORKER, 1_000), SleepStep::Done, "the deadline wins");
        }
        let (address, bytes) = SLEEP.remainder_at(250).unwrap();
        assert_eq!((address, bytes[0], u16::from_le_bytes([bytes[8], bytes[9]])), (0x40, 0, 750));
        assert!(DirectSleep { remainder: None, ..SLEEP }.remainder_at(250).is_none());
    }

    #[test]
    fn an_ignored_or_blocked_signal_does_not_end_the_sleep() {
        let (mut table, pid) = sleeping_process();
        table.get_mut(pid).unwrap().raise_signal(SIGCHLD);
        set_handler(&mut table, pid, SIGUSR1, SignalHandler::Handler(7));
        let proc = table.get_mut(pid).unwrap();
        proc.set_blocked_for(pid, crate::signal::sig_bit(SIGUSR1));
        proc.set_blocked_for(WORKER, crate::signal::sig_bit(SIGUSR1));
        proc.raise_signal(SIGUSR1);
        assert_eq!(SLEEP.step(&mut table, pid, pid, 0), SleepStep::Wait { timeout_ns: 1_000 });
        assert_eq!(SLEEP.step(&mut table, pid, WORKER, 0), SleepStep::Wait { timeout_ns: 1_000 });
    }

    #[test]
    fn a_default_stop_holds_the_sleep_and_leaves_its_deadline_running() {
        let (mut table, pid) = sleeping_process();
        table.get_mut(pid).unwrap().raise_signal(SIGTSTP);
        assert_eq!(SLEEP.step(&mut table, pid, pid, 100), SleepStep::Stopped { newly: true });
        assert_eq!(table.get(pid).unwrap().state, ProcessState::Stopped);
        assert_eq!(SLEEP.step(&mut table, pid, WORKER, 100), SleepStep::Stopped { newly: false });
        assert_eq!(SLEEP.step(&mut table, pid, pid, 5_000), SleepStep::Stopped { newly: false });
        table.get_mut(pid).unwrap().raise_signal(SIGCONT);
        assert_eq!(SLEEP.step(&mut table, pid, pid, 600), SleepStep::Wait { timeout_ns: 400 });
        assert_eq!(SLEEP.step(&mut table, pid, pid, 5_000), SleepStep::Done);
    }

    #[test]
    fn continuing_and_retargeting_wake_a_direct_sleeper() {
        let (mut table, pid) = sleeping_process();
        let word = WakeWord::new();
        // An ignored SIGCONT is discarded, and continues the process anyway.
        set_handler(&mut table, pid, SIGCONT, SignalHandler::Ignore);
        table.get_mut(pid).unwrap().raise_signal(SIGTSTP);
        assert_eq!(SLEEP.step(&mut table, pid, pid, 0), SleepStep::Stopped { newly: true });
        // SAFETY: `word` outlives the registration, which ends below.
        unsafe { sleepq::register(pid, pid, WaitChannel::Sleep, &word) };
        table.get_mut(pid).unwrap().raise_signal(SIGCONT);
        assert!(!word.is_armed(), "SIGCONT wakes a sleeper of the stopped process");
        sleepq::unregister(&word);

        // SIGUSR1 targets the main thread until that thread blocks it.
        set_handler(&mut table, pid, SIGUSR1, SignalHandler::Handler(7));
        table.get_mut(pid).unwrap().raise_signal(SIGUSR1);
        assert_eq!(SLEEP.step(&mut table, pid, WORKER, 0), SleepStep::Wait { timeout_ns: 1_000 });
        // SAFETY: as above.
        unsafe { sleepq::register(pid, WORKER, WaitChannel::Sleep, &word) };
        table.get_mut(pid).unwrap().set_blocked_for(pid, crate::signal::sig_bit(SIGUSR1));
        assert!(!word.is_armed(), "a mask change that moves a signal wakes the sleeper");
        sleepq::unregister(&word);
        assert_eq!(SLEEP.step(&mut table, pid, WORKER, 0), SleepStep::Interrupted);
    }
}
