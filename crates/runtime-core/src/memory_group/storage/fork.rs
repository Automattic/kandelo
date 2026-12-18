//! Fork aliases unobserved private frames copy-on-write and copies observed
//! ones in the kernel. Pointers stay virtual; shared objects retain the same
//! physical pages and their exact ownership.
use super::*;
use crate::memory_group::wait_queue;
use wasm_posix_shared::memory_group::ReceiptRecord;

impl Storage {
    /// Translate one aligned word under the exact live image and page rights.
    /// Foreign-memory callbacks perform only the selected load/store/CAS.
    fn execution_word_address(&self, memory: &impl PhysicalMemory,
        admission: GroupAdmission, address: u32, rights: u32,
    ) -> Result<u32, Errno> {
        let image = self.images.get(&self.owned(admission)?.image).ok_or(Errno::ESRCH)?;
        if address % 4 != 0 || !image.source_live || image.stopping {
            return Err(Errno::EFAULT);
        }
        let table = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let extent = memory.atomic_load(table)?;
        if extent > image.layout.maximum_pages || address / PAGE >= extent { return Err(Errno::EFAULT); }
        let pte = memory.atomic_load(table + layout::ROOT_HEADER_BYTES + address / PAGE * 4)?;
        if pte & 0xfff8 != 0 || pte & rights != rights || pte >> 16 == 0 || pte >> 16 >= memory.current_pages()? {
            return Err(Errno::EFAULT);
        }
        Ok((pte & 0xffff0000) + address % PAGE)
    }

    pub(crate) fn execution_word(&self, memory: &impl PhysicalMemory,
        admission: GroupAdmission, address: u32,
    ) -> Result<u32, Errno> {
        memory.atomic_load(self.execution_word_address(memory, admission, address, 1)?)
    }

    pub(crate) fn writable_execution_word(&self, memory: &impl PhysicalMemory,
        admission: GroupAdmission, address: u32,
    ) -> Result<u32, Errno> {
        memory.atomic_load(self.execution_word_address(memory, admission, address, 3)?)
    }

    /// A kernel store checks write rights first, then breaks copy-on-write so
    /// it lands in a frame only this image names.
    pub(crate) fn write_execution_word(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32, value: u32,
    ) -> Result<(), Errno> {
        self.execution_word_address(memory, admission, address, 3)?;
        let physical = self.break_copy_on_write(memory, admission, address)?;
        memory.atomic_store(physical, value)
    }

    pub(crate) fn compare_exchange_execution_word(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32, expected: u32, value: u32,
    ) -> Result<u32, Errno> {
        self.execution_word_address(memory, admission, address, 3)?;
        let physical = self.break_copy_on_write(memory, admission, address)?;
        memory.atomic_compare_exchange(physical, expected, value)
    }

    /// A guest store's break, served for the `kandelo.memory-group-cow.v1`
    /// request. It is gated like private growth: a stopping or unexposed
    /// image is gone, and a paused image retries. A paused image is being
    /// forked or remapped; its table must not change under that operation,
    /// and the requesting task is parked in its channel wait meanwhile.
    pub(crate) fn break_copy_on_write_for_guest(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32,
    ) -> Result<u32, Errno> {
        let replica = self.owned(admission)?;
        let image = self.images.get(&replica.image).ok_or(Errno::ESRCH)?;
        if self.poisoned || image.stopping || !image.source_live
            || replica.exposure != Exposure::Exposed
        {
            return Err(Errno::ESRCH);
        }
        if image.pause.is_some() {
            return Err(Errno::EAGAIN);
        }
        // The requesting task waits for this answer and translates again,
        // so it owes no grace. A frame a pending grace would free is worth
        // waiting for: the retry settles it, where a refusal traps.
        let exempt = Some(admission.record().serial);
        match self.break_copy_on_write_as(memory, admission, address, exempt) {
            Err(Errno::ENOMEM) if self.grace_could_free() => Err(Errno::EAGAIN),
            result => result,
        }
    }

    /// Give `address` a frame only this image names, and return its physical
    /// address. The page must be mapped with some access (read, write or
    /// both); a `PROT_NONE` page is a fault. Which rights the access needs is
    /// the caller's to check: a write-only page breaks for a store, a
    /// read-only one for an atomic wait. The kernel copies the bytes
    /// whatever the guest's rights, and the copy keeps every entry's own
    /// rights. Without the
    /// copy-on-write bit this is the current translation and allocates
    /// nothing.
    ///
    /// With other sharers, a new frame is charged from the pool and the page
    /// copied into it. As the sole sharer, this image takes the frame from
    /// custody in place. Either way every entry of this image that names the
    /// frame is rewritten without the bit, under the root growth lock, so
    /// aliases inside one process never diverge. Another image keeps its bit
    /// and takes the frame on its own next write.
    ///
    /// After a copy, another task of this image may still be reading the old
    /// frame through a translation it made just before the rewrite. The
    /// image's share then stays in custody until each such task passes a
    /// grace epoch (see `grace`); until then no other image takes the frame
    /// in place and it is not freed. Pending grace settles first, so a share
    /// whose grace has passed is not counted against this break.
    ///
    /// A sibling thread may have staged a mapping change for this image and
    /// not yet published it; the image is then paused, and the kernel may
    /// still copy out to a task blocked in a syscall. The break proceeds and
    /// rewrites that mapping's snapshot and plan with the table, so
    /// publication, cancel and rollback all keep the break. A published
    /// mapping holds the root lock, and the break answers `EAGAIN`.
    ///
    /// A refusal changes no entry or count and returns every charge. Only a
    /// table that cannot be put back after a failed store poisons this owner.
    /// A poisoned owner refuses every break with `EIO`. Corruption found
    /// under the lock (`EIO`) contains the image, as growth does.
    pub(crate) fn break_copy_on_write(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32,
    ) -> Result<u32, Errno> {
        self.break_copy_on_write_as(memory, admission, address, None)
    }

    /// [`Self::break_copy_on_write`], exempting the task `exempt` (a
    /// replica serial) from the grace a copy waits for.
    fn break_copy_on_write_as(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32, exempt: Option<u64>,
    ) -> Result<u32, Errno> {
        let key = self.owned(admission)?.image;
        self.settle_grace(memory)?;
        let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let maximum = image.layout.maximum_pages;
        let entry = self.mapped_entry(memory, admission, address)?;
        if entry & COPY_ON_WRITE == 0 {
            return Ok((entry & 0xffff0000) + address % PAGE);
        }
        // A published mapping holds the root lock until it finishes or rolls
        // back in its own kernel entry; the lock below refuses it too.
        if image.mapping.as_ref().is_some_and(|mapping| mapping.published()) {
            return Err(Errno::EAGAIN);
        }
        if memory.atomic_compare_exchange(root + layout::ROOT_GROW_LOCK, 0, 1)? != 0 {
            return Err(Errno::EAGAIN);
        }
        let mut unposted = false;
        let result = (|| {
            if memory.atomic_load(root + 4)? != maximum {
                return Err(Errno::EIO);
            }
            // The lock stabilizes this image's entries from here on.
            let entry = self.mapped_entry(memory, admission, address)?;
            let frame = entry >> 16;
            if entry & COPY_ON_WRITE == 0 {
                return Ok(frame * PAGE + address % PAGE);
            }
            let image = self.images.get(&key).unwrap();
            if frame >= self.maximum_pages
                || image.objects.keys().any(|id| {
                    self.objects.get(id).is_none_or(|object| object.pages.contains(frame))
                })
                || image.payload.contains(&frame)
            {
                return Err(Errno::EIO);
            }
            let sharers = self.cow_shares[frame as usize];
            if sharers == 0 {
                return Err(Errno::EIO);
            }
            // Custody is exclusive: every entry naming a frame in custody
            // carries the bit.
            let mut slots = IoBuffer::new();
            super::super::physical::visit_nonzero(memory, root + layout::ROOT_HEADER_BYTES,
                maximum, |at, entry| {
                if entry >> 16 == frame {
                    if entry & COPY_ON_WRITE == 0 {
                        return Err(Errno::EIO);
                    }
                    slots.try_push((at, entry))?;
                }
                Ok(())
            })?;
            // An unpublished mapping staged by a sibling thread keeps a
            // snapshot of this table. Its image is paused, and the break
            // rewrites that snapshot with the table below, so publication
            // still matches and keeps the break. Keep the payload capacity
            // the mapping reserved for finishing.
            let image = self.images.get(&key).unwrap();
            let reservation = match image.mapping.as_ref() {
                Some(mapping) => {
                    mapping.check_copy_on_write_break(frame, &slots)?;
                    mapping.payload_reservation()
                }
                None => 0,
            };
            self.images.get_mut(&key).unwrap().payload.try_reserve_exact(1 + reservation)?;
            let grace = if sharers > 1 { Some(self.reserve_break_grace(key)?) } else { None };
            // Charge before copying, and copy before any entry changes.
            let target = if sharers > 1 {
                let mut charged = [0];
                self.pool()?.allocate_pages(memory, &mut charged)?;
                let [target] = charged;
                if let Err(error) = memory.copy(target * PAGE, frame * PAGE, PAGE) {
                    self.return_charge(memory, target);
                    return Err(error);
                }
                target
            } else {
                frame
            };
            for (written, (at, entry)) in slots.iter().copied().enumerate() {
                let slot = root + layout::ROOT_HEADER_BYTES + at * 4;
                if let Err(error) = memory.atomic_store(slot, target * PAGE | entry & 3) {
                    // The failed store may still have landed. Put back every
                    // entry up to and including it.
                    for (at, entry) in slots[..=written].iter().copied() {
                        let slot = root + layout::ROOT_HEADER_BYTES + at * 4;
                        if memory.atomic_store(slot, entry).is_err() {
                            // The table may name a frame nobody holds.
                            self.poisoned = true;
                            return Err(error);
                        }
                    }
                    if target != frame {
                        self.return_charge(memory, target);
                    }
                    return Err(error);
                }
            }
            // Infallible from here.
            let image = self.images.get_mut(&key).unwrap();
            image.payload.push(target);
            if let Some(mapping) = image.mapping.as_mut() {
                mapping.copy_on_write_broken(frame, target);
            }
            match grace {
                Some(grace) => {
                    if !self.share_after_break(memory, key, frame, sharers, exempt, grace) {
                        unposted = true;
                    }
                }
                None => self.cow_shares.set(frame as usize, 0),
            }
            Ok(target * PAGE + address % PAGE)
        })();
        // Like growth: corruption, or a root lock that cannot be released,
        // contains the image instead of letting its threads run on it.
        let unlocked = memory.atomic_store(root + layout::ROOT_GROW_LOCK, 0)
            .and_then(|()| memory.atomic_notify(root + layout::ROOT_GROW_LOCK, 1).map(|_| ()));
        // A grace request that could not be stored leaves a task that will
        // never acknowledge: contain the image, which keeps the share.
        if unlocked.is_err() || result == Err(Errno::EIO) || unposted {
            self.contain_image(memory, key);
        }
        unlocked?;
        result
    }

