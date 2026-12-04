//! Fork selects/copies private frames in the kernel. Pointers stay virtual;
//! shared objects retain the same physical pages and their exact ownership.
use super::*;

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

    pub(crate) fn write_execution_word(&self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32, value: u32,
    ) -> Result<(), Errno> {
        let physical = self.execution_word_address(memory, admission, address, 3)?;
        memory.atomic_store(physical, value)
    }

    pub(crate) fn compare_exchange_execution_word(&self, memory: &mut impl PhysicalMemory,
        admission: GroupAdmission, address: u32, expected: u32, value: u32,
    ) -> Result<u32, Errno> {
        let physical = self.execution_word_address(memory, admission, address, 3)?;
        memory.atomic_compare_exchange(physical, expected, value)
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
        let physical = |address: u32| -> Result<u32, Errno> {
            if address % 4 != 0 || address / PAGE >= extent {
                return Err(Errno::EFAULT);
            }
            let entry = memory.atomic_load(root + layout::ROOT_HEADER_BYTES + address / PAGE * 4)?;
            let frame = entry >> 16;
            // A private page of this child only: never write through a
            // shared object's frame.
            if entry & 0xffff != 3 || !image.payload.contains(&frame) || frame >= frames {
                return Err(Errno::EFAULT);
            }
            Ok(frame * PAGE + address % PAGE)
        };
        let mut copies = [(0, 0); WORDS.len()];
        for (copy, distance) in copies.iter_mut().zip(WORDS) {
            let source = from.checked_sub(distance).ok_or(Errno::EFAULT)?;
            let target = to.checked_sub(distance).ok_or(Errno::EFAULT)?;
            *copy = (physical(target)?, memory.atomic_load(physical(source)?)?);
        }
        for (target, value) in copies {
            memory.atomic_store(target, value)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_private_fork(
        &mut self,
        memory: &mut impl PhysicalMemory,
        parent: GroupAdmission,
        epoch: u32,
        child: GroupAdmission,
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
        let root = image.allocation.ok_or(Errno::EIO)?.controls.address();
        let mut copies = IoBuffer::try_filled(self.maximum_pages as usize, u32::MAX)?;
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
            let mut private_count = 0;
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
                    if !shared.contains_key(&id) {
                        let member = PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(id, 0)?;
                        let owner = PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(child_key, 0)?;
                        shared.publish_io(member);
                        shared_owners.push((id, owner));
                    }
                } else if copies[physical as usize] == u32::MAX {
                    copies[physical as usize] = private_count;
                    private_count += 1;
                }
                Ok(())
            })?;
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
                },
            )?;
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
                    let page = if index == u32::MAX {
                        physical
                    } else {
                        image.payload[index as usize]
                    };
                    page * PAGE | (entry & 3)
                });
                initialize_unpublished_root(memory, child_root, image.layout, ptes)?;
                initialize_replica(
                    memory,
                    self.replicas.get(&receipt.serial).unwrap(),
                    child_root,
                )
            })();
            if let Err(error) = initialized {
                self.contain_image(memory, child_key);
                return Err(error);
            }
            Ok(receipt.serial)
        })();
        memory.atomic_store(root + layout::ROOT_GROW_LOCK, 0)?;
        memory.atomic_notify(root + layout::ROOT_GROW_LOCK, 1)?;
        prepared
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
    use super::super::lifecycle_tests::running;
    use super::*;
    use crate::group_memory_change::{Description, Effect};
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
            .prepare_private_fork(&mut memory, parent, epoch, child)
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
            .prepare_private_fork(&mut memory, parent, epoch, child)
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
            .prepare_private_fork(&mut memory, parent, epoch, child)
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
        assert_eq!(storage.prepare_private_fork(&mut memory, parent, epoch, child), Err(Errno::EIO));
        assert_eq!(storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages, before);
        assert_eq!(storage.descriptor(child), Err(Errno::ESRCH));
        assert_eq!(memory.atomic_load(root.root + layout::ROOT_GROW_LOCK).unwrap(), 0);
    }

    #[test]
    fn fork_copies_private_aliases_once_and_preserves_holes_and_prot_none() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let root = storage.descriptor(parent).unwrap();
        let original = pte(&memory, root.root, 0) & 0xffff0000;
        memory.write(original, b"parent").unwrap();
        memory
            .atomic_store(root.root + layout::ROOT_HEADER_BYTES, original)
            .unwrap();
        memory
            .atomic_store(root.root + layout::ROOT_HEADER_BYTES + 4, original | 1)
            .unwrap();
        memory.atomic_store(root.root, 3).unwrap();
        let epoch = storage.begin_image_pause(&mut memory, parent).unwrap();
        let child = groups.prepare_image(parent.group(), 101, 1).unwrap();
        let before = storage
            .pool()
            .unwrap()
            .snapshot(&mut memory)
            .unwrap()
            .allocated_pages;
        assert_eq!(
            storage.prepare_private_fork(&mut memory, parent, epoch, child),
            Err(Errno::EAGAIN)
        );
        assert_eq!(
            storage
                .pool()
                .unwrap()
                .snapshot(&mut memory)
                .unwrap()
                .allocated_pages,
            before
        );
        memory
            .atomic_store(root.replica + layout::REPLICA_ACK, epoch)
            .unwrap();
        storage
            .prepare_private_fork(&mut memory, parent, epoch, child)
            .unwrap();
        let descriptor = storage.descriptor(child).unwrap();
        let copied = pte(&memory, descriptor.root, 0);
        assert_ne!(copied, original);
        assert_eq!(copied & 3, 0);
        assert_eq!(pte(&memory, descriptor.root, 1), copied | 1);
        assert_eq!(pte(&memory, descriptor.root, 2), 0);
        assert_eq!(memory.atomic_load(descriptor.root).unwrap(), 3);
        let mut bytes = [0; 6];
        memory.read(copied & 0xffff0000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"parent");
        memory.write(copied & 0xffff0000, b"child!").unwrap();
        memory.read(original, &mut bytes).unwrap();
        assert_eq!(&bytes, b"parent");
        assert_eq!(
            storage
                .pool()
                .unwrap()
                .snapshot(&mut memory)
                .unwrap()
                .allocated_pages,
            before + 4
        );
        storage.cancel_unpublished(&mut memory, child).unwrap();
        assert_eq!(
            storage
                .pool()
                .unwrap()
                .snapshot(&mut memory)
                .unwrap()
                .allocated_pages,
            before
        );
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
            .prepare_private_fork(&mut memory, parent, epoch, child)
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
}
