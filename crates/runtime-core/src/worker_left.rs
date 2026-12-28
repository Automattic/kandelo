//! What it means that a guest thread has left its program.
//!
//! A host runs each guest thread on a Worker or an operating-system thread of
//! its own. When that is done with the program, for whatever reason, the host
//! reports how it left: it returned, or the engine or the host stopped it. The
//! host does not look for the reason. The kernel knows whether the thread or
//! its process had ended before, and so whether anything failed: an engine
//! ends a thread that was told to leave with the same trap as one that
//! crashed.
//!
//! A host reports only threads of the image that a process runs now. It knows
//! which threads belong to one that exec replaced, because the kernel told it.

use crate::process::ProcessState;
use crate::process_table::ProcessTable;
use wasm_posix_shared::abi::{HostProcessFailure, worker_left};

/// How a thread left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Its function, or the program, returned to the host.
    Returned,
    Stopped(HostProcessFailure),
}

impl How {
    /// `cause` is 0 or a `HostProcessFailure`.
    pub fn from_wire(cause: u32) -> Option<Self> {
        if cause == 0 { Some(Self::Returned) } else { HostProcessFailure::from_u32(cause).map(Self::Stopped) }
    }
}

/// One of [`worker_left`]. `clone_waits` says that the `clone` that made the
/// thread has not returned yet, so that it can still fail.
pub fn meaning(table: &ProcessTable, pid: u32, tid: u32, how: How, clone_waits: bool) -> i32 {
    let alive = table.get(pid).is_some_and(|process| {
        !matches!(process.state, ProcessState::Exited | ProcessState::Limbo)
            && (tid == pid || process.get_thread(tid).is_some())
    });
    if !alive {
        return worker_left::EXPECTED;
    }
    // What is no trap stopped the thread before its function: no guest code of
    // it ran, so its `clone` fails as if there were no room for a thread. The
    // loss of any other is one that the program cannot see, and its other
    // threads would wait for it for ever.
    if clone_waits && tid != pid && how == How::Stopped(HostProcessFailure::WorkerLost) {
        return worker_left::DID_NOT_START;
    }
    worker_left::FAILED
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOST: How = How::Stopped(HostProcessFailure::WorkerLost);
    const TRAPPED: How = How::Stopped(HostProcessFailure::IllegalInstruction);

    fn table() -> (ProcessTable, u32, u32) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let tid = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        (table, pid, tid)
    }

    #[test]
    fn a_live_thread_that_leaves_ends_its_process() {
        let (table, pid, tid) = table();
        for how in [How::Returned, LOST, TRAPPED] {
            assert_eq!(meaning(&table, pid, pid, how, false), worker_left::FAILED);
            assert_eq!(meaning(&table, pid, tid, how, false), worker_left::FAILED);
        }
    }

    #[test]
    fn a_trap_after_the_end_is_that_end() {
        let (mut table, pid, tid) = table();
        table.get_mut(pid).unwrap().remove_thread(tid);
        assert_eq!(meaning(&table, pid, tid, TRAPPED, false), worker_left::EXPECTED);
        assert_eq!(meaning(&table, pid, pid, TRAPPED, false), worker_left::FAILED);
        table.get_mut(pid).unwrap().state = ProcessState::Exited;
        assert_eq!(meaning(&table, pid, pid, TRAPPED, false), worker_left::EXPECTED);
        assert_eq!(meaning(&table, 9_999, 9_999, TRAPPED, false), worker_left::EXPECTED);
    }

    #[test]
    fn only_a_thread_that_never_ran_fails_its_clone() {
        let (table, pid, tid) = table();
        assert_eq!(meaning(&table, pid, tid, LOST, true), worker_left::DID_NOT_START);
        assert_eq!(meaning(&table, pid, tid, TRAPPED, true), worker_left::FAILED);
        assert_eq!(meaning(&table, pid, pid, LOST, true), worker_left::FAILED);
    }
}
