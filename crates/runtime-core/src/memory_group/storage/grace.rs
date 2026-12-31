//! Copy-on-write grace.
//!
//! A break that copies rewrites only the breaking image's entries, under its
//! root lock, and parks none of its tasks. Another task of that image may
//! have translated an address through the old entry just before the
//! rewrite, and it reads through that translation for the rest of the
//! access: one load, or a whole bulk copy. If the image dropped its share at
//! once, the other sharer could take the old frame in place and write it, or
//! the frame could be freed and reused by another image, and that access
//! would read bytes that are not this image's.
//!
//! So the breaking image keeps its share of the old frame, still counted in
//! custody, until each of its other tasks has been somewhere it holds no
//! translation: a safe point, a parked pause, or a wait in the group's
//! queue. Until then another sharer sees two shares and copies instead of
//! taking the frame, and the frame is not freed. Writes were never at risk:
//! a store, wait or notify never translates through a marked entry.
//!
//! A running task is asked with a grace request: `REPLICA_REQUEST` with
//! `REPLICA_REQUEST_GRACE` set. The SDK checkpoint acknowledges it and runs
//! on; it does not park. Grace and pause epochs come from one counter, so a
//! later acknowledgement of either kind covers an earlier grace.
//!
//! Nothing wakes the kernel when the last task acknowledges. Deferred shares
//! settle before every break, growth and mapping allocation, when an image
//! resumes, and when an image retires. A grouped break or growth that finds
//! no free frame while a pending grace would free one retries instead of
//! failing.
use super::*;
use crate::memory_group::wait_queue::{self, WaitState};

const GRACE: u32 = layout::REPLICA_REQUEST_GRACE;

/// What a copying break reserved before rewriting its entries, so that
/// deciding the old frame's share afterwards cannot fail.
pub(super) struct BreakGrace {
    owing: IoBuffer<u64>,
    epoch: u32,
}

impl Storage {
    /// The next pause or grace epoch, not yet consumed. Bit 31 marks a grace
    /// request, so an epoch must stay below it.
    pub(super) fn peek_epoch(&self) -> Result<u32, Errno> {
        u32::try_from(self.next_epoch)
            .ok()
            .filter(|epoch| *epoch != 0 && epoch & GRACE == 0)
            .ok_or(Errno::EOVERFLOW)
    }

    /// Reserve what [`Self::share_after_break`] needs, before the rewrite.
    pub(super) fn reserve_break_grace(&mut self, key: ImageKey) -> Result<BreakGrace, Errno> {
        let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
        let epoch = match image.pause {
            Some(epoch) => epoch,
            None => self.peek_epoch()?,
        };
        let owing = IoBuffer::try_with_capacity(image.replicas.len())?;
        self.images.get_mut(&key).unwrap().deferred.try_reserve(1)?;
        Ok(BreakGrace { owing, epoch })
    }

    /// After a copying break rewrote every entry of `key` that named `frame`,
    /// held `sharers` shares, drop the image's share at once if no other
    /// task of it can hold a translation through the old entries, or defer
    /// it to a grace epoch. `exempt` is the task that asked for the break: it
    /// waits for the answer and translates again afterwards.
    ///
    /// Infallible: a task whose state cannot be read is taken to owe. Returns
    /// false if a grace request could not be stored; that task still owes,
    /// so the share stays deferred, and the caller contains the image.
    pub(super) fn share_after_break(&mut self, memory: &mut impl PhysicalMemory,
        key: ImageKey, frame: u32, sharers: u32, exempt: Option<u64>, mut grace: BreakGrace,
    ) -> bool {
        let image = self.images.get(&key).unwrap();
        let root = image.allocation.map(|allocation| allocation.controls.address());
        let paused = image.pause;
        for (serial, _) in image.replicas.iter() {
            if Some(*serial) == exempt {
                continue;
            }
            let quiescent = self.replicas.get(serial).is_some_and(|member| {
                member.exposure == Exposure::Prepared
                    || root.is_some_and(|root| quiescent_now(memory, root, member, paused))
            });
            if !quiescent {
                grace.owing.push(*serial);
            }
        }
        if grace.owing.is_empty() {
            self.cow_shares.set(frame as usize, sharers - 1);
            return true;
        }
        let epoch = grace.epoch;
        let image = self.images.get_mut(&key).unwrap();
        image.deferred.push((frame, epoch));
        let post = image.source_live && !image.stopping && paused.is_none();
        if paused.is_none() {
            self.next_epoch += 1;
        }
        self.deferred_shares += 1;
        let mut stored = true;
        for serial in grace.owing.iter() {
            let member = self.replicas.get_mut(serial).unwrap();
            member.grace = member.grace.max(epoch);
            if post && member.exposure == Exposure::Exposed {
                stored &= member.scratch.is_some_and(|scratch| post_grace(memory, scratch.address(), epoch));
            }
        }
        stored
    }

