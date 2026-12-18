//! Level-triggered work hints for exact task signal safepoints.
//!
//! Signal generation, mask changes and consumption mark the affected image.
//! Publish only after the enclosing kernel operation has set its final state.
use alloc::collections::BTreeSet;
use wasm_posix_shared::Errno;

use crate::{
    process::{HostIO, Process, ProcessState},
    process_table::ProcessTable,
};

type Image = (u32, u64);
type DirtyImages = BTreeSet<Image>;

#[cfg(not(test))]
struct Dirty(core::cell::UnsafeCell<DirtyImages>);
#[cfg(not(test))]
unsafe impl Sync for Dirty {}
#[cfg(not(test))]
static DIRTY: Dirty = Dirty(core::cell::UnsafeCell::new(BTreeSet::new()));

#[cfg(test)]
std::thread_local! {
    static DIRTY: core::cell::RefCell<DirtyImages> =
        const { core::cell::RefCell::new(BTreeSet::new()) };
}

fn with_dirty<R>(f: impl FnOnce(&mut DirtyImages) -> R) -> R {
    #[cfg(test)]
    return DIRTY.with(|dirty| f(&mut dirty.borrow_mut()));
    #[cfg(not(test))]
    // All accesses occur in the serialized kernel realm.
    unsafe {
        f(&mut *DIRTY.0.get())
    }
}

impl Process {
    pub fn signal_safepoints_enabled(&self) -> bool {
        !self.vfork_child && self.signal_safepoints_generation == Some(self.exec_generation)
    }

    /// Admit a transient host-supplied program before binding any task channel.
    pub fn admit_signal_safepoints(&mut self) -> Result<(), Errno> {
        if self.vfork_child {
            return Err(Errno::EOPNOTSUPP);
        }
        if self.exec_generation != 0 {
            return Err(Errno::EINVAL);
        }
        self.signal_safepoints_generation = Some(self.exec_generation);
        Ok(())
    }

    pub(crate) fn note_signal_work_changed(&self) {
        if self.signal_safepoints_enabled() {
            with_dirty(|dirty| dirty.insert((self.pid, self.exec_generation)));
        }
    }

    fn signal_work_for(&self, tid: u32) -> bool {
        self.state == ProcessState::Stopped || self.next_deliverable_signal(tid).is_some()
    }
}

/// Drain only images affected by the operation that just finished. New
/// processes and threads can safely ignore stale hints until their binding
/// receives its own initial publication.
pub fn publish_dirty(table: &mut ProcessTable, host: &mut dyn HostIO) -> Result<(), Errno> {
    let dirty = with_dirty(core::mem::take);
    for (pid, generation) in dirty {
        let Some(process) = table.get(pid).filter(|process| {
            process.exec_generation == generation && process.is_live_explicit_tid(pid)
        }) else {
            continue;
        };
        // Snapshot exact targets before publishing. Grouped failure handling
        // may change task custody, and the next target must be revalidated.
        let mut tasks = alloc::vec::Vec::with_capacity(process.threads.len() + 1);
        tasks.push(pid);
        tasks.extend(process.threads.iter().map(|thread| thread.tid));
        for tid in tasks {
            table.publish_task_signal_work(pid, tid, generation, host)?;
        }
    }
    Ok(())
}

impl ProcessTable {
    /// Record an ordinary task held at its live mailbox or native start gate.
    /// Grouped custody is accounted for by the Rust grouped owners.
    pub fn note_ordinary_job_stop_task_held(
        &mut self,
        pid: u32,
        tid: u32,
        generation: u64,
    ) -> Result<bool, Errno> {
        if !self.get(pid).is_some_and(|process| {
            process.exec_generation == generation
                && process.state == ProcessState::Stopped
                && process.is_live_explicit_tid(tid)
        }) {
            return Ok(false);
        }
        if self.memory_group_task(pid, tid)?.is_some() {
            return Err(Errno::EOPNOTSUPP);
        }
        Ok(self
            .get_mut(pid)
            .is_some_and(|process| process.note_job_stop_task_held(tid, generation)))
    }

    /// The ordinary host has an exact channel attachment ready to publish.
    /// Return its initial hint while it still owns the registration entry.
    pub fn signal_work_on_attach(
        &self,
        pid: u32,
        tid: u32,
        generation: u64,
    ) -> Result<Option<bool>, Errno> {
        let process = self
            .get(pid)
            .filter(|process| {
                process.exec_generation == generation && process.is_live_explicit_tid(tid)
            })
            .ok_or(Errno::ESRCH)?;
        Ok(process
            .signal_safepoints_enabled()
            .then(|| process.signal_work_for(tid)))
    }

