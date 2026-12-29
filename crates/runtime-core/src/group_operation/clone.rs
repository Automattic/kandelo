//! What `clone` does differently in a memory group. The thread is made as any
//! other (`thread_create`), but it gets its slot in the program's address space
//! only once the other threads stand still, and then a control block of its own.
use super::*;

impl ProcessTable {
    /// Make the thread that `caller` asks for. It has no slot yet.
    pub(super) fn make_group_thread(
        &mut self, caller: ReceiptRecord, host: &mut dyn HostIO,
    ) -> Result<(ThreadStart, ReceiptRecord), Errno> {
        let channel = self.group_task_channel(caller)?;
        let start =
            crate::thread_create::make(self, host, caller.pid, caller.tid, channel.into(), |_, _| Ok(None))?;
        let child = self
            .memory_group_prepared_admission(GroupExecution {
                pid: caller.pid,
                tid: start.tid,
                exec_generation: caller.generation,
            })
            .expect("a new thread of a memory group has its admission");
        Ok((start, child.record()))
    }

    /// Thread `child` has its slot: a Worker may run it from here on.
    pub(super) fn open_group_thread(
        &mut self, child: ReceiptRecord, start: ThreadStart, host: &mut dyn HostIO,
    ) -> Result<(ThreadLaunch, crate::memory_group::ReplicaDescriptor), Errno> {
        self.prepare_group_storage_thread(child, host)?;
        let groups = self.memory_groups();
        let admission = groups.resolve_receipt(child)?;
        groups.start(admission)?;
        let descriptor = groups.publish_storage(admission)?;
        let proc = self.get_mut(child.pid).ok_or(Errno::ESRCH)?;
        let (address, _) = proc.memory.group_thread_control_interval(child)?;
        let slot = proc.thread_slots.take_in_group(child, address)?;
        proc.get_thread_mut(child.tid).ok_or(Errno::ESRCH)?.slot = Some(slot.id);
        Ok((ThreadLaunch { start, slot }, descriptor))
    }

    /// No Worker will run thread `child`. `EAGAIN` or `EBUSY` when something
    /// still uses what it has: the same call goes on where this one stopped.
    pub(super) fn undo_group_thread(&mut self, child: ReceiptRecord, host: &mut dyn HostIO) -> Result<(), Errno> {
        if let Ok(admission) = self.memory_groups().resolve_receipt(child) {
            self.memory_groups().begin_retirement(admission)?;
        }
        match crate::thread_create::launch_failed(self, host, child.pid, child.tid) {
            // It went with its program.
            Ok(()) | Err(Errno::ESRCH) => self.release_group_thread(child, host),
            Err(error) => Err(error),
        }
    }
}