    /// Before the kernel copies bytes into `[address, address + length)`
    /// through the host, give every writable copy-on-write page of that range
    /// a frame only this image names. Pages without the bit, without write
    /// rights or past the extent are left alone: the write itself faults on
    /// them, as it always has.
    ///
    /// A group with no frame in copy-on-write custody has no marked entry,
    /// so the range needs no walk: every copy-out into a group that never
    /// forked, or whose aliases are all broken, costs one counter test.
    ///
    /// Like `write_execution_word`, this is a kernel-side write and takes no
    /// pause gate. A break while the image is paused for fork is consistent:
    /// the parent takes a new frame or the frame from custody, the count
    /// drops, and a cancelled child then frees a count of one instead of
    /// restoring it. A break under a sibling's unpublished mapping rewrites
    /// that mapping's snapshot and plan too (see `break_copy_on_write`).
    /// Only a held root lock answers `EAGAIN`: a mapping being published in
    /// its own kernel entry, or another kernel table change in progress.
    pub(crate) fn break_copy_on_write_range(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u64, length: u64,
    ) -> Result<(), Errno> {
        self.owned(admission)?;
        if length == 0 || self.cow_shares.frames() == 0 {
            return Ok(());
        }
        let end = address.checked_add(length).ok_or(Errno::EFAULT)?;
        let last = (end - 1) / u64::from(PAGE);
        for page in address / u64::from(PAGE)..=last {
            let Ok(at) = u32::try_from(page * u64::from(PAGE)) else { break };
            match self.mapped_entry(memory, admission, at) {
                Ok(entry) if entry & COPY_ON_WRITE != 0 && entry & 2 != 0 => {
                    self.break_copy_on_write(memory, admission, at)?;
                }
                Ok(_) | Err(Errno::EFAULT) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Give every mapped copy-on-write page of a device range a frame only
    /// this image names, whatever its rights. A device holds the frames it
    /// translated until it retires the work, past any later break or the
    /// last sharer's release, so it must pin only frames in this image's
    /// payload, which the pin and reclaim rules already cover; a read
    /// breaks too. Unmapped pages are left for the translation to refuse.
    /// Like `break_copy_on_write_range`, this takes no pause gate.
    pub(super) fn break_copy_on_write_for_device(&mut self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u64, length: u32,
    ) -> Result<(), Errno> {
        self.owned(admission)?;
        if length == 0 || self.cow_shares.frames() == 0 {
            return Ok(());
        }
        let end = address.checked_add(u64::from(length)).ok_or(Errno::EFAULT)?;
        for page in address / u64::from(PAGE)..=(end - 1) / u64::from(PAGE) {
            let at = u32::try_from(page * u64::from(PAGE)).map_err(|_| Errno::EFAULT)?;
            match self.mapped_entry(memory, admission, at) {
                Ok(entry) if entry & COPY_ON_WRITE != 0 => {
                    self.break_copy_on_write(memory, admission, at)?;
                }
                Ok(_) | Err(Errno::EFAULT) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The entry translating `address` in a live image, which must name a
    /// frame inside the backing and grant read or write rights.
    fn mapped_entry(&self, memory: &impl PhysicalMemory,
        admission: GroupAdmission, address: u32,
    ) -> Result<u32, Errno> {
        let image = self.images.get(&self.owned(admission)?.image).ok_or(Errno::ESRCH)?;
        if !image.source_live || image.stopping {
            return Err(Errno::EFAULT);
        }
        let table = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let extent = memory.atomic_load(table)?;
        if extent > image.layout.maximum_pages || address / PAGE >= extent {
            return Err(Errno::EFAULT);
        }
        let entry = memory.atomic_load(table + layout::ROOT_HEADER_BYTES + address / PAGE * 4)?;
        if entry & 0xfff8 != 0 || entry & 3 == 0 || entry >> 16 == 0
            || entry >> 16 >= memory.current_pages()?
        {
            return Err(Errno::EFAULT);
        }
        Ok(entry)
    }

    /// Return a frame charged by a break that then failed. If the pool cannot
    /// take it back, the frame stays charged and this owner is poisoned.
    fn return_charge(&mut self, memory: &mut impl PhysicalMemory, frame: u32) {
        let returned = self
            .pool()
            .and_then(|pool| pool.release_checked(memory, &[frame], |_| Ok(true)));
        if returned.is_err() {
            self.poisoned = true;
        }
    }

    /// A copied pending syscall belongs to the parent. Clear the child's
    /// mailbox before it can be registered or observed by a dispatcher, while
    /// preserving the continuation anchor and every surrounding guest byte.
    pub(crate) fn initialize_fork_channel(
        &self,
        memory: &mut impl PhysicalMemory,
        child: GroupAdmission,
        address: u32,
    ) -> Result<(), Errno> {
        let member = self.owned(child)?;
        let image = self.images.get(&member.image).ok_or(Errno::ESRCH)?;
        if member.exposure != Exposure::Prepared || image.exposed || image.stopping {
            return Err(Errno::EBUSY);
        }
        let length = wasm_posix_shared::channel::MIN_CHANNEL_SIZE as u32;
        let end = address.checked_add(length).ok_or(Errno::EFAULT)?;
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        if address % 4 != 0
            || u64::from(end) > u64::from(memory.atomic_load(root)?) * u64::from(PAGE)
        {
            return Err(Errno::EFAULT);
        }
        const TARGETS: usize =
            (wasm_posix_shared::channel::MIN_CHANNEL_SIZE + 2 * PAGE as usize - 2) / PAGE as usize;
        let mut targets = [(0, 0); TARGETS];
        let mut count = 0;
        let mut cursor = address;
        // Preflight every segment before the first write. A mailbox must be
        // private to this child; a shared-object alias cannot be cleared.
        while cursor < end {
            let entry = memory.atomic_load(root + layout::ROOT_HEADER_BYTES + cursor / PAGE * 4)?;
            let frame = entry >> 16;
            if entry & 0xffff != 3
                || !image.payload.contains(&frame)
                || frame >= memory.current_pages()?
            {
                return Err(Errno::EFAULT);
            }
            let bytes = (end - cursor).min(PAGE - cursor % PAGE);
            targets[count] = (frame * PAGE + cursor % PAGE, bytes);
            count += 1;
            cursor += bytes;
        }
        for (physical, bytes) in &targets[..count] {
            memory.fill(*physical, *bytes, 0)?;
        }
        Ok(())
    }

    /// Give a child forked from a pthread its process's dynamic-loader words.
    ///
    /// The fork layout runs such a child on the forking thread's channel
    /// (`group_fork_launch_layout`), and its Worker reads the loader's
    /// archive head, writer lock, staged-load owner and generation fence
    /// from the control prefix below that channel's save buffer. Only the
    /// process main channel's prefix holds them, so the child would find no
    /// loaded module and its replay would fail. Copy the words, in the
    /// child's copied memory, from below the save buffer at `from` (the
    /// process main channel's) to below the one at `to` (the child's)
    /// before the child is launched. Every word is translated first, so a
    /// refusal writes nothing. The child's Worker resets the lock and owner
    /// as for any fork child.
    ///
    /// The target words lie in the forking thread's fork-save control
    /// prefix, which `prepare_private_fork` copies for the child, so they
    /// are on private pages. The source words lie below the main channel's
    /// save buffer, which fork may have left shared copy-on-write with the
    /// parent: they are only read, so a frame in copy-on-write custody is
    /// read where it is, without a break.
    pub(crate) fn adopt_fork_loader_control(
        &self,
        memory: &mut impl PhysicalMemory,
        child: GroupAdmission,
        from: u32,
        to: u32,
    ) -> Result<(), Errno> {
        use wasm_posix_shared::process_memory::DLOPEN_CONTROL_WORDS_WASM32 as WORDS;
        let member = self.owned(child)?;
        let image = self.images.get(&member.image).ok_or(Errno::ESRCH)?;
        if member.exposure != Exposure::Prepared || image.exposed || image.stopping {
            return Err(Errno::EBUSY);
        }
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let extent = memory.atomic_load(root)?;
        let frames = memory.current_pages()?;
        let physical = |address: u32, write: bool| -> Result<u32, Errno> {
            if address % 4 != 0 || address / PAGE >= extent {
                return Err(Errno::EFAULT);
            }
            let entry = memory.atomic_load(root + layout::ROOT_HEADER_BYTES + address / PAGE * 4)?;
            let frame = entry >> 16;
            // A private page of this child only: never write through a
            // shared object's frame or a frame another image still reads. A
            // read may use a frame in copy-on-write custody.
            let held = if entry & 0xffff == 3 {
                image.payload.contains(&frame)
            } else {
                !write && entry & 0xffff == 3 | COPY_ON_WRITE && frame < self.maximum_pages
                    && self.cow_shares[frame as usize] != 0
            };
            if !held || frame >= frames {
                return Err(Errno::EFAULT);
            }
            Ok(frame * PAGE + address % PAGE)
        };
        let mut copies = [(0, 0); WORDS.len()];
        for (copy, distance) in copies.iter_mut().zip(WORDS) {
            let source = from.checked_sub(distance).ok_or(Errno::EFAULT)?;
            let target = to.checked_sub(distance).ok_or(Errno::EFAULT)?;
            *copy = (physical(target, true)?, memory.atomic_load(physical(source, false)?)?);
        }
        for (target, value) in copies {
            memory.atomic_store(target, value)?;
        }
        Ok(())
    }

    /// The receipts of every member of this image: each task `image.replicas`
    /// still lists, which excludes a task already noted quiescent. Fork needs
    /// each one's completion channel, which only ProcessTable knows.
    pub(crate) fn image_member_receipts(
        &self,
        admission: GroupAdmission,
    ) -> Result<IoBuffer<ReceiptRecord>, Errno> {
        let image = self
            .images
            .get(&self.owned(admission)?.image)
            .ok_or(Errno::ESRCH)?;
        let mut members = IoBuffer::try_with_capacity(image.replicas.len())?;
        for serial in image.replicas.keys() {
            members.push(self.replicas.get(serial).ok_or(Errno::EIO)?.admission.record());
        }
        Ok(members)
    }

    /// Fork the paused parent. Each private frame nobody observes by its
    /// physical address is aliased copy-on-write: both tables name it with
    /// `COPY_ON_WRITE` and its original rights, and it moves from the
    /// parent's `payload` into `cow_shares` custody. Observed frames (every
    /// parent task's completion channel, which includes the forking task's
    /// channel that becomes the child's mailbox, the forking task's fork-save
    /// page below that channel, native wait pins and guest wait-queue
    /// targets) are copied as before, and the parent keeps them without the
    /// bit. Shared-object frames keep one identity and never
    /// gain the bit.
    ///
    /// `channels` names every member of the parent image exactly once, with
    /// the virtual address of its completion channel.
    ///
    /// `share` is the group's copy-on-write attribute. Without it every
    /// private frame is copied, as an observed one is, and nothing enters
    /// custody.
    pub(crate) fn prepare_private_fork(
        &mut self,
        memory: &mut impl PhysicalMemory,
        parent: GroupAdmission,
        epoch: u32,
        child: GroupAdmission,
        channels: &[(ReceiptRecord, u32)],
        share: bool,
    ) -> Result<u64, Errno> {
        self.check_new(child)?;
        let receipt = child.record();
        let child_key = ImageKey {
            pid: receipt.pid,
            generation: receipt.generation,
        };
        let parent_key = self.owned(parent)?.image;
        if receipt.pid != receipt.tid
            || receipt.pid == parent.record().pid
            || self.images.contains_key(&child_key)
        {
            return Err(Errno::EINVAL);
        }
        if !self.image_pause_acknowledged(memory, parent, epoch)? {
            return Err(Errno::EAGAIN);
        }
        let image = self.images.get(&parent_key).ok_or(Errno::ESRCH)?;
        if image.mapping.is_some() {
            return Err(Errno::EBUSY);
        }
        // A task missing from this list would have its channel aliased, and a
        // later break would strand completion delivery on the old frame.
        if channels.len() != image.replicas.len()
            || channels.iter().enumerate().any(|(at, (record, _))| {
                channels[..at].iter().any(|(seen, _)| seen.serial == record.serial)
                    || image.replicas.get(&record.serial).is_none()
                    || self.replicas.get(&record.serial).is_none_or(|member| {
                        member.admission.record() != *record || member.image != parent_key
                    })
            })
        {
            return Err(Errno::EINVAL);
        }
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let mut copies = IoBuffer::try_filled(self.maximum_pages as usize, u32::MAX)?;
        let mut frames = IoBuffer::try_filled(self.maximum_pages as usize, 0u8)?;
        let mut shared = PreparedMap::<u64, u8>::new();
        let mut shared_owners = IoBuffer::try_with_capacity(image.objects.len())?;
        if memory.atomic_compare_exchange(root + layout::ROOT_GROW_LOCK, 0, 1)? != 0 {
            return Err(Errno::EAGAIN);
        }
        let prepared = (|| {
            if !self.image_pause_acknowledged(memory, parent, epoch)? {
                return Err(Errno::EAGAIN);
            }
            let original = self.images.get(&parent_key).unwrap();
            let extent = memory.atomic_load(root)?;
            if extent > original.layout.maximum_pages
                || memory.atomic_load(root + 4)? != original.layout.maximum_pages
            {
                return Err(Errno::EIO);
            }
            let mut entries = IoBuffer::try_filled(extent as usize, 0)?;
            // The parent barrier and root growth lock stabilize this image's
            // entries. Other images may grow the backing, but cannot publish
            // those new frames in this table while it is locked.
            let physical_pages = memory.current_pages()?;
            super::super::physical::visit_nonzero(memory, root + layout::ROOT_HEADER_BYTES,
                original.layout.maximum_pages, |at, entry| {
                let physical = entry >> 16;
                if entry & 0xfff8 != 0
                    || physical == 0
                    || physical >= physical_pages
                    || physical >= self.maximum_pages
                    || at >= extent
                {
                    return Err(Errno::EIO);
                }
                entries[at as usize] = entry;
                let object = original
                    .objects
                    .keys()
                    .find(|id| {
                        self.objects
                            .get(id)
                            .is_some_and(|object| object.pages.contains(physical))
                    })
                    .copied();
                if let Some(id) = object {
                    // A shared-object frame stays visible to every mapper.
                    if entry & COPY_ON_WRITE != 0 {
                        return Err(Errno::EIO);
                    }
                    if !shared.contains_key(&id) {
                        let member = PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(id, 0)?;
                        let owner = PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(child_key, 0)?;
                        shared.publish_io(member);
                        shared_owners.push((id, owner));
                    }
                } else {
                    frames[physical as usize] |= if entry & COPY_ON_WRITE != 0 {
                        PRIVATE | MARKED
                    } else {
                        PRIVATE | UNMARKED
                    };
                }
                Ok(())
            })?;
            for page in original.payload.iter().copied() {
                *frames.get_mut(page as usize).ok_or(Errno::EIO)? |= PAYLOAD;
            }
            // Every page a channel spans is observed. Holes and pages past
            // the extent have no frame to alias.
            for (_, channel) in channels {
                let end = channel
                    .checked_add(wasm_posix_shared::channel::MIN_CHANNEL_SIZE as u32 - 1)
                    .ok_or(Errno::EFAULT)?;
                for page in channel / PAGE..=end / PAGE {
                    if let Some(entry) = entries.get(page as usize).filter(|entry| **entry != 0) {
                        frames[(entry >> 16) as usize] |= OBSERVED;
                    }
                }
            }
            // The forking task's fork-save page lies directly below its
            // channel (`process_memory::FORK_SAVE_CONTROL_PREFIX_SIZE` plus
            // `FORK_SAVE_BUFFER_SIZE`). Before the child's process Worker
            // binds a copy-on-write break transport, it reads the fork
            // continuation anchor there and resets the copied dynamic-loader
            // lock words in the control prefix. So the child gets its own
            // copy, like the channel that becomes its mailbox.
            use wasm_posix_shared::process_memory as M;
            if let Some((_, channel)) = channels.iter().find(|(record, _)| *record == parent.record()) {
                if let Some(start) = channel
                    .checked_sub(M::FORK_SAVE_CONTROL_PREFIX_SIZE + M::FORK_SAVE_BUFFER_SIZE)
                {
                    for page in start / PAGE..=(channel - 1) / PAGE {
                        if let Some(entry) = entries.get(page as usize).filter(|entry| **entry != 0) {
                            frames[(entry >> 16) as usize] |= OBSERVED;
                        }
                    }
                }
            }
            let mut observe = |address: u32| {
                if let Some(frame) = frames.get_mut((address / PAGE) as usize) {
                    *frame |= OBSERVED;
                }
            };
            for pin in self.pins.values() {
                observe(pin.address);
            }
            wait_queue::visit_pins(memory, |_, _, target| observe(target))?;
            // Classify before allocating. Custody is exclusive: a frame is in
            // the parent's payload with no marked entry, or it is in
            // copy-on-write custody and every entry naming it is marked.
            let mut private_count = 0;
            let mut first_aliased = 0;
            for (frame, flags) in frames.iter_mut().enumerate() {
                if *flags & PRIVATE == 0 {
                    continue;
                }
                let sharers = self.cow_shares[frame];
                let held = if sharers == 0 {
                    *flags & (MARKED | PAYLOAD) == PAYLOAD
                } else {
                    *flags & (UNMARKED | PAYLOAD) == 0
                };
                if !held || sharers == u32::MAX {
                    return Err(Errno::EIO);
                }
                if *flags & OBSERVED != 0 || !share {
                    copies[frame] = private_count;
                    private_count += 1;
                } else {
                    *flags |= ALIASED;
                    first_aliased += usize::from(sharers == 0);
                }
            }
            // Ascending, so cancellation can binary-search it.
            let mut aliased = IoBuffer::try_with_capacity(first_aliased)?;
            for (frame, flags) in frames.iter().enumerate() {
                if flags & ALIASED != 0 && self.cow_shares[frame] == 0 {
                    aliased.push(frame as u32);
                }
            }
            let layout = ImageLayout {
                initial_pages: extent,
                ..original.layout
            };
            let controls = (u64::from(layout::ROOT_HEADER_BYTES)
                + u64::from(layout.maximum_pages) * 4)
                .div_ceil(u64::from(PAGE)) as u32;
            let scratch = (u64::from(layout::REPLICA_BYTES) + u64::from(layout.scratch_bytes))
                .div_ceil(u64::from(PAGE)) as u32;
            let mut next = Image {
                layout,
                allocation: None,
                payload: IoBuffer::try_filled(private_count as usize, 0)?,
                replicas: PreparedMap::new(),
                exposed: false,
                source_live: true,
                stopping: false,
                pause: None,
                mapping: None,
                objects: shared,
                fork: Some(ForkOrigin { parent: parent_key, aliased }),
                deferred: IoBuffer::new(),
            };
            next.replicas
                .publish_io(PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(receipt.serial, 0)?);
            let mut image_entry =
                PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(child_key, next)?;
            let mut replica_entry = PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(
                receipt.serial,
                Replica {
                    admission: child,
                    image: child_key,
                    scratch: None,
                    exposure: Exposure::Prepared,
                    pause: None,
                    pending_wait_drain: false,
                    worker_absent: false,
                    references: References::Unbound,
                    native_join: false,
                    containment: Containment::Unissued,
                    worker_fact: 0,
                    pending_completions: 0,
                    grace: 0,
                },
            )?;
            // The last fallible allocation. Busy and exhausted outcomes leave
            // the parent's table, payload and custody counts untouched.
            let allocation = self.pool.as_mut().ok_or(Errno::EAGAIN)?.allocate_image(
                memory,
                controls,
                scratch,
                &mut image_entry.value_mut().payload,
            )?;
            image_entry.value_mut().allocation = Some(allocation);
            replica_entry.value_mut().scratch = Some(allocation.scratch);
            // Custody is registered before foreign copies. Any later failure
            // contains the child and keeps every physical frame charged.
            self.images.publish_io(image_entry);
            self.replicas.publish_io(replica_entry);
            while let Some((id, owner)) = shared_owners.pop() {
                self.objects
                    .get_mut(&id)
                    .ok_or(Errno::EIO)?
                    .images
                    .publish_io(owner);
            }
            let initialized = (|| {
                let image = self.images.get(&child_key).unwrap();
                copy_private_runs(memory, &copies, &image.payload)?;
                let child_root = allocation.controls.address();
                let ptes = entries.iter().copied().map(|entry| {
                    if entry == 0 {
                        return 0;
                    }
                    let physical = entry >> 16;
                    let index = copies[physical as usize];
                    if index != u32::MAX {
                        image.payload[index as usize] * PAGE | (entry & 3)
                    } else if frames[physical as usize] & ALIASED != 0 {
                        physical * PAGE | (entry & 3) | COPY_ON_WRITE
                    } else {
                        physical * PAGE | (entry & 3)
                    }
                });
                initialize_unpublished_root(memory, child_root, image.layout, ptes)?;
                initialize_replica(
                    memory,
                    self.replicas.get(&receipt.serial).unwrap(),
                    child_root,
                )?;
                // Mark the parent last. Entries of a frame already in custody
                // carry the bit, so only first aliases are stored. A failed
                // store puts back the entries already marked.
                for (at, entry) in entries.iter().copied().enumerate() {
                    if entry == 0
                        || entry & COPY_ON_WRITE != 0
                        || frames[(entry >> 16) as usize] & ALIASED == 0
                    {
                        continue;
                    }
                    let slot = root + layout::ROOT_HEADER_BYTES + at as u32 * 4;
                    if let Err(error) = memory.atomic_store(slot, entry | COPY_ON_WRITE) {
                        for (undo, entry) in entries[..at].iter().copied().enumerate() {
                            if entry != 0
                                && entry & COPY_ON_WRITE == 0
                                && frames[(entry >> 16) as usize] & ALIASED != 0
                            {
                                let slot = root + layout::ROOT_HEADER_BYTES + undo as u32 * 4;
                                memory.atomic_store(slot, entry)?;
                            }
                        }
                        return Err(error);
                    }
                }
                Ok(())
            })();
            if let Err(error) = initialized {
                // The child's table can name parent frames it holds no share
                // in. Containment keeps it charged, and the poisoned owner
                // refuses every later path that would trust that table.
                self.poisoned = true;
                self.contain_image(memory, child_key);
                return Err(error);
            }
            // Infallible from here. Move first aliases into custody and add
            // the child to frames already shared.
            self.images
                .get_mut(&parent_key)
                .unwrap()
                .payload
                .retain(|page| frames[*page as usize] & ALIASED == 0);
            for (frame, flags) in frames.iter().enumerate() {
                if flags & ALIASED != 0 {
                    let sharers = self.cow_shares[frame];
                    self.cow_shares.set(frame, if sharers == 0 { 2 } else { sharers + 1 });
                }
            }
            Ok(receipt.serial)
        })();
        memory.atomic_store(root + layout::ROOT_GROW_LOCK, 0)?;
        memory.atomic_notify(root + layout::ROOT_GROW_LOCK, 1)?;
        prepared
    }

    /// Plan how an unpublished fork child leaves copy-on-write custody, from
    /// its own table and before any of its pages is returned.
    pub(super) fn plan_share_release(
        &self,
        memory: &impl PhysicalMemory,
        child: ImageKey,
    ) -> Result<ShareRelease, Errno> {
        let image = self.images.get(&child).ok_or(Errno::ESRCH)?;
        let Some(origin) = image.fork.as_ref() else {
            return Ok(ShareRelease { shares: IoBuffer::new(), parent: None });
        };
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let mut named = IoBuffer::try_filled(self.maximum_pages as usize, false)?;
        let mut count = 0;
        super::super::physical::visit_nonzero(memory, root + layout::ROOT_HEADER_BYTES,
            image.layout.maximum_pages, |_, entry| {
            if entry & COPY_ON_WRITE != 0 {
                let seen = named.get_mut((entry >> 16) as usize).ok_or(Errno::EIO)?;
                count += usize::from(!*seen);
                *seen = true;
            }
            Ok(())
        })?;
        // The parent cannot run or remap while paused, so a count of two is
        // the parent and this child. Only then is the parent restored.
        let restorable = self
            .images
            .get(&origin.parent)
            .is_some_and(|parent| parent.pause.is_some() && parent.mapping.is_none());
        let mut shares = IoBuffer::try_with_capacity(count)?;
        for (frame, _) in named.iter().enumerate().filter(|(_, named)| **named) {
            let share = match self.cow_shares[frame] {
                0 => return Err(Errno::EIO),
                1 => Share::Free,
                2 if restorable && origin.aliased.binary_search(&(frame as u32)).is_ok() => {
                    Share::Restore
                }
                sharers => Share::Keep(sharers - 1),
            };
            shares.push((frame as u32, share));
        }
        Ok(ShareRelease { shares, parent: restorable.then_some(origin.parent) })
    }

    /// Return `pages` to the pool and apply a planned share release. The
    /// pool transaction, which `fence` may refuse, is the only busy outcome,
    /// and it precedes every change to the parent's table, payload and the
    /// custody counts.
    pub(super) fn release_with_shares(
        &mut self,
        memory: &mut impl PhysicalMemory,
        mut release: ShareRelease,
        pages: &[u32],
        fence: impl FnOnce(&mut dyn PhysicalMemory) -> Result<bool, Errno>,
    ) -> Result<(), Errno> {
        let parent = release
            .parent
            .filter(|_| release.shares.iter().any(|(_, share)| matches!(share, Share::Restore)));
        let Some(parent) = parent else {
            self.pool()?.release_checked(memory, pages, fence)?;
            release.commit(&mut self.cow_shares);
            return Ok(());
        };
        let image = self.images.get(&parent).ok_or(Errno::EIO)?;
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let maximum = image.layout.maximum_pages;
        if memory.atomic_compare_exchange(root + layout::ROOT_GROW_LOCK, 0, 1)? != 0 {
            return Err(Errno::EAGAIN);
        }
        let result = (|| {
            let mut found = IoBuffer::try_filled(release.shares.len(), false)?;
            let mut slots = IoBuffer::new();
            super::super::physical::visit_nonzero(memory, root + layout::ROOT_HEADER_BYTES,
                maximum, |at, entry| {
                let frame = entry >> 16;
                if let Ok(index) = release.shares.binary_search_by_key(&frame, |(frame, _)| *frame) {
                    if matches!(release.shares[index].1, Share::Restore) {
                        if entry & COPY_ON_WRITE == 0 {
                            return Err(Errno::EIO);
                        }
                        found[index] = true;
                        slots.try_push((at, entry & !COPY_ON_WRITE))?;
                    }
                }
                Ok(())
            })?;
            // Another image is the remaining sharer. It keeps the bit.
            for (index, (_, share)) in release.shares.iter_mut().enumerate() {
                if matches!(share, Share::Restore) && !found[index] {
                    *share = Share::Keep(1);
                }
            }
            let restored = release
                .shares
                .iter()
                .filter(|(_, share)| matches!(share, Share::Restore))
                .count();
            self.images
                .get_mut(&parent)
                .unwrap()
                .payload
                .try_reserve_exact(restored)?;
            self.pool()?.release_checked(memory, pages, fence)?;
            for (at, entry) in slots.iter().copied() {
                if let Err(error) =
                    memory.atomic_store(root + layout::ROOT_HEADER_BYTES + at * 4, entry)
                {
                    // The child's frames are already returned. Nothing can
                    // re-establish the parent's previous table.
                    self.poisoned = true;
                    return Err(error);
                }
            }
            let payload = &mut self.images.get_mut(&parent).unwrap().payload;
            for (frame, share) in release.shares.iter() {
                if matches!(share, Share::Restore) {
                    payload.push(*frame);
                }
            }
            release.commit(&mut self.cow_shares);
            Ok(())
        })();
        memory.atomic_store(root + layout::ROOT_GROW_LOCK, 0)?;
        memory.atomic_notify(root + layout::ROOT_GROW_LOCK, 1)?;
        result
    }

    /// Plan how `image` leaves copy-on-write custody for each distinct frame
    /// of `frames`, which its own table names with `COPY_ON_WRITE`. Each
    /// frame loses one share however many entries named it. A frame in
    /// `image`'s payload or one of its shared objects, or with no share, is
    /// corruption. No restore: the other sharers keep their marked entries,
    /// and the last of them takes the frame on its own next write.
    pub(super) fn plan_copy_on_write_drop(
        &self,
        image: ImageKey,
        frames: impl Iterator<Item = u32>,
    ) -> Result<ShareRelease, Errno> {
        let owner = self.images.get(&image).ok_or(Errno::ESRCH)?;
        let mut named = IoBuffer::try_filled(self.maximum_pages as usize, false)?;
        let mut count = 0;
        for frame in frames {
            let seen = named.get_mut(frame as usize).ok_or(Errno::EIO)?;
            count += usize::from(!*seen);
            *seen = true;
        }
        let mut shares = IoBuffer::try_with_capacity(count)?;
        for (frame, _) in named.iter().enumerate().filter(|(_, named)| **named) {
            let frame = frame as u32;
            if owner.payload.contains(&frame)
                || owner.objects.keys().any(|id| {
                    self.objects.get(id).is_none_or(|object| object.pages.contains(frame))
                })
            {
                return Err(Errno::EIO);
            }
            shares.push((frame, match self.cow_shares[frame as usize] {
                0 => return Err(Errno::EIO),
                1 => Share::Free,
                sharers => Share::Keep(sharers - 1),
            }));
        }
        Ok(ShareRelease { shares, parent: None })
    }

    /// Drop `image`'s share in each distinct copy-on-write frame of
    /// `frames`: the frames its own table names with `COPY_ON_WRITE` and is
    /// about to stop naming. Each count falls by one, once per image. A
    /// frame whose count reaches zero returns to the pool in the same
    /// transaction as `pages`, which `fence` may refuse. No other image's
    /// table is touched.
    ///
    /// Every check and allocation precedes the pool transaction, and the
    /// counts change only after it: a refusal changes nothing. Returns the
    /// number of pages returned.
    pub(super) fn drop_copy_on_write_shares(
        &mut self,
        memory: &mut impl PhysicalMemory,
        image: ImageKey,
        frames: impl Iterator<Item = u32>,
        pages: &[u32],
        fence: impl FnOnce(&mut dyn PhysicalMemory) -> Result<bool, Errno>,
    ) -> Result<u32, Errno> {
        let release = self.plan_copy_on_write_drop(image, frames)?;
        let mut returned = IoBuffer::try_with_capacity(pages.len() + release.freed().count())?;
        returned.extend_from_slice(pages);
        for frame in release.freed() {
            returned.push(frame);
        }
        returned.sort_unstable();
        // A freed frame was in custody, so it cannot also be the image's own.
        if returned.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Errno::EIO);
        }
        let length = u32::try_from(returned.len()).map_err(|_| Errno::EOVERFLOW)?;
        self.release_with_shares(memory, release, &returned, fence)?;
        Ok(length)
    }
}

/// Per-frame classification while preparing a fork. A shared-object frame
/// has no flag: fork neither copies nor aliases it.
const PRIVATE: u8 = 1;
/// Some parent entry names the frame with `COPY_ON_WRITE`.
const MARKED: u8 = 4;
/// Some parent entry names the frame without `COPY_ON_WRITE`.
const UNMARKED: u8 = 8;
const PAYLOAD: u8 = 16;
const OBSERVED: u8 = 32;
const ALIASED: u8 = 64;

/// What one copy-on-write frame becomes when a fork child is cancelled.
#[derive(Clone, Copy)]
pub(super) enum Share {
    /// Other images still share it; this is the remaining count.
    Keep(u32),
    /// The child was the last sharer; the frame returns to the pool.
    Free,
    /// This fork first aliased it and only the paused parent remains: clear
    /// the parent's bit and return the frame to the parent's payload.
    Restore,
}

pub(super) struct ShareRelease {
    /// Ascending by frame.
    shares: IoBuffer<(u32, Share)>,
    parent: Option<ImageKey>,
}

impl ShareRelease {
    pub(super) fn freed(&self) -> impl Iterator<Item = u32> + '_ {
        self.shares
            .iter()
            .filter(|(_, share)| matches!(share, Share::Free))
            .map(|(frame, _)| *frame)
    }

    fn commit(&self, cow_shares: &mut super::CowShares) {
        for (frame, share) in self.shares.iter().copied() {
            cow_shares.set(frame as usize, match share {
                Share::Keep(sharers) => sharers,
                Share::Free | Share::Restore => 0,
            });
        }
    }
}

/// Each pair was admitted under the same parent pause. Coalesce only when
/// both physical spans are adjacent. Shared entries never enter this list.
fn copy_private_runs(
    memory: &mut impl PhysicalMemory,
    copies: &[u32],
    destinations: &[u32],
) -> Result<(), Errno> {
    let mut pairs = copies
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, index)| index != u32::MAX)
        .map(|(source, index)| (source as u32, destinations[index as usize]))
        .peekable();
    while let Some((source, destination)) = pairs.next() {
        let mut pages = 1;
        while pairs
            .next_if_eq(&(source + pages, destination + pages))
            .is_some()
        {
            pages += 1;
        }
        memory.copy(destination * PAGE, source * PAGE, pages * PAGE)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// A kernel-side write, after which the image's one task passes a safe
    /// point: a test task is never parked or queued, so a copying break
    /// defers its share until then (see `grace`).
    fn written(storage: &mut Storage, memory: &mut Memory, admission: GroupAdmission, address: u32,
        value: u32,
    ) -> Result<(), Errno> {
        let result = storage.write_execution_word(memory, admission, address, value);
        super::super::lifecycle_tests::pass_safe_points(storage, memory);
        result
    }

    /// A kernel copy-out's break, then every task passes a safe point.
    fn copied_out(storage: &mut Storage, memory: &mut Memory, admission: GroupAdmission, address: u64,
        length: u64,
    ) -> Result<(), Errno> {
        let result = storage.break_copy_on_write_range(memory, admission, address, length);
        super::super::lifecycle_tests::pass_safe_points(storage, memory);
        result
    }
    use super::super::lifecycle_tests::{custody, running};
    use super::*;
    use crate::group_memory_change::{Description, Effect};
    use crate::memory_group::physical::tests::Memory;
    fn pte(memory: &impl PhysicalMemory, root: u32, page: u32) -> u32 {
        memory
            .atomic_load(root + layout::ROOT_HEADER_BYTES + page * 4)
            .unwrap()
    }
    #[test]
    fn execution_word_accepts_the_copy_on_write_bit_and_rejects_the_next_bit() {
        let (_groups, storage, mut memory, admission) = running();
        let root = storage.descriptor(admission).unwrap().root;
        let slot = root + layout::ROOT_HEADER_BYTES;
        let word = |memory: &_| storage.execution_word(memory, admission, 0);
        let before = word(&memory).unwrap();
        let entry = pte(&memory, root, 0);
        memory.atomic_store(slot, entry | COPY_ON_WRITE).unwrap();
        assert_eq!(word(&memory), Ok(before));
        memory.atomic_store(slot, entry | 8).unwrap();
        assert_eq!(word(&memory), Err(Errno::EFAULT));
    }
    #[test]
    fn an_unpublished_root_keeps_its_extent_closed_if_a_table_write_fails() {
        use crate::memory_group::physical::tests::Memory;
        let mut memory = Memory::new(16);
        memory.grow(3).unwrap();
        let root = PAGE;
        let image = ImageLayout {
            initial_pages: 1025,
            maximum_pages: 2048,
            scratch_bytes: PAGE,
        };
        let table = root + layout::ROOT_HEADER_BYTES;
        memory.fail_write_after_at = Some(table + 4096);
        let entries = (0..1025).map(|i| (2 * PAGE) | if i == 1024 { 1 } else { 3 });
        assert_eq!(
            initialize_unpublished_root(&mut memory, root, image, entries),
            Err(Errno::EIO)
        );
        assert_eq!(memory.atomic_load(root), Ok(0));
        assert_eq!(memory.atomic_load(table + 4096), Ok(2 * PAGE | 1));
    }

    #[test]
    fn copy_runs_preserve_gaps_and_split_non_adjacent_destinations() {
        use crate::memory_group::physical::tests::Memory;
        let mut memory = Memory::new(16);
        memory.grow(12).unwrap();
        for page in 1..=5 {
            memory.fill(page * PAGE, PAGE, page as u8).unwrap();
        }
        copy_private_runs(
            &mut memory,
            &[u32::MAX, 0, 1, u32::MAX, 2, 3],
            &[6, 7, 8, 10],
        )
        .unwrap();
        assert_eq!(
            memory.copy_calls,
            [
                (6 * PAGE, PAGE, 2 * PAGE),
                (8 * PAGE, 4 * PAGE, PAGE),
                (10 * PAGE, 5 * PAGE, PAGE)
            ]
        );
        let mut byte = [0];
        for (page, expected) in [(3, 3), (6, 1), (7, 2), (8, 4), (9, 0), (10, 5)] {
            memory.read(page * PAGE, &mut byte).unwrap();
            assert_eq!(byte, [expected]);
        }
    }

    #[test]
    fn child_mailbox_initialization_preserves_parent_and_continuation_bytes() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let original = storage.descriptor(parent).unwrap();
        for page in 0..2 {
            memory
                .fill(pte(&memory, original.root, page) & 0xffff0000, PAGE, 0xa5)
                .unwrap();
        }
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        memory
            .atomic_store(original.replica + layout::REPLICA_ACK, epoch)
            .unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        let copied = storage.descriptor(child).unwrap();
        let channel = 16;
        let end = channel + wasm_posix_shared::channel::MIN_CHANNEL_SIZE as u32;
        storage
            .initialize_fork_channel(&mut memory, child, channel)
            .unwrap();
        let mut bytes = [0; PAGE as usize];
        for page in 0..2 {
            memory
                .read(pte(&memory, original.root, page) & 0xffff0000, &mut bytes)
                .unwrap();
            assert!(bytes.iter().all(|byte| *byte == 0xa5));
            memory
                .read(pte(&memory, copied.root, page) & 0xffff0000, &mut bytes)
                .unwrap();
            for (offset, byte) in bytes.iter().enumerate() {
                let address = page * PAGE + offset as u32;
                assert_eq!(
                    *byte,
                    if (channel..end).contains(&address) {
                        0
                    } else {
                        0xa5
                    }
                );
            }
        }
    }

    /// A prepared child of `running()`'s parent, with both of its first two
    /// pages filled with 0xa5 and the parent's loader words written below a
    /// save buffer at 1024 on page 0.
    fn child_with_loader_words() -> (Storage, crate::memory_group::physical::tests::Memory, GroupAdmission, GroupAdmission, u32, [u32; 5]) {
        use wasm_posix_shared::process_memory::DLOPEN_CONTROL_WORDS_WASM32 as WORDS;
        let (mut groups, mut storage, mut memory, parent) = running();
        let original = storage.descriptor(parent).unwrap();
        for page in 0..2 {
            memory
                .fill(pte(&memory, original.root, page) & 0xffff0000, PAGE, 0xa5)
                .unwrap();
        }
        let from = 1024;
        let values = [0x1111_0001, 0x2222_0002, 0x3333_0003, 0x4444_0004, 0x5555_0005];
        let page0 = pte(&memory, original.root, 0) & 0xffff0000;
        for (distance, value) in WORDS.iter().zip(values) {
            memory.atomic_store(page0 + from - distance, value).unwrap();
        }
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        memory
            .atomic_store(original.replica + layout::REPLICA_ACK, epoch)
            .unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        (storage, memory, parent, child, from, values)
    }

    #[test]
    fn a_thread_fork_child_adopts_the_process_loader_words() {
        use wasm_posix_shared::process_memory::DLOPEN_CONTROL_WORDS_WASM32 as WORDS;
        let (storage, mut memory, parent, child, from, values) = child_with_loader_words();
        let to = PAGE + 2048;
        storage
            .adopt_fork_loader_control(&mut memory, child, from, to)
            .unwrap();
        let copied = storage.descriptor(child).unwrap();
        let page1 = pte(&memory, copied.root, 1) & 0xffff0000;
        let mut bytes = [0; PAGE as usize];
        memory.read(page1, &mut bytes).unwrap();
        for (offset, byte) in bytes.iter().enumerate() {
            let address = PAGE + offset as u32;
            let word = WORDS.iter().position(|distance| (to - distance..to - distance + 4).contains(&address));
            match word {
                Some(index) => assert_eq!(*byte, values[index].to_le_bytes()[(address - (to - WORDS[index])) as usize]),
                None => assert_eq!(*byte, 0xa5),
            }
        }
        // The parent's own pages keep their bytes.
        let original = storage.descriptor(parent).unwrap();
        memory
            .read(pte(&memory, original.root, 1) & 0xffff0000, &mut bytes)
            .unwrap();
        assert!(bytes.iter().all(|byte| *byte == 0xa5));
    }

    #[test]
    fn loader_words_are_read_from_a_copy_on_write_page_and_written_to_a_private_one() {
        use wasm_posix_shared::process_memory::{self as M, DLOPEN_CONTROL_WORDS_WASM32 as WORDS};
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let root = storage.descriptor(parent).unwrap().root;
        // The main channel's loader words, on page 0.
        let from = 1024;
        let values = [0x1111_0001, 0x2222_0002, 0x3333_0003, 0x4444_0004, 0x5555_0005];
        let page0 = pte(&memory, root, 0) & 0xffff0000;
        for (distance, value) in WORDS.iter().zip(values) {
            memory.atomic_store(page0 + from - distance, value).unwrap();
        }
        // The forking task's channel on page 3: fork copies it and the
        // fork-save page below it (page 2), and aliases pages 0 and 1.
        let channel = 3 * PAGE;
        let to = channel - M::FORK_SAVE_BUFFER_SIZE;
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), channel)], true)
            .unwrap();
        let table = storage.descriptor(child).unwrap().root;
        assert_ne!(pte(&memory, table, 0) & COPY_ON_WRITE, 0);
        assert_eq!(pte(&memory, table, 2) & COPY_ON_WRITE, 0);
        storage
            .adopt_fork_loader_control(&mut memory, child, from, to)
            .unwrap();
        let target = pte(&memory, table, 2) & 0xffff0000;
        for (distance, value) in WORDS.iter().zip(values) {
            assert_eq!(memory.atomic_load(target + (to - distance) % PAGE).unwrap(), value);
        }
        // Nothing broke: the source page is still shared with the parent.
        assert_eq!(pte(&memory, table, 0) & 0xffff0000, page0);
        assert_ne!(pte(&memory, table, 0) & COPY_ON_WRITE, 0);
        // A copy-on-write page is never a target.
        assert_eq!(
            storage.adopt_fork_loader_control(&mut memory, child, to, from),
            Err(Errno::EFAULT)
        );
    }

    #[test]
    fn a_device_pins_only_frames_its_image_alone_names() {
        use super::super::device_io::DeviceRange;
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let root = storage.descriptor(parent).unwrap().root;
        let shared = pte(&memory, root, 0) & 0xffff0000;
        memory.fill(shared, PAGE, 0x5a).unwrap();
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 3 * PAGE)], true)
            .unwrap();
        let image = storage.owned(child).unwrap().image;
        let table = storage.descriptor(child).unwrap().root;
        assert_eq!(pte(&memory, table, 0), shared | 3 | COPY_ON_WRITE);
        // Kernel metadata reads use the shared frame; a write never does.
        assert_eq!(storage.device_extents(&memory, image, 8, 16, false).map(|e| e[0].offset), Ok(u64::from(shared) + 8));
        assert_eq!(storage.device_extents(&memory, image, 8, 16, true), Err(Errno::EFAULT));
        // A device request breaks the page first, even to read it.
        let (translated, _pin) = storage
            .device_translate_and_pin(&mut memory, child, &[DeviceRange { addr: 8, len: 16, write: false }], |_| Ok(()))
            .unwrap();
        let entry = pte(&memory, table, 0);
        assert_eq!(entry & (0xffff | COPY_ON_WRITE), 3);
        assert_ne!(entry & 0xffff0000, shared);
        assert_eq!(translated[0][0].offset, u64::from(entry & 0xffff0000) + 8);
        let mut bytes = [0; 16];
        memory.read(entry & 0xffff0000, &mut bytes).unwrap();
        assert_eq!(bytes, [0x5a; 16]);
        // The parent keeps the frame it had.
        assert_eq!(pte(&memory, root, 0) & 0xffff0000, shared);
    }

    #[test]
    fn loader_word_adoption_refuses_before_writing_anything() {
        let (storage, mut memory, parent, child, from, _) = child_with_loader_words();
        let copied = storage.descriptor(child).unwrap();
        let page1 = pte(&memory, copied.root, 1) & 0xffff0000;
        // The target page is not a private page of the child.
        let saved = memory.atomic_load(copied.root + layout::ROOT_HEADER_BYTES + 4).unwrap();
        memory
            .atomic_store(copied.root + layout::ROOT_HEADER_BYTES + 4, 0)
            .unwrap();
        assert_eq!(
            storage.adopt_fork_loader_control(&mut memory, child, from, PAGE + 2048),
            Err(Errno::EFAULT)
        );
        memory
            .atomic_store(copied.root + layout::ROOT_HEADER_BYTES + 4, saved)
            .unwrap();
        let mut bytes = [0; PAGE as usize];
        memory.read(page1, &mut bytes).unwrap();
        assert!(bytes.iter().all(|byte| *byte == 0xa5));
        // A save buffer too low for the words, and a running image.
        assert_eq!(
            storage.adopt_fork_loader_control(&mut memory, child, 8, PAGE + 2048),
            Err(Errno::EFAULT)
        );
        assert_eq!(
            storage.adopt_fork_loader_control(&mut memory, parent, from, PAGE + 2048),
            Err(Errno::EBUSY)
        );
    }

    #[test]
    fn child_mailbox_initialization_preflights_the_whole_range_before_writing() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let original = storage.descriptor(parent).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        memory
            .atomic_store(original.replica + layout::REPLICA_ACK, epoch)
            .unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        let copied = storage.descriptor(child).unwrap();
        let first = pte(&memory, copied.root, 0) & 0xffff0000;
        memory.fill(first, PAGE, 0xa5).unwrap();
        memory
            .atomic_store(copied.root + layout::ROOT_HEADER_BYTES + 4, 0)
            .unwrap();
        assert_eq!(
            storage.initialize_fork_channel(&mut memory, child, 16),
            Err(Errno::EFAULT)
        );
        let mut bytes = [0; PAGE as usize];
        memory.read(first, &mut bytes).unwrap();
        assert!(bytes.iter().all(|byte| *byte == 0xa5));
        assert_eq!(
            storage.initialize_fork_channel(&mut memory, parent, 16),
            Err(Errno::EBUSY)
        );
    }

    #[test]
    fn fork_checks_the_sparse_tail_before_allocating_child_pages() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let root = storage.descriptor(parent).unwrap();
        let extent = memory.atomic_load(root.root).unwrap();
        let maximum = memory.atomic_load(root.root + 4).unwrap();
        assert!(extent < maximum);
        let tail = root.root + layout::ROOT_HEADER_BYTES + (maximum - 1) * 4;
        memory.atomic_store(tail, pte(&memory, root.root, 0)).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        memory.atomic_store(root.replica + layout::REPLICA_ACK, epoch).unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        let before = storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages;
        assert_eq!(storage.prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true), Err(Errno::EIO));
        assert_eq!(storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages, before);
        assert_eq!(storage.descriptor(child), Err(Errno::ESRCH));
        assert_eq!(memory.atomic_load(root.root + layout::ROOT_GROW_LOCK).unwrap(), 0);
    }

    fn allocated(storage: &mut Storage, memory: &mut Memory) -> u32 {
        storage.pool().unwrap().snapshot(memory).unwrap().allocated_pages
    }

    fn payload(storage: &Storage, admission: GroupAdmission) -> &[u32] {
        storage.images.get(&storage.owned(admission).unwrap().image).unwrap().payload.as_slice()
    }

    fn acknowledged_pause(storage: &mut Storage, memory: &mut Memory, admission: GroupAdmission) -> u32 {
        let epoch = storage.begin_image_pause(memory, admission).unwrap();
        let replica = storage.descriptor(admission).unwrap().replica;
        memory.atomic_store(replica + layout::REPLICA_ACK, epoch).unwrap();
        epoch
    }

    #[test]
    fn fork_aliases_private_frames_and_preserves_holes_and_prot_none() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let root = storage.descriptor(parent).unwrap();
        let original = pte(&memory, root.root, 0) & 0xffff0000;
        let channel = pte(&memory, root.root, 1) & 0xffff0000;
        memory.write(original, b"parent").unwrap();
        let slot = |page: u32| root.root + layout::ROOT_HEADER_BYTES + page * 4;
        memory.atomic_store(slot(0), original).unwrap();
        memory.atomic_store(slot(1), original | 1).unwrap();
        memory.atomic_store(slot(3), channel | 3).unwrap();
        memory.atomic_store(root.root, 4).unwrap();
        // The only task's channel spans page 3 and the absent page 4.
        let channels = [(parent.record(), 3 * PAGE)];
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        let unforked = custody(&storage, &memory, parent);
        let before = allocated(&mut storage, &mut memory);
        assert_eq!(
            storage.prepare_private_fork(&mut memory, parent, epoch, child, &channels, true),
            Err(Errno::EAGAIN)
        );
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(custody(&storage, &memory, parent), unforked);
        memory
            .atomic_store(root.replica + layout::REPLICA_ACK, epoch)
            .unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &channels, true)
            .unwrap();
        let descriptor = storage.descriptor(child).unwrap();
        // Both images name the one frame, marked, with their original rights.
        for table in [root.root, descriptor.root] {
            assert_eq!(pte(&memory, table, 0), original | COPY_ON_WRITE);
            assert_eq!(pte(&memory, table, 1), original | 1 | COPY_ON_WRITE);
            assert_eq!(pte(&memory, table, 2), 0);
        }
        assert_eq!(memory.atomic_load(descriptor.root).unwrap(), 4);
        // Two virtual aliases in one image are one sharer.
        let frame = original / PAGE;
        assert_eq!(storage.cow_shares[frame as usize], 2);
        assert!(!payload(&storage, parent).contains(&frame));
        // The observed channel page is copied and unmarked in both images.
        let copied = pte(&memory, descriptor.root, 3);
        assert_ne!(copied & 0xffff0000, channel);
        assert_eq!(copied & 0xffff, 3);
        assert_eq!(pte(&memory, root.root, 3), channel | 3);
        assert_eq!(payload(&storage, child), &[copied >> 16][..]);
        let mut bytes = [0; 6];
        memory.read(pte(&memory, descriptor.root, 0) & 0xffff0000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"parent");
        // One control page, two scratch pages and the one observed copy.
        assert_eq!(allocated(&mut storage, &mut memory), before + 4);
        storage.cancel_unpublished(&mut memory, child).unwrap();
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(custody(&storage, &memory, parent), unforked);
    }

    #[test]
    fn fork_copies_observed_pages() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 6), Ok(2));
        let thread = groups.prepare_thread(parent, 101).unwrap();
        storage.prepare_thread(&mut memory, thread).unwrap();
        groups.start(thread).unwrap();
        storage.publish(thread).unwrap();
        let root = storage.descriptor(parent).unwrap().root;
        let control = storage.descriptor(thread).unwrap().replica;
        let frame = |memory: &Memory, page| pte(memory, root, page) & 0xffff0000;
        // A native wait pin on page 5, and the thread parked in the guest
        // wait queue on page 6.
        storage
            .pin_native_observation(&memory, parent, frame(&memory, 5) + 8)
            .unwrap();
        let node = layout::WAIT_NODES;
        for (at, value) in [
            (control + layout::REPLICA_WAIT_NODE, node),
            (layout::WAIT_HEADER + 4, node),
            (layout::WAIT_HEADER + 8, node),
            (layout::WAIT_HEADER + 16, 1),
            (node, layout::WAIT_WAITING),
            (node + 8, frame(&memory, 6) + 4),
            (node + 12, root),
            (node + 16, control),
        ] {
            memory.atomic_store(at, value).unwrap();
        }
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let child = groups.prepare_image(parent.group(), 102, 1).unwrap();
        // The forking main task's channel spans pages 0-1 and becomes the
        // child's mailbox. The thread's channel spans pages 2-3.
        storage
            .prepare_private_fork(
                &mut memory,
                parent,
                epoch,
                child,
                &[(parent.record(), 16), (thread.record(), 2 * PAGE)], true,
            )
            .unwrap();
        let copied = storage.descriptor(child).unwrap().root;
        for page in [0, 1, 2, 3, 5, 6] {
            let (mine, theirs) = (pte(&memory, root, page), pte(&memory, copied, page));
            assert_eq!((mine & COPY_ON_WRITE, theirs & COPY_ON_WRITE), (0, 0), "page {page}");
            assert_ne!(mine >> 16, theirs >> 16, "page {page}");
            assert!(payload(&storage, parent).contains(&(mine >> 16)));
            assert!(payload(&storage, child).contains(&(theirs >> 16)));
        }
        for page in [4, 7] {
            assert_eq!(pte(&memory, root, page) & COPY_ON_WRITE, COPY_ON_WRITE);
            assert_eq!(pte(&memory, copied, page), pte(&memory, root, page));
        }
        // Completion delivery and the child's mailbox never meet the bit.
        storage
            .initialize_fork_channel(&mut memory, child, 16)
            .unwrap();
        storage
            .write_completion_signal(&mut memory, thread, 2 * PAGE, &[0; wasm_posix_shared::channel::SIG_AREA_SIZE])
            .unwrap();
    }

    /// The child's host reads the continuation anchor and resets the copied
    /// dynamic-loader lock words in the forking task's fork-save page, the
    /// page directly below its channel, before the child can break an alias.
    /// That page is copied at fork like the channel itself. Another task's
    /// fork-save page belongs to a thread the child does not have, so it
    /// still aliases.
    #[test]
    fn fork_copies_the_forking_tasks_fork_save_page() {
        use wasm_posix_shared::process_memory as M;
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 6), Ok(2));
        let thread = groups.prepare_thread(parent, 101).unwrap();
        storage.prepare_thread(&mut memory, thread).unwrap();
        groups.start(thread).unwrap();
        storage.publish(thread).unwrap();
        let root = storage.descriptor(parent).unwrap().root;
        // The loader lock word sits in the control prefix below the fork
        // save buffer, as the process Worker lays it out.
        let lock = 2 * PAGE - M::FORK_SAVE_BUFFER_SIZE - 20;
        assert_eq!(lock / PAGE, 1);
        memory.write((pte(&memory, root, 1) & 0xffff0000) + lock % PAGE, &[7, 0, 0, 0]).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        for admission in [parent, thread] {
            let replica = storage.descriptor(admission).unwrap().replica;
            memory.atomic_store(replica + layout::REPLICA_ACK, epoch).unwrap();
        }
        let child = groups.prepare_image(parent.group(), 102, 1).unwrap();
        // The forking main task's channel spans pages 2-3, so its fork-save
        // page is page 1. The thread's channel spans pages 5-6; the page
        // below it, 4, still aliases.
        storage
            .prepare_private_fork(
                &mut memory,
                parent,
                epoch,
                child,
                &[(parent.record(), 2 * PAGE), (thread.record(), 5 * PAGE)], true,
            )
            .unwrap();
        let copied = storage.descriptor(child).unwrap().root;
        for page in [1, 2, 3, 5, 6] {
            let (mine, theirs) = (pte(&memory, root, page), pte(&memory, copied, page));
            assert_eq!((mine & COPY_ON_WRITE, theirs & COPY_ON_WRITE), (0, 0), "page {page}");
            assert_ne!(mine >> 16, theirs >> 16, "page {page}");
            assert!(payload(&storage, child).contains(&(theirs >> 16)));
        }
        for page in [0, 4, 7] {
            assert_eq!(pte(&memory, root, page) & COPY_ON_WRITE, COPY_ON_WRITE, "page {page}");
        }
        // The copy carries the parent's lock word.
        let mut word = [0; 4];
        memory.read((pte(&memory, copied, 1) & 0xffff0000) + lock % PAGE, &mut word).unwrap();
        assert_eq!(word, [7, 0, 0, 0]);
    }

    #[test]
    fn a_fork_needs_every_parent_task_channel_once() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let thread = groups.prepare_thread(parent, 101).unwrap();
        storage.prepare_thread(&mut memory, thread).unwrap();
        groups.start(thread).unwrap();
        storage.publish(thread).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        for admission in [parent, thread] {
            let replica = storage.descriptor(admission).unwrap().replica;
            memory.atomic_store(replica + layout::REPLICA_ACK, epoch).unwrap();
        }
        let child = groups.prepare_image(parent.group(), 102, 1).unwrap();
        let before = allocated(&mut storage, &mut memory);
        for channels in [
            &[(parent.record(), 16)][..],
            &[(parent.record(), 16), (parent.record(), 16)],
            &[(parent.record(), 16), (child.record(), 16)],
        ] {
            assert_eq!(
                storage.prepare_private_fork(&mut memory, parent, epoch, child, channels, true),
                Err(Errno::EINVAL)
            );
            assert_eq!(allocated(&mut storage, &mut memory), before);
        }
    }

    #[test]
    fn second_fork_counts_three_sharers() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let root = storage.descriptor(parent).unwrap().root;
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let unforked = custody(&storage, &memory, parent);
        let before = allocated(&mut storage, &mut memory);
        let channels = [(parent.record(), 16)];
        let frame = pte(&memory, root, 2) >> 16;
        let mut children = [parent; 2];
        for (child, pid) in children.iter_mut().zip([101, 102]) {
            *child = groups.prepare_image(parent.group(), pid, 1).unwrap();
            storage
                .prepare_private_fork(&mut memory, parent, epoch, *child, &channels, true)
                .unwrap();
        }
        assert_eq!(storage.cow_shares[frame as usize], 3);
        for admission in [parent, children[0], children[1]] {
            let table = storage.descriptor(admission).unwrap().root;
            assert_eq!(pte(&memory, table, 2), frame * PAGE | 3 | COPY_ON_WRITE);
            assert!(!payload(&storage, admission).contains(&frame));
        }
        // The second child joined an existing share: cancelling it leaves the
        // parent and the first child sharing, with the bit in place.
        storage.cancel_unpublished(&mut memory, children[1]).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 2);
        assert_eq!(pte(&memory, root, 2), frame * PAGE | 3 | COPY_ON_WRITE);
        assert!(!payload(&storage, parent).contains(&frame));
        // The first child made the share. Cancelling it while the parent is
        // still paused returns every frame to the parent exactly.
        storage.cancel_unpublished(&mut memory, children[0]).unwrap();
        assert_eq!(custody(&storage, &memory, parent), unforked);
        assert_eq!(allocated(&mut storage, &mut memory), before);
    }

    #[test]
    fn a_parent_break_while_paused_lets_a_cancelled_child_free_its_share() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let root = storage.descriptor(parent).unwrap().root;
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let before = allocated(&mut storage, &mut memory);
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        let frame = pte(&memory, root, 2) >> 16;
        assert_eq!(storage.cow_shares[frame as usize], 2);
        // A kernel copy-out breaks the paused parent's page before the
        // fork commits; no pause gate stops it.
        copied_out(&mut storage, &mut memory, parent, u64::from(2 * PAGE) + 8, 4).unwrap();
        let copy = pte(&memory, root, 2) >> 16;
        assert_ne!(copy, frame);
        assert_eq!(pte(&memory, root, 2), copy * PAGE | 3);
        assert_eq!(storage.cow_shares[frame as usize], 1);
        assert!(payload(&storage, parent).contains(&copy));
        // Cancelling the child: the share has one holder left, so it frees
        // the frame instead of restoring it to the parent.
        let release = storage.plan_share_release(&memory, storage.owned(child).unwrap().image).unwrap();
        assert!(release.shares.iter().any(|(at, share)| *at == frame && matches!(share, Share::Free)));
        storage.cancel_unpublished(&mut memory, child).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 0);
        assert_eq!(pte(&memory, root, 2), copy * PAGE | 3);
        assert!(!payload(&storage, parent).contains(&frame));
        // Page 3 was never broken: the parent got it back from custody.
        let other = pte(&memory, root, 3);
        assert_eq!(other & COPY_ON_WRITE, 0);
        assert!(payload(&storage, parent).contains(&(other >> 16)));
        assert_eq!(storage.cow_shares[(other >> 16) as usize], 0);
        // The parent's copy replaced the old frame, which is free again:
        // nothing leaked and nothing was freed twice.
        assert_eq!(allocated(&mut storage, &mut memory), before);
        storage.resume_image(&mut memory, parent, epoch).unwrap();
    }

    #[test]
    fn a_kernel_copy_out_breaks_each_writable_aliased_page_it_spans() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let (mine, theirs) = (table(&storage, parent), table(&storage, child));
        let shared = [2, 3].map(|page| pte(&memory, mine, page) >> 16);
        // Eight bytes that cross from page 2 into page 3.
        copied_out(&mut storage, &mut memory, child, u64::from(3 * PAGE) - 4, 8).unwrap();
        for (page, frame) in [2, 3].into_iter().zip(shared) {
            let entry = pte(&memory, theirs, page);
            assert_eq!(entry & (COPY_ON_WRITE | 3), 3);
            assert_ne!(entry >> 16, frame);
            assert_eq!(pte(&memory, mine, page), frame * PAGE | 3 | COPY_ON_WRITE);
            assert_eq!(storage.cow_shares[frame as usize], 1);
        }
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE), Ok(OLD));
        // Already private: a second copy-out allocates nothing.
        let before = allocated(&mut storage, &mut memory);
        copied_out(&mut storage, &mut memory, child, u64::from(2 * PAGE), u64::from(2 * PAGE)).unwrap();
        assert_eq!(allocated(&mut storage, &mut memory), before);
        // A read-only alias and a range past the extent are left to the
        // write, which faults on them as before.
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let theirs = table(&storage, child);
        let slot = theirs + layout::ROOT_HEADER_BYTES + 2 * 4;
        let read_only = pte(&memory, theirs, 2) & !2;
        memory.atomic_store(slot, read_only).unwrap();
        let extent = memory.atomic_load(theirs).unwrap();
        copied_out(&mut storage, &mut memory, child, u64::from(2 * PAGE), 4).unwrap();
        copied_out(&mut storage, &mut memory, child, u64::from(extent * PAGE), 4).unwrap();
        assert_eq!(pte(&memory, theirs, 2), read_only);
        let _ = parent;
    }

    #[test]
    fn inherited_shared_storage_keeps_one_physical_identity_and_exact_image_holds() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let root = storage.descriptor(parent).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        memory
            .atomic_store(root.replica + layout::REPLICA_ACK, epoch)
            .unwrap();
        let model =
            crate::memory::GroupSharedMapping::new(parent.record().group, 900, PAGE as usize)
                .unwrap();
        let change = Description {
            token: 900,
            receipt: parent.record(),
            effect: Effect::Map {
                addr: 4 * PAGE as usize,
                len: PAGE as usize,
                prot: 3,
                flags: wasm_posix_shared::mmap::MAP_SHARED | wasm_posix_shared::mmap::MAP_ANONYMOUS,
            },
            population_address: 0,
            population_length: 0,
            shared_object: 900,
            shared_length: u64::from(PAGE),
            shared_offset: 0,
        };
        storage
            .stage_mapping(&mut memory, parent, epoch, change, Some(&model))
            .unwrap();
        storage.publish_mapping(&mut memory, parent, 900).unwrap();
        model
            .install_physical(storage.mapping_binding(parent, 900).unwrap().unwrap())
            .unwrap();
        storage.finish_mapping(&mut memory, parent, 900).unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        let child_root = storage.descriptor(child).unwrap().root;
        assert_eq!(pte(&memory, child_root, 4), pte(&memory, root.root, 4));
        assert_eq!(pte(&memory, child_root, 2), 0);
        assert_eq!(pte(&memory, child_root, 3), 0);
        let address = pte(&memory, child_root, 4) & 0xffff0000;
        memory.write(address, b"shared").unwrap();
        assert_eq!(storage.objects.get(&900).unwrap().images.len(), 2);
        storage.cancel_unpublished(&mut memory, child).unwrap();
        assert_eq!(storage.objects.get(&900).unwrap().images.len(), 1);
        let mut bytes = [0; 6];
        memory.read(address, &mut bytes).unwrap();
        assert_eq!(&bytes, b"shared");
    }

    #[test]
    fn fork_does_not_mark_a_shared_object_copy_on_write() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let root = storage.descriptor(parent).unwrap().root;
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let model =
            crate::memory::GroupSharedMapping::new(parent.record().group, 900, PAGE as usize)
                .unwrap();
        let change = Description {
            token: 900,
            receipt: parent.record(),
            effect: Effect::Map {
                addr: 4 * PAGE as usize,
                len: PAGE as usize,
                prot: 3,
                flags: wasm_posix_shared::mmap::MAP_SHARED | wasm_posix_shared::mmap::MAP_ANONYMOUS,
            },
            population_address: 0,
            population_length: 0,
            shared_object: 900,
            shared_length: u64::from(PAGE),
            shared_offset: 0,
        };
        storage
            .stage_mapping(&mut memory, parent, epoch, change, Some(&model))
            .unwrap();
        storage.publish_mapping(&mut memory, parent, 900).unwrap();
        model
            .install_physical(storage.mapping_binding(parent, 900).unwrap().unwrap())
            .unwrap();
        storage.finish_mapping(&mut memory, parent, 900).unwrap();
        let before = allocated(&mut storage, &mut memory);
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        let child_root = storage.descriptor(child).unwrap().root;
        let entry = pte(&memory, root, 4);
        assert_eq!(entry & COPY_ON_WRITE, 0);
        assert_eq!(pte(&memory, child_root, 4), entry);
        assert_eq!(storage.cow_shares[(entry >> 16) as usize], 0);
        // A child write stays visible to the parent and allocates nothing
        // beyond the child's controls, scratch and two observed copies.
        memory.write(entry & 0xffff0000, b"sibling").unwrap();
        let mut bytes = [0; 7];
        memory.read(pte(&memory, root, 4) & 0xffff0000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"sibling");
        assert_eq!(allocated(&mut storage, &mut memory), before + 5);
    }

    /// The word the parent stores on page 2 before any fork.
    const OLD: u32 = 0x0bad_f00d;
    /// A word the parent stores at the end of page 2 before any fork. No
    /// test writes it again, so a break must carry it into the new frame.
    const UNTOUCHED: u32 = 0x5eed_cafe;
    const UNTOUCHED_AT: u32 = 3 * PAGE - 4;

    /// Fork `parent` into a published child `pid` and resume the parent. The
    /// channel at 16 makes pages 0-1 observed copies; later pages alias.
    fn fork(
        groups: &mut crate::memory_group::MemoryGroups,
        storage: &mut Storage,
        memory: &mut Memory,
        parent: GroupAdmission,
        pid: u32,
    ) -> GroupAdmission {
        let epoch = acknowledged_pause(storage, memory, parent);
        let child = groups.prepare_image(parent.group(), pid, 1).unwrap();
        storage
            .prepare_private_fork(memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        groups.start(child).unwrap();
        storage.publish(child).unwrap();
        storage.resume_image(memory, parent, epoch).unwrap();
        child
    }

    /// A parent with private pages 2-3, `OLD` stored on page 2, and
    /// `alias` naming page 2's frame from page 3 as well, forked once.
    fn forked(alias: bool) -> (crate::memory_group::MemoryGroups, Storage, Memory, GroupAdmission, GroupAdmission) {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        written(&mut storage, &mut memory, parent, 2 * PAGE, OLD).unwrap();
        written(&mut storage, &mut memory, parent, UNTOUCHED_AT, UNTOUCHED).unwrap();
        if alias {
            let root = storage.descriptor(parent).unwrap().root;
            let entry = pte(&memory, root, 2);
            memory
                .atomic_store(root + layout::ROOT_HEADER_BYTES + 3 * 4, entry)
                .unwrap();
        }
        let child = fork(&mut groups, &mut storage, &mut memory, parent, 101);
        (groups, storage, memory, parent, child)
    }

    fn table(storage: &Storage, admission: GroupAdmission) -> u32 {
        storage.descriptor(admission).unwrap().root
    }

    #[test]
    fn child_write_gets_a_private_frame() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let (mine, theirs) = (table(&storage, parent), table(&storage, child));
        let old = pte(&memory, mine, 2) >> 16;
        assert_eq!(storage.cow_shares[old as usize], 2);
        let before = allocated(&mut storage, &mut memory);
        let copies = memory.copy_calls.len();
        written(&mut storage, &mut memory, child, 2 * PAGE, 0x600d).unwrap();
        assert_eq!(memory.copy_calls.len(), copies + 1);
        assert_eq!(storage.execution_word(&memory, parent, 2 * PAGE), Ok(OLD));
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE), Ok(0x600d));
        // The new frame carries every byte the write did not touch.
        let copied = pte(&memory, theirs, 2);
        let mut word = [0; 4];
        memory.read((copied & 0xffff0000) + UNTOUCHED_AT % PAGE, &mut word).unwrap();
        assert_eq!(u32::from_le_bytes(word), UNTOUCHED);
        assert_eq!(storage.execution_word(&memory, child, UNTOUCHED_AT), Ok(UNTOUCHED));
        assert_eq!(storage.execution_word(&memory, parent, UNTOUCHED_AT), Ok(UNTOUCHED));
        assert_eq!(copied & 0xffff, 3);
        assert_ne!(copied >> 16, old);
        assert!(payload(&storage, child).contains(&(copied >> 16)));
        assert_eq!(pte(&memory, mine, 2), old * PAGE | 3 | COPY_ON_WRITE);
        assert_eq!(storage.cow_shares[old as usize], 1);
        for admission in [parent, child] {
            assert!(!payload(&storage, admission).contains(&old));
        }
        assert_eq!(allocated(&mut storage, &mut memory), before + 1);
        // Page 3 was not written and is still shared by both.
        assert_eq!(pte(&memory, theirs, 3), pte(&memory, mine, 3));
        assert_eq!(storage.cow_shares[(pte(&memory, mine, 3) >> 16) as usize], 2);
    }

    #[test]
    fn sole_sharer_takes_the_frame_without_allocating() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let mine = table(&storage, parent);
        let old = pte(&memory, mine, 2) >> 16;
        written(&mut storage, &mut memory, child, 2 * PAGE, 0x600d).unwrap();
        let before = allocated(&mut storage, &mut memory);
        written(&mut storage, &mut memory, parent, 2 * PAGE, 0x7777).unwrap();
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(pte(&memory, mine, 2), old * PAGE | 3);
        assert!(payload(&storage, parent).contains(&old));
        assert_eq!(storage.cow_shares[old as usize], 0);
        assert_eq!(storage.execution_word(&memory, parent, 2 * PAGE), Ok(0x7777));
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE), Ok(0x600d));
    }

    #[test]
    fn parent_write_first_leaves_the_child_on_the_old_frame() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let (mine, theirs) = (table(&storage, parent), table(&storage, child));
        let old = pte(&memory, mine, 2) >> 16;
        let before = allocated(&mut storage, &mut memory);
        written(&mut storage, &mut memory, parent, 2 * PAGE, 0x7777).unwrap();
        let copied = pte(&memory, mine, 2);
        assert_ne!(copied >> 16, old);
        assert_eq!(copied & 0xffff, 3);
        assert!(payload(&storage, parent).contains(&(copied >> 16)));
        assert_eq!(pte(&memory, theirs, 2), old * PAGE | 3 | COPY_ON_WRITE);
        assert_eq!(storage.cow_shares[old as usize], 1);
        for admission in [parent, child] {
            assert!(!payload(&storage, admission).contains(&old));
        }
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE), Ok(OLD));
        assert_eq!(allocated(&mut storage, &mut memory), before + 1);
    }

    #[test]
    fn break_rewrites_every_alias_in_the_writer() {
        let (_groups, mut storage, mut memory, parent, child) = forked(true);
        let (mine, theirs) = (table(&storage, parent), table(&storage, child));
        let old = pte(&memory, mine, 2) >> 16;
        assert_eq!(pte(&memory, theirs, 3), pte(&memory, theirs, 2));
        // Two virtual aliases in one image are one sharer.
        assert_eq!(storage.cow_shares[old as usize], 2);
        written(&mut storage, &mut memory, child, 2 * PAGE, 0x600d).unwrap();
        assert_eq!(storage.execution_word(&memory, child, 3 * PAGE), Ok(0x600d));
        let copied = pte(&memory, theirs, 2);
        assert_eq!(pte(&memory, theirs, 3), copied);
        assert_eq!(copied & COPY_ON_WRITE, 0);
        written(&mut storage, &mut memory, child, 3 * PAGE + 4, 0x5eed).unwrap();
        assert_eq!(storage.execution_word(&memory, child, 2 * PAGE + 4), Ok(0x5eed));
        for page in [2, 3] {
            assert_eq!(pte(&memory, mine, page), old * PAGE | 3 | COPY_ON_WRITE);
            assert_eq!(storage.execution_word(&memory, parent, page * PAGE), Ok(OLD));
        }
        assert_eq!(storage.cow_shares[old as usize], 1);
    }

    #[test]
    fn break_with_three_sharers_leaves_two_on_the_old_frame() {
        let (mut groups, mut storage, mut memory, parent, first) = forked(false);
        let second = fork(&mut groups, &mut storage, &mut memory, parent, 102);
        let old = pte(&memory, table(&storage, parent), 2) >> 16;
        assert_eq!(storage.cow_shares[old as usize], 3);
        let before = allocated(&mut storage, &mut memory);
        written(&mut storage, &mut memory, first, 2 * PAGE, 0x600d).unwrap();
        assert_eq!(storage.cow_shares[old as usize], 2);
        assert_eq!(allocated(&mut storage, &mut memory), before + 1);
        assert_eq!(storage.execution_word(&memory, first, 2 * PAGE), Ok(0x600d));
        assert_ne!(pte(&memory, table(&storage, first), 2) >> 16, old);
        for admission in [parent, second] {
            assert_eq!(pte(&memory, table(&storage, admission), 2), old * PAGE | 3 | COPY_ON_WRITE);
            assert_eq!(storage.execution_word(&memory, admission, 2 * PAGE), Ok(OLD));
        }
    }

    #[test]
    fn break_alloc_failure_changes_nothing() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let unbroken = [custody(&storage, &memory, parent), custody(&storage, &memory, child)];
        let before = allocated(&mut storage, &mut memory);
        let copies = memory.copy_calls.len();
        memory.refuse_growth = true;
        assert_eq!(
            storage.break_copy_on_write(&mut memory, child, 2 * PAGE),
            Err(Errno::ENOMEM)
        );
        assert_eq!(
            written(&mut storage, &mut memory, child, 2 * PAGE, 0x600d),
            Err(Errno::ENOMEM)
        );
        assert_eq!(memory.copy_calls.len(), copies);
        assert_eq!(
            [custody(&storage, &memory, parent), custody(&storage, &memory, child)],
            unbroken
        );
        for admission in [parent, child] {
            assert_eq!(storage.execution_word(&memory, admission, 2 * PAGE), Ok(OLD));
            let root = table(&storage, admission);
            assert_eq!(pte(&memory, root, 2) & COPY_ON_WRITE, COPY_ON_WRITE);
            assert_eq!(memory.atomic_load(root + layout::ROOT_GROW_LOCK), Ok(0));
        }
        assert_eq!(allocated(&mut storage, &mut memory), before);
        // The refusal is retryable.
        memory.refuse_growth = false;
        written(&mut storage, &mut memory, child, 2 * PAGE, 0x600d).unwrap();
        assert_eq!(storage.execution_word(&memory, parent, 2 * PAGE), Ok(OLD));
    }

    #[test]
    fn break_passes_through_private_pages_and_checks_rights_and_custody() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let (mine, theirs) = (table(&storage, parent), table(&storage, child));
        let slot = |root: u32, page: u32| root + layout::ROOT_HEADER_BYTES + page * 4;
        // A page without the bit translates in place and allocates nothing.
        let before = allocated(&mut storage, &mut memory);
        let private = pte(&memory, mine, 0) & 0xffff0000;
        assert_eq!(storage.break_copy_on_write(&mut memory, parent, 12), Ok(private + 12));
        // Read-only copy-on-write pages break and keep their rights.
        let shared = pte(&memory, theirs, 3);
        memory.atomic_store(slot(theirs, 3), shared & !2).unwrap();
        let physical = storage.break_copy_on_write(&mut memory, child, 3 * PAGE + 8).unwrap();
        assert_eq!(pte(&memory, theirs, 3), physical - 8 | 1);
        assert_eq!(allocated(&mut storage, &mut memory), before + 1);
        // PROT_NONE is a fault, not a break.
        let unreadable = pte(&memory, theirs, 2) & !3;
        memory.atomic_store(slot(theirs, 2), unreadable).unwrap();
        let held = custody(&storage, &memory, child);
        assert_eq!(storage.break_copy_on_write(&mut memory, child, 2 * PAGE), Err(Errno::EFAULT));
        assert_eq!(custody(&storage, &memory, child), held);
        // A busy root lock is retryable.
        memory.atomic_store(mine + layout::ROOT_GROW_LOCK, 1).unwrap();
        assert_eq!(storage.break_copy_on_write(&mut memory, parent, 2 * PAGE), Err(Errno::EAGAIN));
        memory.atomic_store(mine + layout::ROOT_GROW_LOCK, 0).unwrap();
        assert_eq!(pte(&memory, mine, 2) & COPY_ON_WRITE, COPY_ON_WRITE);
    }

    /// The custody counter against a recount of every nonzero count.
    fn custody_frames(storage: &Storage) -> u32 {
        let counted = storage.cow_shares.iter().filter(|sharers| **sharers != 0).count() as u32;
        assert_eq!(storage.cow_shares.frames(), counted);
        counted
    }

    #[test]
    fn a_copy_out_into_a_group_with_no_custody_reads_no_page_table() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let root = table(&storage, parent);
        assert_eq!(custody_frames(&storage), 0);
        memory.watch_loads(root);
        copied_out(&mut storage, &mut memory, parent, 0, u64::from(4 * PAGE)).unwrap();
        assert_eq!(memory.watched_loads(), 0);
        // After a fork the same copy-out walks the range and breaks.
        let _child = fork(&mut groups, &mut storage, &mut memory, parent, 101);
        assert_ne!(custody_frames(&storage), 0);
        memory.watch_loads(root);
        copied_out(&mut storage, &mut memory, parent, u64::from(2 * PAGE), 4).unwrap();
        assert_ne!(memory.watched_loads(), 0);
        assert_eq!(pte(&memory, root, 2) & COPY_ON_WRITE, 0);
    }

    #[test]
    fn the_custody_counter_stays_exact_across_fork_break_drop_and_cancel() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        assert_eq!(custody_frames(&storage), 0);
        // Fork aliases pages 2 and 3.
        let child = fork(&mut groups, &mut storage, &mut memory, parent, 101);
        assert_eq!(custody_frames(&storage), 2);
        // A second fork adds a share to each frame, not a frame.
        let second = fork(&mut groups, &mut storage, &mut memory, parent, 102);
        assert_eq!(custody_frames(&storage), 2);
        // A break with other sharers leaves the frame in custody.
        written(&mut storage, &mut memory, child, 2 * PAGE, 1).unwrap();
        assert_eq!(custody_frames(&storage), 2);
        written(&mut storage, &mut memory, second, 2 * PAGE, 2).unwrap();
        assert_eq!(custody_frames(&storage), 2);
        // The sole sharer takes the frame out of custody.
        written(&mut storage, &mut memory, parent, 2 * PAGE, 3).unwrap();
        assert_eq!(custody_frames(&storage), 1);
        // An unpublished child of a paused parent, cancelled: the frame it
        // first aliased (the parent's private page 2) goes back.
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let unpublished = groups.prepare_image(parent.group(), 103, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, unpublished, &[(parent.record(), 16)], true)
            .unwrap();
        assert_eq!(custody_frames(&storage), 2);
        storage.cancel_unpublished(&mut memory, unpublished).unwrap();
        assert_eq!(custody_frames(&storage), 1);
        storage.resume_image(&mut memory, parent, epoch).unwrap();
        // Page 3 is shared three ways. Two unmaps leave the last sharer
        // holding it; that sharer's unmap frees it.
        let unmap = Effect::Unmap { addr: 3 * PAGE as usize, len: PAGE as usize };
        for (admission, token) in [(child, 1), (second, 2)] {
            super::super::lifecycle_tests::change_mapping(&mut storage, &mut memory, admission, token, unmap);
            assert_eq!(custody_frames(&storage), 1);
        }
        super::super::lifecycle_tests::change_mapping(&mut storage, &mut memory, parent, 3, unmap);
        assert_eq!(custody_frames(&storage), 0);
    }

    #[test]
    fn a_corrupt_break_contains_the_image_and_a_poisoned_owner_refuses_every_break() {
        let (_groups, mut storage, mut memory, parent, child) = forked(false);
        let mine = table(&storage, parent);
        let slot = mine + layout::ROOT_HEADER_BYTES;
        // A marked frame with no custody count is corruption. Like growth,
        // the break contains the image instead of letting it run on.
        let entry = pte(&memory, mine, 0);
        memory.atomic_store(slot, entry | COPY_ON_WRITE).unwrap();
        let held = custody(&storage, &memory, parent);
        assert_eq!(storage.break_copy_on_write(&mut memory, parent, 0), Err(Errno::EIO));
        assert_eq!(custody(&storage, &memory, parent), held);
        assert_eq!(memory.atomic_load(mine + layout::ROOT_GROW_LOCK), Ok(0));
        assert_eq!(memory.atomic_load(mine + layout::ROOT_RUN), Ok(0));
        assert_eq!(storage.descriptor(parent), Err(Errno::EIO));
        assert_eq!(storage.break_copy_on_write(&mut memory, parent, 2 * PAGE), Err(Errno::EFAULT));
        // The child is another image and keeps running.
        let theirs = table(&storage, child);
        assert_ne!(memory.atomic_load(theirs + layout::ROOT_RUN), Ok(0));
        // A poisoned owner refuses every break, with no change.
        storage.poisoned = true;
        let before = pte(&memory, theirs, 2);
        assert_eq!(storage.break_copy_on_write(&mut memory, child, 2 * PAGE), Err(Errno::EIO));
        assert_eq!(
            copied_out(&mut storage, &mut memory, child, u64::from(2 * PAGE), 4),
            Err(Errno::EIO)
        );
        assert_eq!(pte(&memory, theirs, 2), before);
    }

    #[test]
    fn write_only_aliases_break_for_guest_and_kernel_writes_and_keep_their_rights() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        written(&mut storage, &mut memory, parent, 2 * PAGE, OLD).unwrap();
        // mmap or mprotect with PROT_WRITE alone leaves rights 2.
        let mine = table(&storage, parent);
        let slot = mine + layout::ROOT_HEADER_BYTES + 2 * 4;
        memory.atomic_store(slot, pte(&memory, mine, 2) & !1).unwrap();
        let child = fork(&mut groups, &mut storage, &mut memory, parent, 101);
        let theirs = table(&storage, child);
        let old = pte(&memory, mine, 2) >> 16;
        for root in [mine, theirs] {
            assert_eq!(pte(&memory, root, 2), old * PAGE | 2 | COPY_ON_WRITE);
        }
        let word = |memory: &Memory, physical: u32| {
            let mut bytes = [0; 4];
            memory.read(physical, &mut bytes).unwrap();
            u32::from_le_bytes(bytes)
        };
        // A guest store breaks through the kernel: a new frame, the bytes
        // copied, the rights kept.
        let physical = storage
            .break_copy_on_write_for_guest(&mut memory, child, 2 * PAGE + 4)
            .unwrap();
        let copied = pte(&memory, theirs, 2);
        assert_eq!(copied, physical - 4 | 2);
        assert_ne!(copied >> 16, old);
        assert_eq!(word(&memory, copied & 0xffff0000), OLD);
        memory.atomic_store(physical - 4, 0x600d).unwrap();
        assert_eq!(word(&memory, old * PAGE), OLD);
        assert_eq!(pte(&memory, mine, 2), old * PAGE | 2 | COPY_ON_WRITE);
        assert_eq!(storage.cow_shares[old as usize], 1);
        // A kernel copy-out into the parent's write-only page breaks it too:
        // the sole sharer takes the frame in place.
        let before = allocated(&mut storage, &mut memory);
        storage
            .break_copy_on_write_range(&mut memory, parent, u64::from(2 * PAGE), 4)
            .unwrap();
        assert_eq!(pte(&memory, mine, 2), old * PAGE | 2);
        assert_eq!(storage.cow_shares[old as usize], 0);
        assert!(payload(&storage, parent).contains(&old));
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(word(&memory, copied & 0xffff0000), 0x600d);
    }

    #[test]
    fn break_refuses_a_marked_shared_object_frame() {
        let (_groups, mut storage, mut memory, parent) = running();
        let root = storage.descriptor(parent).unwrap().root;
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let model =
            crate::memory::GroupSharedMapping::new(parent.record().group, 900, PAGE as usize)
                .unwrap();
        let change = Description {
            token: 900,
            receipt: parent.record(),
            effect: Effect::Map {
                addr: 4 * PAGE as usize,
                len: PAGE as usize,
                prot: 3,
                flags: wasm_posix_shared::mmap::MAP_SHARED | wasm_posix_shared::mmap::MAP_ANONYMOUS,
            },
            population_address: 0,
            population_length: 0,
            shared_object: 900,
            shared_length: u64::from(PAGE),
            shared_offset: 0,
        };
        storage
            .stage_mapping(&mut memory, parent, epoch, change, Some(&model))
            .unwrap();
        storage.publish_mapping(&mut memory, parent, 900).unwrap();
        model
            .install_physical(storage.mapping_binding(parent, 900).unwrap().unwrap())
            .unwrap();
        storage.finish_mapping(&mut memory, parent, 900).unwrap();
        storage.resume_image(&mut memory, parent, epoch).unwrap();
        let entry = pte(&memory, root, 4);
        let before = allocated(&mut storage, &mut memory);
        assert_eq!(
            storage.break_copy_on_write(&mut memory, parent, 4 * PAGE),
            Ok(entry & 0xffff0000)
        );
        memory
            .atomic_store(root + layout::ROOT_HEADER_BYTES + 4 * 4, entry | COPY_ON_WRITE)
            .unwrap();
        storage.cow_shares.set((entry >> 16) as usize, 2);
        assert_eq!(
            storage.break_copy_on_write(&mut memory, parent, 4 * PAGE),
            Err(Errno::EIO)
        );
        assert_eq!(pte(&memory, root, 4), entry | COPY_ON_WRITE);
        assert_eq!(allocated(&mut storage, &mut memory), before);
    }

    #[test]
    fn a_cancelled_child_of_a_resumed_parent_leaves_it_one_share() {
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let root = storage.descriptor(parent).unwrap().root;
        let before = allocated(&mut storage, &mut memory);
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16)], true)
            .unwrap();
        let frame = pte(&memory, root, 2) >> 16;
        // The parent runs again before the unpublished child is cancelled,
        // so it cannot be restored exactly: it keeps the bit, sole sharer.
        storage.resume_image(&mut memory, parent, epoch).unwrap();
        let release = storage.plan_share_release(&memory, storage.owned(child).unwrap().image).unwrap();
        assert!(release.shares.iter().all(|(_, share)| matches!(share, Share::Keep(1))));
        storage.cancel_unpublished(&mut memory, child).unwrap();
        assert_eq!(storage.cow_shares[frame as usize], 1);
        assert_eq!(pte(&memory, root, 2), frame * PAGE | 3 | COPY_ON_WRITE);
        assert!(!payload(&storage, parent).contains(&frame));
        assert_eq!(allocated(&mut storage, &mut memory), before);
        // Its next write takes the frame in place.
        written(&mut storage, &mut memory, parent, 2 * PAGE, 9).unwrap();
        assert_eq!(allocated(&mut storage, &mut memory), before);
        assert_eq!(pte(&memory, root, 2), frame * PAGE | 3);
        assert!(payload(&storage, parent).contains(&frame));
        assert_eq!(storage.cow_shares[frame as usize], 0);
    }

    #[test]
    fn fork_copies_an_observed_frame_that_is_already_copy_on_write() {
        let (mut groups, mut storage, mut memory, parent, first) = forked(false);
        let root = table(&storage, parent);
        let frames = [2, 3].map(|page| pte(&memory, root, page) >> 16);
        let before = allocated(&mut storage, &mut memory);
        // The second fork's channel now lies on pages 2-3, which the first
        // fork aliased. The second child gets copies; the parent keeps its
        // marked entries and the count is unchanged.
        let epoch = acknowledged_pause(&mut storage, &mut memory, parent);
        let second = groups.prepare_image(parent.group(), 102, 1).unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, second, &[(parent.record(), 2 * PAGE + 16)], true)
            .unwrap();
        let theirs = table(&storage, second);
        for (page, frame) in [2, 3].into_iter().zip(frames) {
            assert_eq!(pte(&memory, root, page), frame * PAGE | 3 | COPY_ON_WRITE);
            assert_eq!(storage.cow_shares[frame as usize], 2);
            let copy = pte(&memory, theirs, page);
            assert_ne!(copy >> 16, frame);
            assert_eq!(copy & 0xffff, 3);
            assert!(payload(&storage, second).contains(&(copy >> 16)));
        }
        let mut word = [0; 4];
        memory.read(pte(&memory, theirs, 2) & 0xffff0000, &mut word).unwrap();
        assert_eq!(u32::from_le_bytes(word), OLD);
        // Control, two scratch pages and the copies (pages 2-3 and any
        // fork-save page below the channel).
        let copies = payload(&storage, second).len() as u32;
        assert!(copies >= 2);
        assert_eq!(allocated(&mut storage, &mut memory), before + 3 + copies);
        // Cancelling it restores nothing the first fork shared.
        storage.cancel_unpublished(&mut memory, second).unwrap();
        assert_eq!(allocated(&mut storage, &mut memory), before);
        for (page, frame) in [2, 3].into_iter().zip(frames) {
            assert_eq!(pte(&memory, root, page), frame * PAGE | 3 | COPY_ON_WRITE);
            assert_eq!(storage.cow_shares[frame as usize], 2);
        }
        storage.resume_image(&mut memory, parent, epoch).unwrap();
        let _ = first;
    }
}
