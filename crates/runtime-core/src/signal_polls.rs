//! Telling a thread that computes that the kernel has something for it.
//!
//! A program that polls for signals (`program_extensions::signal_poll_v1`)
//! looks at its thread's poll word while it computes. The kernel clears the
//! word of a thread that a signal now targets, and of each thread that
//! computes in a process that is to stop. The thread then makes a system call,
//! at whose end the signal is delivered like at any other's, or which waits
//! while the process is stopped.
//!
//! The kernel looks whom to tell when it settles
//! (`wait_park::Parks::note_polls_due`), once the final target is known, and
//! when a thread leaves the kernel, whose answer delivers one signal and can
//! leave others. A thread that waits is not told: its wait ends.

use wasm_posix_shared::program_extensions::signal_poll_v1::WORD_OFFSET;

use crate::process::{HostIO, Process, ProcessState};
use crate::process_table::ProcessTable;

/// Tell whoever there is something for, if that may have changed.
pub fn settle(table: &ProcessTable, host: &mut dyn HostIO) {
    if !crate::wait_park::with(|parks| parks.take_polls_due()) {
        return;
    }
    for proc in table.iter() {
        for tid in proc.cpu.computing_tids() {
            tell(proc, host, tid);
        }
    }
}

/// Tell thread `tid`, which computes, if there is something for it.
pub fn tell(proc: &Process, host: &mut dyn HostIO, tid: u32) {
    if proc.polls_signals
        && (proc.is_stopping()
            || (proc.state == ProcessState::Running && crate::wait_park::signal_targets_task(proc, tid)))
        && let Some(channel) = proc.task_channel_addr(tid)
    {
        clear(proc, host, channel);
    }
}

