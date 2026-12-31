use super::*;
use crate::memory_group::wait_queue;

impl Storage {
    /// The host says that every Worker of this image is gone. `EAGAIN` while
    /// a thread of it is being made: that launch gives its part back first.
    pub(crate) fn withdraw_workers(
        &mut self,
        memory: &mut impl PhysicalMemory,
        root: GroupAdmission,
    ) -> Result<(), Errno> {
        let key = self.owned(root)?.image;
        self.request_image_stop(memory, root, None)?;
        if self.replicas.values().any(|member| member.image == key && member.exposure == Exposure::Prepared) {
            return Err(Errno::EAGAIN);
        }
        loop {
            let left = self.replicas.values().find(|member| member.image == key && member.exposure != Exposure::Stopped);
            let Some(left) = left.map(|member| member.admission) else { break };
            self.note_quiescent(memory, left)?;
        }
        // One that the engine ended while it waited left its queue entry.
        let root_address = self.images.get(&key).ok_or(Errno::ESRCH)?.allocation.ok_or(Errno::EIO)?.controls.address();
        for member in self.replicas.values().filter(|member| member.image == key) {
            wait_queue::recycle(memory, root_address, member.scratch.ok_or(Errno::EIO)?.address())?;
        }
        self.revoke_source(memory, root)
    }

    /// Mark every frame `key` holds or names in `selected`. With `marked`,
    /// a frame named with `COPY_ON_WRITE` goes there instead: it is in
    /// copy-on-write custody, not the image's own.
    pub(super) fn image_pages(
        &self,
        memory: &impl PhysicalMemory,
        key: ImageKey,
        selected: &mut [bool],
        stable: bool,
        mut marked: Option<&mut [bool]>,
    ) -> Result<(), Errno> {
        let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
        let controls = image.allocation.ok_or(Errno::EIO)?.controls;
        let mut physical_pages = 0;
        let mut mark = |page: u32| -> Result<(), Errno> {
            if page == 0 || page as usize >= selected.len() {
                return Err(Errno::EIO);
            }
            // A live peer can grow during its atomic scan. Earlier frames stay
            // in bounds; refresh the extent before accepting any later frame.
            if page >= physical_pages {
                physical_pages = memory.current_pages()?;
                if page >= physical_pages {
                    return Err(Errno::EIO);
                }
            }
            selected[page as usize] = true;
            Ok(())
        };
        for page in controls.first..controls.first + controls.pages {
            mark(page)?;
        }
        for page in image.payload.iter().copied() {
            mark(page)?;
        }
        let extent = memory.atomic_load(controls.address())?;
        // A corrupted guest header cannot redefine the layout whose frames
        // this Rust owner is about to return to the shared allocator.
        if extent > image.layout.maximum_pages
            || memory.atomic_load(controls.address() + 4)? != image.layout.maximum_pages
            || memory.atomic_load(controls.address() + 8)? != image.layout.scratch_bytes
        {
            return Err(Errno::EIO);
        }
        super::super::physical::visit_nonzero(memory,
            controls.address() + layout::ROOT_HEADER_BYTES, image.layout.maximum_pages, |at, entry| {
                if entry & 0xfff8 != 0 || stable && at >= extent { return Err(Errno::EIO); }
                match marked.as_deref_mut() {
                    Some(marked) if entry & COPY_ON_WRITE != 0 => {
                        *marked.get_mut((entry >> 16) as usize).ok_or(Errno::EIO)? = true;
                        Ok(())
                    }
                    _ => mark(entry >> 16),
                }
            })?;
        for (_, replica) in self.replicas.iter() {
            if replica.image != key {
                continue;
            }
            let extent = replica.scratch.ok_or(Errno::EIO)?;
            for page in extent.first..extent.first + extent.pages {
                mark(page)?;
            }
        }
        Ok(())
    }

