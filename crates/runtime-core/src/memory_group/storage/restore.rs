//! A machine restored from a copy (`crate::freeze`) runs in a new host. The
//! Workers and native waits of the frozen host are gone, and the kernel
//! state that names them is reset here.
use super::*;
use crate::memory_group::wait_queue;

impl Storage {
    /// Forget the Worker, the queued wait and the retained calls of every
    /// replica, so the new host binds a Worker to each one again. `ENOTSUP`
    /// refuses a backing the new host cannot rebuild: one with an image that
    /// is stopping or paused, an operation in progress, a native wait, or
    /// frames a device holds.
    pub(crate) fn restored(&mut self, memory: &mut impl PhysicalMemory) -> Result<(), Errno> {
        let rebuildable = !self.poisoned
            && self.pins.is_empty()
            && self.device_pins.is_empty()
            && self.operations.is_empty()
            && self
                .images
                .values()
                .all(|image| image.source_live && !image.stopping && image.pause.is_none())
            && self.replicas.values().all(|member| member.exposure == Exposure::Exposed && member.pause.is_none());
        if !rebuildable {
            return Err(Errno::ENOTSUP);
        }
        let images = &self.images;
        self.replicas.try_for_each_mut_entry(|_, member| {
            let image = images.get(&member.image).ok_or(Errno::ESRCH)?;
            let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
            wait_queue::forget(memory, root, member.scratch.ok_or(Errno::EIO)?.address())?;
            member.pending_completions = 0;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle_tests::running;
    use super::*;

    #[test]
    fn a_restore_forgets_the_worker_and_the_calls_of_a_running_replica() {
        let (_groups, mut storage, mut memory, admission) = running();
        storage.retain_completion(admission).unwrap();
        storage.restored(&mut memory).unwrap();
        assert_eq!(storage.completion_count(admission).unwrap(), 0);
    }

    #[test]
    fn a_restore_refuses_a_backing_with_a_native_wait() {
        let (_groups, mut storage, mut memory, admission) = running();
        storage.insert_native_pin(admission, PAGE).unwrap();
        assert_eq!(storage.restored(&mut memory), Err(Errno::ENOTSUP));
    }
}