/// Have whoever looks at the word of `channel` in the memory of `proc` make a
/// system call.
pub fn clear(proc: &Process, host: &mut dyn HostIO, channel: u64) {
    // Memory that is gone has no thread to tell.
    let _ = host.proc_write_bytes(proc.pid as i32, channel + WORD_OFFSET as u64, &[0; 8]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_time::{At, thread_moved};
    use crate::process::test_host::GuestMemoryHost;
    use crate::signal::{SignalAction, SignalHandler, sig_bit};
    use wasm_posix_shared::signal::{SIGCONT, SIGTSTP, SIGUSR1, SIGWINCH};

    const CHANNEL: u64 = 0x1_0000;

    struct Machine {
        table: ProcessTable,
        host: GuestMemoryHost,
        pid: u32,
        /// The channel of each thread: the main one, and another.
        threads: [(u32, u64); 2],
    }

    impl Machine {
        /// Two threads that compute, in a process that catches `SIGUSR1`.
        fn new() -> Self {
            let mut table = ProcessTable::new();
            let pid = table.create_process().unwrap();
            let mut host = GuestMemoryHost::new(0, 0x10_0000);
            let proc = table.get_mut(pid).unwrap();
            proc.polls_signals = true;
            proc.main_channel_addr = CHANNEL;
            proc.thread_slots.configure(1, 0, 1).unwrap();
            let slot = proc.thread_slots.take(&mut proc.memory, crate::thread_slots::SlotUse::Thread, 1).unwrap();
            let other = pid + 1000;
            proc.add_thread(crate::process::ThreadInfo::new(other, 0, 0, 0));
            proc.get_thread_mut(other).unwrap().slot = Some(slot.id);
            let action = SignalAction { handler: SignalHandler::Handler(9), flags: 0, mask: 0 };
            proc.signals.set_action(SIGUSR1, action).unwrap();
            for tid in [pid, other] {
                proc.cpu.started(tid, 0);
            }
            host.memory.resize(slot.address + slot.length, 0);
            let threads = [(pid, CHANNEL), (other, crate::thread_slots::channel_of(slot.address))];
            let mut machine = Self { table, host, pid, threads };
            machine.told();
            machine
        }

        fn proc(&mut self) -> &mut Process {
            self.table.get_mut(self.pid).unwrap()
        }

        /// Which threads the kernel tells when it settles. They poll then.
        fn told(&mut self) -> [bool; 2] {
            settle(&self.table, &mut self.host);
            self.threads.map(|(_, channel)| {
                let at = channel as usize + WORD_OFFSET;
                let told = self.host.memory[at..at + 8] == [0; 8];
                self.host.memory[at..at + 8].copy_from_slice(&channel.to_le_bytes());
                told
            })
        }
    }

    #[test]
    fn the_thread_that_a_signal_targets_is_told_once() {
        let mut machine = Machine::new();
        let (main, other) = (machine.threads[0].0, machine.threads[1].0);
        assert_eq!(machine.told(), [false, false]);
        machine.proc().raise_signal(SIGUSR1);
        assert_eq!(machine.told(), [true, false]);
        assert_eq!(machine.told(), [false, false], "nothing new");
        // The main thread blocks it, so it is the other's.
        machine.proc().set_blocked_for(main, sig_bit(SIGUSR1));
        assert_eq!(machine.told(), [false, true]);
        machine.proc().consume_signal_for(other, SIGUSR1).unwrap();
        machine.proc().raise_signal(SIGUSR1);
        machine.proc().set_blocked_for(other, sig_bit(SIGUSR1));
        assert_eq!(machine.told(), [false, false], "both block it");
    }

    #[test]
    fn a_thread_that_does_not_compute_is_not_told() {
        let mut machine = Machine::new();
        let main = machine.threads[0].0;
        let mut host = crate::process::test_host::NoopHost;
        thread_moved(machine.proc(), &mut host, main, |_| At::Waiting);
        machine.proc().raise_signal(SIGUSR1);
        assert_eq!(machine.told(), [false, false], "its wait ends");
        machine.proc().raise_signal(SIGWINCH);
        assert_eq!(machine.told(), [false, false], "nobody wants it");
    }

    #[test]
    fn every_thread_of_a_process_that_is_to_stop_is_told() {
        let mut machine = Machine::new();
        let [main, other] = machine.threads.map(|(tid, _)| tid);
        machine.proc().record_stop(SIGTSTP);
        assert_eq!(machine.told(), [true, true]);
        let mut host = crate::process::test_host::NoopHost;
        for tid in [main, other] {
            thread_moved(machine.proc(), &mut host, tid, |_| At::Waiting);
        }
        machine.proc().raise_signal(SIGUSR1);
        assert_eq!(machine.told(), [false, false], "it is stopped");
        // It goes on, and the signal is for the first thread that does.
        machine.proc().raise_signal(SIGCONT);
        thread_moved(machine.table.get_mut(main).unwrap(), &mut machine.host, main, At::Program);
        assert_eq!(machine.told(), [true, false]);
    }

    #[test]
    fn a_thread_that_goes_on_with_another_signal_is_told() {
        let mut machine = Machine::new();
        let main = machine.threads[0].0;
        thread_moved(machine.table.get_mut(main).unwrap(), &mut machine.host, main, At::Kernel);
        machine.proc().raise_signal(SIGUSR1);
        assert_eq!(machine.told(), [false, false], "the answer to its call delivers one");
        thread_moved(machine.table.get_mut(main).unwrap(), &mut machine.host, main, At::Program);
        assert_eq!(machine.told(), [true, false]);
    }

    #[test]
    fn a_program_without_polls_is_left_alone() {
        let mut machine = Machine::new();
        machine.proc().polls_signals = false;
        machine.proc().raise_signal(SIGUSR1);
        assert!(!crate::wait_park::with(|parks| parks.take_polls_due()), "nobody is to settle for it");
        assert_eq!(machine.told(), [false, false]);
    }

    #[test]
    fn a_fork_child_polls_like_its_parent() {
        let mut machine = Machine::new();
        let pid = machine.pid;
        let child = machine.table.fork_process_for_caller(pid, pid).unwrap();
        assert!(machine.table.get(child).unwrap().polls_signals);
    }
}