    /// No page set comes from TypeScript. The kernel derives the complete set
    /// from its frame records and stable PTEs, then checks every remaining pin.
    ///
    /// Exit, the exec of a new generation and a contained image all end
    /// here. Each copy-on-write frame the table names loses this image's
    /// one share; a frame it was the last sharer of returns with its own
    /// pages, in the same pool transaction.
    pub(crate) fn release_stopped_image(
        &mut self,
        memory: &mut impl PhysicalMemory,
        admission: GroupAdmission,
    ) -> Result<u32, Errno> {
        let key = self.owned(admission)?.image;
        let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
        if self.poisoned
            || image.source_live
            || !image.exposed
            || image.pause.is_some()
            || image.mapping.is_some()
            || self.image_has_operations(key)
            || self.replicas.values().any(|replica| replica.image == key && replica.pending_completions != 0)
            || self.pins.values().any(|pin| pin.image == key)
            || self.device_pins.values().any(|pin| pin.image == key)
            || self
                .replicas
                .values()
                .any(|replica| replica.image == key && replica.exposure != Exposure::Stopped)
        {
            return Err(Errno::EAGAIN);
        }
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        // Admit scratch before acquiring guest-shared locks. If memory is
        // tight, retaining the owner is safer than dropping its allocation.
        let mut owned = IoBuffer::try_filled(self.maximum_pages as usize, false)?;
        let mut marked = IoBuffer::try_filled(self.maximum_pages as usize, false)?;
        let mut peer = IoBuffer::try_filled(self.maximum_pages as usize, false)?;
        let mut pages = IoBuffer::try_with_capacity(self.maximum_pages as usize)?;
        let mut shares = IoBuffer::try_with_capacity(self.maximum_pages as usize)?;
        if memory.atomic_compare_exchange(root + layout::ROOT_GROW_LOCK, 0, 1)? != 0 {
            return Err(Errno::EAGAIN);
        }
        let prepared = (|| {
            self.image_pages(memory, key, &mut owned, true, Some(&mut marked))?;
            let payload = &self.images.get(&key).unwrap().payload;
            // Custody is exclusive: a private frame of this image is never
            // in copy-on-write custody, nor named by it with the bit.
            if payload.iter().any(|page| {
                self.cow_shares[*page as usize] != 0 || marked[*page as usize]
            }) {
                return Err(Errno::EIO);
            }
            // A share deferred to a grace epoch has passed it: every task of
            // this image is stopped and contained. It drops with the shares
            // the table names; the table no longer names its frame.
            for (frame, _) in self.images.get(&key).unwrap().deferred.iter() {
                let seen = marked.get_mut(*frame as usize).ok_or(Errno::EIO)?;
                if *seen {
                    return Err(Errno::EIO);
                }
                *seen = true;
            }
            for (id, _) in self.images.get(&key).unwrap().objects.iter() {
                let object = self.objects.get(id).ok_or(Errno::EIO)?;
                if !object.images.contains_key(&key) || !object.committed {
                    return Err(Errno::EIO);
                }
                for at in 0..object.pages.byte_length() / PAGE as usize {
                    let page = object.pages.page(at)?;
                    if payload.contains(&page) || marked[page as usize] {
                        return Err(Errno::EIO);
                    }
                    owned[page as usize] = false;
                }
            }
            // This image's share in each marked frame is dropped below. A
            // frame it is the last sharer of is returned with its own pages,
            // so it joins every overlap and pin check. Other marked frames
            // stay charged in custody for their remaining sharers.
            for (page, named) in marked.iter().enumerate() {
                if *named {
                    shares.push(page as u32);
                    owned[page] |= self.cow_shares[page] == 1;
                }
            }
            for (other, _) in self.images.iter() {
                if *other == key {
                    continue;
                }
                peer.fill(false);
                self.image_pages(memory, *other, &mut peer, false, None)?;
                // Shared pages stay with their object owner. The remaining
                // private/control set must not overlap any peer image.
                if owned.iter().zip(peer.iter()).any(|(a, b)| *a && *b) {
                    return Err(Errno::EIO);
                }
            }
            let mut pinned = false;
            wait_queue::visit_pins(memory, |wait_root, _, address| {
                if wait_root == root || owned.get((address / PAGE) as usize) == Some(&true) {
                    pinned = true;
                }
            })?;
            if pinned
                || self
                    .pins
                    .values()
                    .any(|pin| owned.get((pin.address / PAGE) as usize) == Some(&true))
                || owned
                    .iter()
                    .enumerate()
                    .any(|(page, used)| *used && self.device_pinned(page as u32))
            {
                return Err(Errno::EAGAIN);
            }
            for (page, used) in owned.iter().enumerate() {
                // Frames freed by the share drop are added by it.
                if *used && !marked[page] {
                    pages.push(page as u32);
                }
            }
            Ok(())
        })();
        // Never unlock after freeing the root: another allocator may already
        // own and have initialized the same physical page.
        memory.atomic_store(root + layout::ROOT_GROW_LOCK, 0)?;
        memory.atomic_notify(root + layout::ROOT_GROW_LOCK, 1)?;
        prepared?;
        let released = self.drop_copy_on_write_shares(memory, key, shares.iter().copied(), &pages, |memory| {
            // A queue lock becoming busy is a retry, never retirement proof.
            let mut pinned = false;
            // The generic adapter below keeps this scan within the same
            // pool transaction without exporting any release-page authority.
            wait_queue::visit_pins(memory, |wait_root, _, address| {
                if wait_root == root || owned.get((address / PAGE) as usize) == Some(&true) {
                    pinned = true;
                }
            })?;
            Ok(!pinned)
        })?;
        self.replicas.retain(|_, member| member.image != key);
        crate::memory_group::note_storage_released();
        self.deferred_shares -= self.images.get(&key).unwrap().deferred.len() as u32;
        for (id, _) in self.images.get(&key).unwrap().objects.iter() {
            self.objects
                .get_mut(id)
                .ok_or(Errno::EIO)?
                .images
                .remove(&key);
        }
        self.images.remove(&key);
        crate::memory_group::note_storage_released();
        Ok(released)
    }
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle_tests::{allocated, custody, entry, fork_published, retire, running};
    use super::*;

