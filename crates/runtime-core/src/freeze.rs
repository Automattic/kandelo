//! Machine freeze: every guest thread stores its call stack in its own
//! memory and parks, so the machine's memories hold its whole state.
//!
//! A thread reaches a freeze at the end of a syscall. While a freeze is
//! armed, the signal record of each completion that holds no caught signal
//! carries a request from here. libc then calls the unwind import of
//! `kandelo.checkpoint.v1`, the process Worker stores the stack and sends
//! [`checkpoint_v1::PARK_SYSCALL`], and the kernel holds that request until
//! the thaw. The freeze is complete when no live task is left unparked.
//!
//! A thread blocked in a syscall reaches no completion by itself. The kernel
//! ends each such wait with `EINTR` (`wait_park::Parks::interrupt_for_freeze`)
//! and marks the task here, so its request also carries
//! [`checkpoint_v1::REQUEST_RESTART`] and libc submits the call again.
//!
//! Every function here requires the caller to hold the kernel lock.
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use wasm_posix_shared::program_extensions::checkpoint_v1;
use wasm_posix_shared::Errno;

use crate::process::ProcessState;
use crate::process_table::{ProcessTable, SYNTHETIC_INIT_PID};

/// Why a task has not parked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Pending {
    /// It runs, and parks at the end of a later syscall.
    Running = 0,
    /// Its process is stopped; its threads are held until `SIGCONT`.
    Stopped = 1,
    /// Its process borrows its vfork parent's memory until it execs.
    VforkChild = 2,
}

pub struct Freeze {
    armed: bool,
    /// The replication log of a copy armed the freeze, not the host: the
    /// recording machine froze there (`replication::Event::Freeze`).
    logged: bool,
    parked: BTreeSet<(u32, u32)>,
    restart: BTreeSet<(u32, u32)>,
    /// The `CLOCK_MONOTONIC` reading, in nanoseconds, when the last task
    /// parked. No task reads the clock after it.
    parked_at_ns: Option<i64>,
}