    fn publish_task_signal_work(
        &mut self,
        pid: u32,
        tid: u32,
        generation: u64,
        host: &mut dyn HostIO,
    ) -> Result<(), Errno> {
        let Some(process) = self.get(pid).filter(|process| {
            process.exec_generation == generation && process.is_live_explicit_tid(tid)
        }) else {
            return Ok(());
        };
        let work = process.signal_work_for(tid);
        let stopped = process.state == ProcessState::Stopped;
        match self.memory_group_task(pid, tid)? {
            Some(admission) => {
                self.publish_group_signal_work(admission.record(), work, stopped, host)
            }
            None => match host.publish_ordinary_signal_work(pid, tid, generation, work, stopped) {
                Err(Errno::ESRCH) => Ok(()), // no worker currently bound
                Err(error) => Err(error),
                Ok(held) => {
                    if held {
                        self.note_ordinary_job_stop_task_held(pid, tid, generation)?;
                    }
                    Ok(())
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::sig_bit;
    use wasm_posix_shared::signal::{SIGTSTP, SIGUSR1};
    use wasm_posix_shared::wait::{EVENT_CONTINUED, EVENT_STOPPED};

    #[test]
    fn stop_becomes_waitable_only_after_every_live_task_is_held() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let thread = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        let process = table.get_mut(pid).unwrap();
        let generation = process.exec_generation;
        process.admit_signal_safepoints().unwrap();
        assert!(process.record_stop(SIGTSTP));
        assert_eq!(process.state, ProcessState::Stopped);
        assert!(process.wait_event.is_none());

        assert!(!process.note_job_stop_task_held(pid, generation));
        assert!(!process.note_job_stop_task_held(pid, generation));
        assert!(!process.note_job_stop_task_held(thread, generation + 1));
        assert!(process.wait_event.is_none());
        assert!(process.note_job_stop_task_held(thread, generation));
        assert_eq!(process.wait_event.unwrap().event_mask, EVENT_STOPPED);
        assert!(!process.note_job_stop_task_held(thread, generation));
    }

    #[test]
    fn continue_cancels_an_incomplete_stop_before_another_stop_begins() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let thread = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        let process = table.get_mut(pid).unwrap();
        let generation = process.exec_generation;
        process.admit_signal_safepoints().unwrap();
        assert!(process.record_stop(SIGTSTP));
        assert!(!process.note_job_stop_task_held(thread, generation));
        assert!(process.record_continue());
        assert!(!process.note_job_stop_task_held(pid, generation));
        assert_eq!(
            process.wait_event.take().unwrap().event_mask,
            EVENT_CONTINUED
        );

        assert!(process.record_stop(SIGTSTP));
        assert!(!process.note_job_stop_task_held(pid, generation));
        assert!(process.wait_event.is_none());
        assert!(process.remove_thread(thread).is_some());
        assert_eq!(process.wait_event.unwrap().event_mask, EVENT_STOPPED);
    }

    #[test]
    fn directed_pending_work_follows_the_exact_mask_and_image() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let tid = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        let generation = table.get(pid).unwrap().exec_generation;
        assert_eq!(table.signal_work_on_attach(pid, tid, generation), Ok(None));

        let process = table.get_mut(pid).unwrap();
        process.admit_signal_safepoints().unwrap();
        process.set_blocked_for(tid, sig_bit(SIGUSR1));
        assert!(process.raise_for_thread(tid, SIGUSR1));
        assert_eq!(
            with_dirty(core::mem::take)
                .into_iter()
                .collect::<alloc::vec::Vec<_>>(),
            [(pid, generation)]
        );
        assert_eq!(
            table.signal_work_on_attach(pid, tid, generation),
            Ok(Some(false))
        );

        table.get_mut(pid).unwrap().set_blocked_for(tid, 0);
        assert_eq!(
            table.signal_work_on_attach(pid, pid, generation),
            Ok(Some(false))
        );
        assert_eq!(
            table.signal_work_on_attach(pid, tid, generation),
            Ok(Some(true))
        );
        assert!(
            table
                .get_mut(pid)
                .unwrap()
                .consume_signal_for(tid, SIGUSR1)
                .is_some()
        );
        assert_eq!(
            table.signal_work_on_attach(pid, tid, generation),
            Ok(Some(false))
        );

        table.get_mut(pid).unwrap().exec_generation = generation + 1;
        assert_eq!(
            table.signal_work_on_attach(pid, tid, generation),
            Err(Errno::ESRCH)
        );
        assert_eq!(
            table.signal_work_on_attach(pid, pid, generation + 1),
            Ok(None)
        );
        assert!(with_dirty(core::mem::take).contains(&(pid, generation)));
    }

    #[test]
    fn shared_pending_work_clears_for_all_eligible_tasks_after_delivery() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let first = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        let second = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        let process = table.get_mut(pid).unwrap();
        let generation = process.exec_generation;
        process.admit_signal_safepoints().unwrap();
        process.set_blocked_for(pid, sig_bit(SIGUSR1));
        assert!(process.raise_signal(SIGUSR1));
        assert_eq!(
            table.signal_work_on_attach(pid, first, generation),
            Ok(Some(true))
        );
        assert_eq!(
            table.signal_work_on_attach(pid, second, generation),
            Ok(Some(true))
        );
        with_dirty(core::mem::take);

        let process = table.get_mut(pid).unwrap();
        assert!(process.consume_signal_for(first, SIGUSR1).is_some());
        assert!(process.consume_signal_for(second, SIGUSR1).is_none());
        assert_eq!(
            table.signal_work_on_attach(pid, first, generation),
            Ok(Some(false))
        );
        assert_eq!(
            table.signal_work_on_attach(pid, second, generation),
            Ok(Some(false))
        );
        assert!(with_dirty(core::mem::take).contains(&(pid, generation)));
    }
}