    /// Drop every deferred share whose grace epoch all of its image's owing
    /// tasks have passed. A frame left with no share returns to the pool.
    pub(super) fn settle_grace(&mut self, memory: &mut impl PhysicalMemory) -> Result<(), Errno> {
        if self.deferred_shares == 0 {
            return Ok(());
        }
        let mut keys = IoBuffer::try_with_capacity(self.images.len())?;
        for (key, image) in self.images.iter() {
            if !image.deferred.is_empty() {
                keys.push(*key);
            }
        }
        for key in keys.iter() {
            self.settle_image_grace(memory, *key)?;
        }
        Ok(())
    }

    fn settle_image_grace(&mut self, memory: &mut impl PhysicalMemory, key: ImageKey) -> Result<(), Errno> {
        let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        // The lowest acknowledgement of a task that still owes: every share
        // deferred at or below it has been passed by every task.
        let mut floor = u32::MAX;
        for (serial, _) in image.replicas.iter() {
            let member = self.replicas.get_mut(serial).ok_or(Errno::EIO)?;
            if member.grace == 0 {
                continue;
            }
            let acknowledged = member.scratch.map_or(0, |scratch| {
                memory.atomic_load(scratch.address() + layout::REPLICA_ACK).unwrap_or(0) & !GRACE
            });
            if acknowledged >= member.grace || quiescent_now(memory, root, member, None) {
                member.grace = 0;
            } else {
                floor = floor.min(acknowledged);
            }
        }
        let image = self.images.get(&key).unwrap();
        let passed = image.deferred.iter().filter(|(_, epoch)| *epoch <= floor).count();
        if passed == 0 {
            return Ok(());
        }
        let mut freed = IoBuffer::try_with_capacity(passed)?;
        for (frame, _) in image.deferred.iter().filter(|(_, epoch)| *epoch <= floor) {
            match self.cow_shares[*frame as usize] {
                0 => return Err(Errno::EIO),
                1 => freed.push(*frame),
                _ => {}
            }
        }
        freed.sort_unstable();
        // One image holds at most one share of a frame.
        if freed.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Errno::EIO);
        }
        if !freed.is_empty() {
            self.pool()?.release_checked(memory, &freed, |_| Ok(true))?;
        }
        let (images, cow_shares) = (&mut self.images, &mut self.cow_shares);
        images.get_mut(&key).unwrap().deferred.retain(|(frame, epoch)| {
            if *epoch > floor {
                return true;
            }
            cow_shares.set(*frame as usize, cow_shares[*frame as usize] - 1);
            false
        });
        self.deferred_shares -= passed as u32;
        Ok(())
    }

    /// After `key` resumes from a pause, ask again each task that owes grace
    /// and has not passed it: a pause cancelled before every task parked
    /// cleared the request it would have acknowledged.
    pub(super) fn repost_grace(&mut self, memory: &mut impl PhysicalMemory, key: ImageKey) -> Result<(), Errno> {
        let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
        if image.deferred.is_empty() || !image.source_live || image.stopping || image.pause.is_some() {
            return Ok(());
        }
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let epoch = self.peek_epoch()?;
        let mut posted = false;
        let image = self.images.get(&key).unwrap();
        for (serial, _) in image.replicas.iter() {
            let member = self.replicas.get_mut(serial).ok_or(Errno::EIO)?;
            if member.grace == 0 || member.exposure != Exposure::Exposed {
                continue;
            }
            let control = member.scratch.ok_or(Errno::EIO)?.address();
            let acknowledged = memory.atomic_load(control + layout::REPLICA_ACK)? & !GRACE;
            if acknowledged >= member.grace || quiescent_now(memory, root, member, None) {
                member.grace = 0;
                continue;
            }
            if !post_grace(memory, control, epoch) {
                return Err(Errno::EIO);
            }
            member.grace = epoch;
            posted = true;
        }
        if posted {
            self.next_epoch += 1;
        }
        Ok(())
    }

    /// Whether a frame the pool lacks may come back once a pending grace
    /// passes: some deferred frame has no share but deferred ones.
    pub(super) fn grace_could_free(&self) -> bool {
        self.deferred_shares != 0
            && self.images.values().flat_map(|image| image.deferred.iter()).any(|(frame, _)| {
                let deferred = self
                    .images
                    .values()
                    .flat_map(|image| image.deferred.iter())
                    .filter(|(other, _)| other == frame)
                    .count();
                self.cow_shares[*frame as usize] as usize == deferred
            })
    }
}