impl Freeze {
    pub const fn new() -> Self {
        Self { armed: false, logged: false, parked: BTreeSet::new(), restart: BTreeSet::new(), parked_at_ns: None }
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Whether a completion may carry a request: a freeze is armed, or a call
    /// it ended still waits for the completion that tells it to restart.
    pub fn has_requests(&self) -> bool {
        self.armed || !self.restart.is_empty()
    }

    /// Whether the replication log of a copy armed the freeze. Such a
    /// freeze ends no wait for a turn: the log names the dispatch of each
    /// call that the recording machine ran before it was frozen.
    pub fn is_logged(&self) -> bool {
        self.armed && self.logged
    }

    /// Arm the freeze: for the host, or `logged` for the replication log of
    /// a copy.
    pub fn arm(&mut self, logged: bool) -> Result<(), Errno> {
        if self.armed {
            return Err(Errno::EBUSY);
        }
        (self.armed, self.logged) = (true, logged);
        Ok(())
    }

    /// The copy takes the place of the machine whose log froze it
    /// (`replication::Replication::take_over`): the freeze is its host's
    /// from here, and the clock of the machine continues from
    /// `last_reading_ns`, the last monotonic reading of the log, if it gave
    /// one.
    pub fn taken_over(&mut self, last_reading_ns: Option<i64>) {
        self.logged = false;
        self.parked_at_ns = last_reading_ns.or(self.parked_at_ns);
    }

    /// End the freeze. A restart mark no completion has taken stays: the
    /// completion of its call is still to come, and takes it.
    pub fn disarm(&mut self) -> Result<(), Errno> {
        if !self.armed {
            return Err(Errno::EINVAL);
        }
        (self.armed, self.logged) = (false, false);
        self.parked.clear();
        self.parked_at_ns = None;
        Ok(())
    }

    /// The machine's memories were copied into a new host while the freeze
    /// was armed. No thread of this host has parked: each task parks again
    /// once its Worker is rebuilt, so `pending` lists the tasks the restore
    /// still waits for. Returns the `CLOCK_MONOTONIC` reading the last task
    /// parked at in the frozen host: the clock of the new host has another
    /// origin, and the machine's clock continues from this reading.
    pub fn restored(&mut self) -> Result<Option<i64>, Errno> {
        if !self.armed {
            return Err(Errno::EINVAL);
        }
        self.parked.clear();
        Ok(self.parked_at_ns)
    }

    /// The kernel ended the blocked call of this task with `EINTR`.
    pub fn interrupted(&mut self, pid: u32, tid: u32) {
        self.restart.insert((pid, tid));
    }

    /// The call of this task ended another way: a caught signal has the
    /// completion, or the task is gone.
    pub fn forget_restart(&mut self, pid: u32, tid: u32) {
        self.restart.remove(&(pid, tid));
    }

    /// The process image is gone: none of its calls has a completion to come.
    pub fn forget_process(&mut self, pid: u32) {
        self.restart.retain(|&(of, _)| of != pid);
    }

    /// The request a completion of a task's call would carry now.
    pub fn request(&self, pid: u32, tid: u32) -> u32 {
        let unwind = if self.armed { checkpoint_v1::REQUEST_UNWIND } else { 0 };
        let restart = if self.restart.contains(&(pid, tid)) { checkpoint_v1::REQUEST_RESTART } else { 0 };
        unwind | restart
    }

    /// The request for one completion of a task's call.
    pub fn take_request(&mut self, pid: u32, tid: u32) -> u32 {
        let request = self.request(pid, tid);
        self.restart.remove(&(pid, tid));
        request
    }

    /// A task's stack is stored, at `now_ns` on `CLOCK_MONOTONIC`. Returns
    /// whether its thread has to wait for the thaw: with no freeze armed it
    /// runs on.
    pub fn parked(&mut self, pid: u32, tid: u32, now_ns: i64) -> bool {
        if self.armed {
            self.parked.insert((pid, tid));
            self.parked_at_ns = Some(now_ns);
        }
        self.armed
    }

    /// Whether a freeze is armed and every live task has parked.
    pub fn is_complete(&self, table: &ProcessTable) -> bool {
        self.armed && self.pending(table).is_empty()
    }

    /// Every live task that has not parked, with the reason.
    pub fn pending(&self, table: &ProcessTable) -> Vec<(u32, u32, Pending)> {
        let mut pending = Vec::new();
        for proc in table.iter() {
            if proc.pid == SYNTHETIC_INIT_PID
                || !matches!(proc.state, ProcessState::Running | ProcessState::Stopped)
            {
                continue;
            }
            let reason = if proc.state == ProcessState::Stopped {
                Pending::Stopped
            } else if proc.vfork_child {
                Pending::VforkChild
            } else {
                Pending::Running
            };
            for tid in core::iter::once(proc.pid).chain(proc.threads.iter().map(|thread| thread.tid)) {
                if !self.parked.contains(&(proc.pid, tid)) {
                    pending.push((proc.pid, tid, reason));
                }
            }
        }
        pending
    }
}

struct Global(UnsafeCell<Freeze>);

// SAFETY: every access happens with the kernel lock held, and no reference
// escapes `with`.
unsafe impl Sync for Global {}

#[cfg(not(test))]
static FREEZE: Global = Global(UnsafeCell::new(Freeze::new()));

// Native unit tests run in parallel; give each its own state.
#[cfg(test)]
std::thread_local! {
    static TEST_FREEZE: core::cell::RefCell<Freeze> = core::cell::RefCell::new(Freeze::new());
}

pub fn with<R>(f: impl FnOnce(&mut Freeze) -> R) -> R {
    #[cfg(test)]
    {
        return TEST_FREEZE.with(|freeze| f(&mut freeze.borrow_mut()));
    }
    #[cfg(not(test))]
    f(unsafe { &mut *FREEZE.0.get() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::ThreadInfo;

    fn table_with_process() -> (ProcessTable, u32) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().expect("process");
        (table, pid)
    }

    #[test]
    fn a_request_asks_for_an_unwind_only_while_the_freeze_is_armed() {
        let mut freeze = Freeze::new();
        assert_eq!(freeze.take_request(7, 7), 0);
        assert_eq!(freeze.disarm(), Err(Errno::EINVAL));
        freeze.arm(false).unwrap();
        assert_eq!(freeze.arm(false), Err(Errno::EBUSY));
        assert_eq!(freeze.take_request(7, 7), checkpoint_v1::REQUEST_UNWIND);
        freeze.disarm().unwrap();
        assert_eq!(freeze.take_request(7, 7), 0);
    }

    #[test]
    fn a_restored_freeze_waits_for_every_task_to_park_again() {
        let (table, pid) = table_with_process();
        let mut freeze = Freeze::new();
        assert_eq!(freeze.restored(), Err(Errno::EINVAL), "the copy was not taken from a frozen machine");
        assert!(!freeze.is_complete(&table), "no freeze is armed");
        freeze.arm(false).unwrap();
        assert!(!freeze.is_complete(&table));
        assert_eq!(freeze.restored(), Ok(None), "no task parked, so no reading to continue from");
        assert!(freeze.parked(pid, pid, 7));
        assert!(freeze.is_complete(&table));
        assert_eq!(freeze.restored(), Ok(Some(7)), "the clock continues from the last park");
        assert!(!freeze.is_complete(&table));
        assert_eq!(freeze.pending(&table), [(pid, pid, Pending::Running)]);
        assert_eq!(freeze.arm(false), Err(Errno::EBUSY), "a restored freeze stays armed");
        freeze.disarm().unwrap();
        freeze.arm(false).unwrap();
        assert_eq!(freeze.restored(), Ok(None), "a new freeze keeps no reading of the last one");
    }

    #[test]
    fn a_freeze_of_the_log_becomes_that_of_the_host_at_the_take_over() {
        let (_, pid) = table_with_process();
        let mut freeze = Freeze::new();
        assert!(!freeze.is_logged());
        freeze.arm(true).unwrap();
        assert!(freeze.is_logged());
        assert!(freeze.parked(pid, pid, 7));
        freeze.taken_over(Some(9));
        assert!(!freeze.is_logged() && freeze.is_armed());
        assert_eq!(freeze.restored(), Ok(Some(9)), "the clock continues from the last reading of the log");
        freeze.taken_over(None);
        assert_eq!(freeze.restored(), Ok(Some(9)), "a log without a reading changes none");
        freeze.disarm().unwrap();
        freeze.arm(true).unwrap();
        freeze.disarm().unwrap();
        freeze.arm(false).unwrap();
        assert!(!freeze.is_logged(), "a thaw ends the freeze of the log");
    }

    #[test]
    fn an_interrupted_call_is_told_to_restart_exactly_once() {
        let mut freeze = Freeze::new();
        freeze.arm(false).unwrap();
        freeze.interrupted(7, 8);
        assert_eq!(freeze.take_request(7, 7), checkpoint_v1::REQUEST_UNWIND);
        assert_eq!(
            freeze.take_request(7, 8),
            checkpoint_v1::REQUEST_UNWIND | checkpoint_v1::REQUEST_RESTART,
        );
        assert_eq!(freeze.take_request(7, 8), checkpoint_v1::REQUEST_UNWIND);
        freeze.interrupted(7, 8);
        freeze.forget_restart(7, 8);
        assert_eq!(freeze.take_request(7, 8), checkpoint_v1::REQUEST_UNWIND);
    }

    #[test]
    fn reading_a_request_keeps_the_restart_for_the_completion() {
        let mut freeze = Freeze::new();
        freeze.arm(false).unwrap();
        assert_eq!(freeze.request(7, 8), checkpoint_v1::REQUEST_UNWIND);
        freeze.interrupted(7, 8);
        let both = checkpoint_v1::REQUEST_UNWIND | checkpoint_v1::REQUEST_RESTART;
        assert_eq!(freeze.request(7, 8), both);
        assert_eq!(freeze.request(7, 8), both);
        assert_eq!(freeze.take_request(7, 8), both);
        assert_eq!(freeze.request(7, 8), checkpoint_v1::REQUEST_UNWIND);
    }

    #[test]
    fn a_process_that_ends_leaves_no_restart_behind() {
        let mut freeze = Freeze::new();
        freeze.arm(false).unwrap();
        freeze.interrupted(7, 8);
        freeze.interrupted(9, 9);
        freeze.disarm().unwrap();
        freeze.forget_process(7);
        assert_eq!(freeze.take_request(7, 8), 0);
        assert!(freeze.has_requests());
        freeze.forget_process(9);
        assert!(!freeze.has_requests());
    }

    #[test]
    fn a_restart_outlives_the_freeze_until_its_completion() {
        let mut freeze = Freeze::new();
        freeze.arm(false).unwrap();
        freeze.interrupted(7, 8);
        freeze.disarm().unwrap();
        assert!(freeze.has_requests());
        assert_eq!(freeze.take_request(7, 8), checkpoint_v1::REQUEST_RESTART);
        assert!(!freeze.has_requests());
    }

    #[test]
    fn the_freeze_is_complete_when_every_live_task_has_parked() {
        let (mut table, pid) = table_with_process();
        table.get_mut(pid).unwrap().add_thread(ThreadInfo::new(99, 0, 0, 0));
        let mut freeze = Freeze::new();
        assert!(!freeze.parked(pid, pid, 0), "with no freeze armed the thread runs on");
        freeze.arm(false).unwrap();
        assert_eq!(
            freeze.pending(&table),
            [(pid, pid, Pending::Running), (pid, 99, Pending::Running)],
        );
        assert!(freeze.parked(pid, 99, 0));
        assert_eq!(freeze.pending(&table), [(pid, pid, Pending::Running)]);
        assert!(freeze.parked(pid, pid, 0));
        assert!(freeze.pending(&table).is_empty());
        freeze.disarm().unwrap();
        freeze.arm(false).unwrap();
        assert_eq!(freeze.pending(&table).len(), 2, "a new freeze waits for every task again");
    }

    #[test]
    fn a_task_that_cannot_park_names_the_reason() {
        let (mut table, pid) = table_with_process();
        let mut freeze = Freeze::new();
        freeze.arm(false).unwrap();
        table.get_mut(pid).unwrap().vfork_child = true;
        assert_eq!(freeze.pending(&table), [(pid, pid, Pending::VforkChild)]);
        table.get_mut(pid).unwrap().state = ProcessState::Stopped;
        assert_eq!(freeze.pending(&table), [(pid, pid, Pending::Stopped)]);
        table.get_mut(pid).unwrap().state = ProcessState::Exited;
        assert!(freeze.pending(&table).is_empty(), "an exited process has no task to wait for");
    }
}