    /// A parent with private pages 2-3 holding `OLD` and `UNTOUCHED`, and
    /// the pool's allocation count before its fork.
    fn grown() -> (crate::memory_group::MemoryGroups, Storage, crate::memory_group::physical::tests::Memory, GroupAdmission, u32) {
        let (groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, OLD).unwrap();
        super::super::lifecycle_tests::pass_safe_points(&mut storage, &mut memory);
        storage.write_execution_word(&mut memory, parent, 3 * PAGE + 8, UNTOUCHED).unwrap();
        super::super::lifecycle_tests::pass_safe_points(&mut storage, &mut memory);
        let before = allocated(&mut storage, &mut memory);
        (groups, storage, memory, parent, before)
    }
    const OLD: u32 = 0x0bad_f00d;
    const UNTOUCHED: u32 = 0x5eed_cafe;

    #[test]
    fn exited_child_drops_its_share() {
        let (mut groups, mut storage, mut memory, parent, _) = grown();
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        let frames = [2, 3].map(|page| entry(&storage, &memory, parent, page) >> 16);
        for frame in frames {
            assert_eq!(storage.cow_shares[frame as usize], 2);
        }
        let forked = allocated(&mut storage, &mut memory);
        // The child's control page, two scratch pages and two observed
        // copies return; the frames it shared stay with the parent.
        assert_eq!(retire(&mut storage, &mut memory, child), Ok(5));
        assert_eq!(allocated(&mut storage, &mut memory), forked - 5);
        for (page, frame) in [2, 3].into_iter().zip(frames) {
            assert_eq!(storage.cow_shares[frame as usize], 1);
            assert_eq!(entry(&storage, &memory, parent, page), frame * PAGE | 3 | COPY_ON_WRITE);
        }
        // The parent is the sole sharer: its write takes the frame in place.
        let exited = allocated(&mut storage, &mut memory);
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, 0x7777).unwrap();
        super::super::lifecycle_tests::pass_safe_points(&mut storage, &mut memory);
        assert_eq!(allocated(&mut storage, &mut memory), exited);
        assert_eq!(entry(&storage, &memory, parent, 2), frames[0] * PAGE | 3);
        assert_eq!(storage.cow_shares[frames[0] as usize], 0);
        assert_eq!(storage.execution_word(&memory, parent, 2 * PAGE), Ok(0x7777));
    }

    #[test]
    fn parent_exits_first_and_child_keeps_its_bytes() {
        let (mut groups, mut storage, mut memory, parent, before) = grown();
        // Retiring the unforked parent would return everything but the
        // pool's own bitmap page.
        let parent_pages = before - 1;
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        let frames = [2, 3].map(|page| entry(&storage, &memory, child, page) >> 16);
        // No peer-overlap EIO for the frames the child still names; they
        // stay charged in custody with the child as their only sharer.
        assert_eq!(retire(&mut storage, &mut memory, parent), Ok(parent_pages - 2));
        for frame in frames {
            assert_eq!(storage.cow_shares[frame as usize], 1);
        }
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE), Ok(OLD));
        assert_eq!(storage.execution_word(&memory, child, 3 * PAGE + 8), Ok(UNTOUCHED));
        // The child's exit frees each shared frame exactly once: the pool
        // refuses a second release of a free page.
        let child_pages = allocated(&mut storage, &mut memory) - 1;
        assert_eq!(retire(&mut storage, &mut memory, child), Ok(child_pages));
        assert_eq!(allocated(&mut storage, &mut memory), before - parent_pages);
        assert!(storage.cow_shares.iter().all(|sharers| *sharers == 0));
        assert!(storage.empty());
    }

    #[test]
    fn exec_drops_every_share() {
        // Exec retires the previous generation's image through the same
        // release as exit; the replacement is a fresh image.
        let (mut groups, mut storage, mut memory, parent, _) = grown();
        // Page 4 names page 2's frame too: one share for two entries.
        let root = storage.descriptor(parent).unwrap().root;
        let alias = entry(&storage, &memory, parent, 2);
        memory.atomic_store(root, 5).unwrap();
        memory.atomic_store(root + layout::ROOT_HEADER_BYTES + 4 * 4, alias).unwrap();
        let first = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        let second = fork_published(&mut groups, &mut storage, &mut memory, parent, 102);
        let [two, three] = [2, 3].map(|page| entry(&storage, &memory, first, page) >> 16);
        assert_eq!(entry(&storage, &memory, first, 4) >> 16, two);
        assert_eq!([storage.cow_shares[two as usize], storage.cow_shares[three as usize]], [3, 3]);
        // The parent breaks page 3, so the children are its last sharers.
        storage.write_execution_word(&mut memory, parent, 3 * PAGE, 1).unwrap();
        super::super::lifecycle_tests::pass_safe_points(&mut storage, &mut memory);
        assert_eq!(storage.cow_shares[three as usize], 2);
        let image = |admission: GroupAdmission| ImageKey {
            pid: admission.record().pid,
            generation: admission.record().generation,
        };
        let replacement = groups.prepare_image(parent.group(), 101, 2).unwrap();
        storage
            .prepare_image(&mut memory, replacement, ImageLayout {
                initial_pages: 1,
                maximum_pages: 32,
                scratch_bytes: PAGE,
            })
            .unwrap();
        let held = allocated(&mut storage, &mut memory);
        assert_eq!(retire(&mut storage, &mut memory, first), Ok(5));
        assert!(!storage.images.contains_key(&image(first)));
        assert_eq!(allocated(&mut storage, &mut memory), held - 5);
        assert_eq!([storage.cow_shares[two as usize], storage.cow_shares[three as usize]], [2, 1]);
        // The last sharer of page 3's frame execs: the frame is free again.
        assert_eq!(retire(&mut storage, &mut memory, second), Ok(6));
        assert_eq!(allocated(&mut storage, &mut memory), held - 11);
        assert_eq!([storage.cow_shares[two as usize], storage.cow_shares[three as usize]], [1, 0]);
        assert_eq!(entry(&storage, &memory, parent, 4), two * PAGE | 3 | COPY_ON_WRITE);
        let _ = replacement;
    }

    #[test]
    fn a_contained_child_drops_its_shares_when_it_retires() {
        let (mut groups, mut storage, mut memory, parent, _) = grown();
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        let frame = entry(&storage, &memory, parent, 2) >> 16;
        let slot = storage.descriptor(child).unwrap().root + layout::ROOT_HEADER_BYTES + 2 * 4;
        // Containment stops the child but frees nothing: its Worker may still
        // read the frames until a stop fact proves otherwise.
        storage.quarantine_image(&mut memory, child).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 2);
        assert_eq!(memory.atomic_load(slot), Ok(frame * PAGE | 3 | COPY_ON_WRITE));
        storage.note_quiescent(&mut memory, child).unwrap();
        storage.release_stopped_image(&mut memory, child).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 1);
    }

    #[test]
    fn a_failed_retirement_keeps_every_share() {
        let (mut groups, mut storage, mut memory, parent, _) = grown();
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        let frame = entry(&storage, &memory, parent, 2) >> 16;
        // The child is the last sharer of page 2's frame.
        storage.write_execution_word(&mut memory, parent, 2 * PAGE, 1).unwrap();
        super::super::lifecycle_tests::pass_safe_points(&mut storage, &mut memory);
        let held = [custody(&storage, &memory, parent), custody(&storage, &memory, child)];
        let before = allocated(&mut storage, &mut memory);
        storage.note_quiescent(&mut memory, child).unwrap();
        storage.revoke_source(&mut memory, child).unwrap();
        // A busy pool refuses the one transaction; nothing changes.
        memory.atomic_store(layout::CONTROL, 1).unwrap();
        assert_eq!(storage.release_stopped_image(&mut memory, child), Err(Errno::EAGAIN));
        memory.atomic_store(layout::CONTROL, 0).unwrap();
        assert_eq!([custody(&storage, &memory, parent), custody(&storage, &memory, child)], held);
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(storage.cow_shares[frame as usize], 1);
        storage.release_stopped_image(&mut memory, child).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 0);
    }

    #[test]
    fn a_private_frame_in_custody_is_corruption_not_a_leak() {
        let (mut groups, mut storage, mut memory, parent, _) = grown();
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        let frame = entry(&storage, &memory, child, 2) >> 16;
        let key = storage.owned(child).unwrap().image;
        storage.images.get_mut(&key).unwrap().payload.try_push(frame).unwrap();
        storage.note_quiescent(&mut memory, child).unwrap();
        storage.revoke_source(&mut memory, child).unwrap();
        let before = allocated(&mut storage, &mut memory);
        assert_eq!(storage.release_stopped_image(&mut memory, child), Err(Errno::EIO));
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(storage.cow_shares[frame as usize], 2);
    }
}
