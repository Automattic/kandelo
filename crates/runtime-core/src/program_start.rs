//! A process gets the memory of its next program.
//!
//! A launch decides which program that is (`crate::program_control`). Then a
//! host makes the memory and a Worker, and comes back once, before anything
//! of the program runs. The kernel takes the memory in, or says that the
//! process has ended meanwhile. After that the host need not ask again: whatever
//! happens to the process happens to a program that is there, and ends it as it
//! ends any other.
//!
//! That a launch starts nothing in a process that has ended does not make these
//! two answers unnecessary. Between the launch's `START` and this call another
//! thread of the computer can enter the kernel and end the process, and its
//! parent can wait for it. That holds for exec, `posix_spawn`, `fork` and the
//! first program alike.

use crate::process::ProcessState;
use crate::process_table::{ProcessTable, SYNTHETIC_INIT_PID};
use wasm_posix_shared::Errno;

/// What a host keeps of the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    /// Exec gives a process another one with every program.
    pub generation: u64,
    /// It runs with more rights than its caller has (`AT_SECURE`).
    pub secure: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    Runs(Image),
    /// The process ended with this status, as a shell reports it.
    Ended(i32),
    /// It ended, and somebody waited for it already.
    Reaped,
}

/// Take in the memory in which the main thread of `pid` has its channel at
/// `channel`. `place` is the serial number of its place in a memory group, or
/// 0 for a memory of its own. Changes nothing if it fails.
pub fn take_memory(table: &mut ProcessTable, pid: u32, channel: u64, place: u64) -> Result<Taken, Errno> {
    // Init is no program.
    if pid <= SYNTHETIC_INIT_PID || pid > table.last_task_id() {
        return Err(Errno::ESRCH);
    }
    // No other process ever gets the number of one that is gone
    // (`ProcessTable::allocate_task_id`), so this is the one that was launched.
    let Some(process) = table.get(pid).filter(|process| process.state != ProcessState::Limbo) else {
        return Ok(Taken::Reaped);
    };
    if process.state == ProcessState::Exited {
        let status = if process.exit_signal != 0 { 128 + process.exit_signal as i32 } else { process.exit_status };
        return Ok(Taken::Ended(status));
    }
    // The memory of another image must not serve this one.
    let expected = table.memory_group_task(pid, pid)?.map_or(0, |task| task.record().serial);
    if expected != place {
        return Err(Errno::EINVAL);
    }
    let process = table.get_mut(pid).ok_or(Errno::ESRCH)?;
    if place == 0 {
        process.main_channel_addr = channel;
    }
    Ok(Taken::Runs(Image { generation: process.exec_generation, secure: process.secure_exec }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_runs_gets_its_memory() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let process = table.get_mut(pid).unwrap();
        (process.exec_generation, process.secure_exec) = (u64::MAX, true);
        assert_eq!(take_memory(&mut table, pid, 0x2_0000, 0),
            Ok(Taken::Runs(Image { generation: u64::MAX, secure: true })));
        assert_eq!(table.get(pid).unwrap().main_channel_addr, 0x2_0000);
        // A stopped process may have a program; it waits at its first call.
        table.get_mut(pid).unwrap().state = ProcessState::Stopped;
        assert!(matches!(take_memory(&mut table, pid, 0x3_0000, 0), Ok(Taken::Runs(_))));
    }

    #[test]
    fn a_process_that_ended_says_how() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let process = table.get_mut(pid).unwrap();
        (process.state, process.exit_status, process.main_channel_addr) = (ProcessState::Exited, 7, 1);
        assert_eq!(take_memory(&mut table, pid, 0x2_0000, 0), Ok(Taken::Ended(7)));
        table.get_mut(pid).unwrap().exit_signal = 9;
        assert_eq!(take_memory(&mut table, pid, 0x2_0000, 0), Ok(Taken::Ended(137)));
        assert_eq!(table.get(pid).unwrap().main_channel_addr, 1);
    }

    #[test]
    fn a_process_that_was_reaped_is_told_from_one_that_never_was() {
        let mut table = ProcessTable::new();
        let (leader, other) = (table.create_process().unwrap(), table.create_process().unwrap());
        table.get_mut(leader).unwrap().state = ProcessState::Limbo;
        table.remove_process(other).unwrap();
        // Whichever memory was made for it.
        for (pid, place) in [(leader, 0), (other, 0), (other, 5)] {
            assert_eq!(take_memory(&mut table, pid, 0x2_0000, place), Ok(Taken::Reaped));
        }
        let next = table.create_process().unwrap();
        assert!(next > other);
        for pid in [0, SYNTHETIC_INIT_PID, next + 1, u32::MAX] {
            assert_eq!(take_memory(&mut table, pid, 0x2_0000, 0), Err(Errno::ESRCH));
        }
        assert_eq!(table.get(next).unwrap().main_channel_addr, 0);
    }

    #[test]
    fn the_memory_of_another_image_is_refused() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        assert_eq!(take_memory(&mut table, pid, 0x2_0000, 5), Err(Errno::EINVAL));
        assert_eq!(table.get(pid).unwrap().main_channel_addr, 0);
    }
}