/// Whether `member` holds no translation now: parked for the pause `paused`,
/// or registered in the group's wait queue. A busy queue lock or an
/// unreadable word answers no.
fn quiescent_now(memory: &mut impl PhysicalMemory, root: u32, member: &Replica, paused: Option<u32>) -> bool {
    let Some(scratch) = member.scratch else { return false };
    let control = scratch.address();
    if paused.is_some_and(|epoch| memory.atomic_load(control + layout::REPLICA_ACK) == Ok(epoch)) {
        return true;
    }
    matches!(wait_queue::inspect(memory, root, control), Ok(WaitState::Waiting | WaitState::Returning))
}

/// Ask a running task for grace `epoch`. The request is published before the
/// idle word is cleared: a task that clears an older grace request restores
/// idle and then rereads the request, so it cannot hide this one.
fn post_grace(memory: &mut impl PhysicalMemory, control: u32, epoch: u32) -> bool {
    memory.atomic_load(control + layout::REPLICA_RUN) != Ok(1)
        || memory.atomic_store(control + layout::REPLICA_REQUEST, epoch | GRACE).is_ok()
            && memory.atomic_store(control + layout::REPLICA_CHECKPOINT_IDLE, 0).is_ok()
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle_tests::{allocated, entry, fork_published, pass_safe_points, retire, running};
    use super::*;
    use crate::memory_group::{physical::tests::Memory, MemoryGroups};

    const OLD: u32 = 0x0bad_f00d;

    /// A parent with private pages 2-3 and `OLD` on page 2, forked once:
    /// both pages are shared copy-on-write by two single-task images.
    fn forked() -> (MemoryGroups, Storage, Memory, GroupAdmission, GroupAdmission) {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, OLD).unwrap();
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        (groups, storage, memory, parent, child)
    }

    /// A second running task in `admission`'s image.
    fn sibling(groups: &mut MemoryGroups, storage: &mut Storage, memory: &mut Memory,
        admission: GroupAdmission,
    ) -> GroupAdmission {
        let thread = groups.prepare_thread(admission, 300).unwrap();
        storage.prepare_thread(memory, thread).unwrap();
        groups.start(thread).unwrap();
        storage.publish(thread).unwrap();
        thread
    }

    fn control(storage: &Storage, admission: GroupAdmission) -> u32 {
        storage.descriptor(admission).unwrap().replica
    }

    fn request(storage: &Storage, memory: &Memory, admission: GroupAdmission) -> u32 {
        memory.atomic_load(control(storage, admission) + layout::REPLICA_REQUEST).unwrap()
    }

    /// One task passes a safe point, as the SDK checkpoint does.
    fn pass(storage: &Storage, memory: &mut Memory, admission: GroupAdmission) {
        let replica = control(storage, admission);
        let request = memory.atomic_load(replica + layout::REPLICA_REQUEST).unwrap();
        memory.atomic_store(replica + layout::REPLICA_ACK, request).unwrap();
        memory.atomic_store(replica + layout::REPLICA_REQUEST, 0).unwrap();
        memory.atomic_store(replica + layout::REPLICA_CHECKPOINT_IDLE, 1).unwrap();
    }

    #[test]
    fn a_copy_keeps_the_writers_share_until_its_task_passes_a_safe_point() {
        let (_groups, mut storage, mut memory, parent, child) = forked();
        let frame = entry(&storage, &memory, parent, 2) >> 16;
        let before = allocated(&mut storage, &mut memory);
        // A kernel write into the child, whose task is running.
        storage.write_execution_word(&mut memory, child, 2 * PAGE, 0x600d).unwrap();
        assert_ne!(entry(&storage, &memory, child, 2) >> 16, frame);
        assert_eq!(storage.cow_shares[frame as usize], 2);
        assert_ne!(request(&storage, &memory, child) & GRACE, 0);
        let idle = control(&storage, child) + layout::REPLICA_CHECKPOINT_IDLE;
        assert_eq!(memory.atomic_load(idle), Ok(0));
        // So the parent, which would otherwise be the sole sharer, copies
        // too instead of taking the frame in place.
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, 0x7777).unwrap();
        assert_ne!(entry(&storage, &memory, parent, 2) >> 16, frame);
        assert_eq!(storage.cow_shares[frame as usize], 2);
        assert_eq!(allocated(&mut storage, &mut memory), before + 2);
        let mut word = [0; 4];
        memory.read(frame * PAGE, &mut word).unwrap();
        assert_eq!(u32::from_le_bytes(word), OLD);
        // Once both tasks pass a safe point, both shares drop and the old
        // frame returns to the pool.
        pass_safe_points(&mut storage, &mut memory);
        assert_eq!(storage.cow_shares[frame as usize], 0);
        assert_eq!(storage.deferred_shares, 0);
        assert_eq!(allocated(&mut storage, &mut memory), before + 1);
        assert_eq!(memory.atomic_load(idle), Ok(1));
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE), Ok(0x600d));
        assert_eq!(storage.execution_word(&memory, parent, 2 * PAGE), Ok(0x7777));
    }

    #[test]
    fn the_task_that_asks_for_a_break_owes_no_grace() {
        let (_groups, mut storage, mut memory, parent, child) = forked();
        let frame = entry(&storage, &memory, parent, 2) >> 16;
        storage.break_copy_on_write_for_guest(&mut memory, child, 2 * PAGE).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 1);
        assert_eq!(request(&storage, &memory, child), 0);
        assert_eq!(storage.deferred_shares, 0);
    }

    #[test]
    fn a_running_sibling_owes_grace_and_an_older_acknowledgement_covers_only_older_shares() {
        let (mut groups, mut storage, mut memory, _parent, child) = forked();
        let thread = sibling(&mut groups, &mut storage, &mut memory, child);
        let [two, three] = [2, 3].map(|page| entry(&storage, &memory, child, page) >> 16);
        storage.break_copy_on_write_for_guest(&mut memory, child, 2 * PAGE).unwrap();
        assert_eq!(storage.cow_shares[two as usize], 2);
        assert_eq!(request(&storage, &memory, child), 0);
        let first = request(&storage, &memory, thread);
        assert_ne!(first & GRACE, 0);
        pass(&storage, &mut memory, thread);
        // The next break settles the first share, then asks again.
        storage.break_copy_on_write_for_guest(&mut memory, child, 3 * PAGE).unwrap();
        assert_eq!(storage.cow_shares[two as usize], 1);
        assert_eq!(storage.cow_shares[three as usize], 2);
        let second = request(&storage, &memory, thread);
        assert!(second & !GRACE > first & !GRACE);
        // The sibling's acknowledgement of the first request does not pass
        // the second.
        storage.settle_grace(&mut memory).unwrap();
        assert_eq!(storage.cow_shares[three as usize], 2);
        pass(&storage, &mut memory, thread);
        storage.settle_grace(&mut memory).unwrap();
        assert_eq!(storage.cow_shares[three as usize], 1);
        assert_eq!(storage.deferred_shares, 0);
    }

    #[test]
    fn a_parked_task_owes_nothing() {
        let (mut groups, mut storage, mut memory, _parent, child) = forked();
        let thread = sibling(&mut groups, &mut storage, &mut memory, child);
        let two = entry(&storage, &memory, child, 2) >> 16;
        let epoch = storage.begin_image_pause(&mut memory, child).unwrap();
        for admission in [child, thread] {
            memory.atomic_store(control(&storage, admission) + layout::REPLICA_ACK, epoch).unwrap();
        }
        storage.write_execution_word(&mut memory, child, 2 * PAGE, 1).unwrap();
        assert_eq!(storage.cow_shares[two as usize], 1);
        assert_eq!(storage.deferred_shares, 0);
        storage.resume_image(&mut memory, child, epoch).unwrap();
        assert_eq!(request(&storage, &memory, thread), 0);
    }

    #[test]
    fn a_pause_cancelled_before_a_sibling_parked_asks_it_again() {
        let (mut groups, mut storage, mut memory, _parent, child) = forked();
        let thread = sibling(&mut groups, &mut storage, &mut memory, child);
        let two = entry(&storage, &memory, child, 2) >> 16;
        storage.break_copy_on_write_for_guest(&mut memory, child, 2 * PAGE).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, child).unwrap();
        assert_eq!(request(&storage, &memory, thread), epoch);
        // The pause ends before the sibling parks or acknowledges it.
        storage.resume_image(&mut memory, child, epoch).unwrap();
        let again = request(&storage, &memory, thread);
        assert_ne!(again & GRACE, 0);
        assert!(again & !GRACE > epoch);
        let idle = control(&storage, thread) + layout::REPLICA_CHECKPOINT_IDLE;
        assert_eq!(memory.atomic_load(idle), Ok(0));
        assert_eq!(storage.cow_shares[two as usize], 2);
        pass(&storage, &mut memory, thread);
        storage.settle_grace(&mut memory).unwrap();
        assert_eq!(storage.cow_shares[two as usize], 1);
    }

    #[test]
    fn retirement_drops_a_deferred_share() {
        let (_groups, mut storage, mut memory, parent, child) = forked();
        let frame = entry(&storage, &memory, parent, 2) >> 16;
        storage.write_execution_word(&mut memory, child, 2 * PAGE, 1).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 2);
        retire(&mut storage, &mut memory, child).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 1);
        assert_eq!(storage.deferred_shares, 0);
        // The parent, now the last sharer, takes the frame in place.
        let before = allocated(&mut storage, &mut memory);
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, 2).unwrap();
        assert_eq!(entry(&storage, &memory, parent, 2) >> 16, frame);
        assert_eq!(allocated(&mut storage, &mut memory), before);
    }

    #[test]
    fn guest_requests_short_of_frames_wait_for_a_grace_that_would_free_one() {
        let (_groups, mut storage, mut memory, parent, child) = forked();
        let two = entry(&storage, &memory, parent, 2) >> 16;
        // Both images break page 2 while their tasks run: nobody names the
        // old frame, but both shares wait for grace.
        storage.write_execution_word(&mut memory, child, 2 * PAGE, 1).unwrap();
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, 2).unwrap();
        assert_eq!(storage.cow_shares[two as usize], 2);
        assert!(storage.grace_could_free());
        memory.refuse_growth = true;
        assert_eq!(storage.break_copy_on_write_for_guest(&mut memory, child, 3 * PAGE), Err(Errno::EAGAIN));
        assert_eq!(storage.grow_private(&mut memory, parent, 1), Err(Errno::EAGAIN));
        // A kernel-side break has no retry: it refuses as before.
        assert_eq!(storage.break_copy_on_write(&mut memory, child, 3 * PAGE), Err(Errno::ENOMEM));
        pass_safe_points(&mut storage, &mut memory);
        assert_eq!(storage.cow_shares[two as usize], 0);
        assert!(!storage.grace_could_free());
        // The retry gets the frame the grace freed.
        storage.break_copy_on_write_for_guest(&mut memory, child, 3 * PAGE).unwrap();
        assert_eq!(entry(&storage, &memory, child, 3) >> 16, two);
    }
}
