//! Per-process resident pages, counted from the published page table.
//!
//! A resident page is a well-formed in-extent PTE whose frame is still in this
//! image's private payload or an attached shared object, or a marked PTE whose
//! frame is in copy-on-write custody. Aliases count once per virtual page. A
//! frame fork aliased counts fully in every image that names it, as the resident
//! size on macOS, Linux and the BSDs counts a page in each process that maps it. Charged frames
//! with no PTE, control pages, and the group's pool high-water mark are not
//! part of the address space.

use super::super::physical::{visit_nonzero, PagePool, PhysicalMemory};
use super::super::ImageKey;
use super::*;
use crate::IoBuffer;
use wasm_posix_shared::program_extensions::memory_group_v3 as layout;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AddressSpacePages {
    pub virtual_pages: u32,
    pub resident_pages: u32,
}

impl Storage {
    /// `ESRCH` when this generation has no image. `EAGAIN` when the root lock
    /// is held or the published extent moves during the walk. `EIO` when the
    /// pool or a PTE is not something this image can own.
    pub(crate) fn resident_address_bytes(
        &self,
        memory: &impl PhysicalMemory,
        pid: u32,
        generation: u64,
    ) -> Result<AddressSpacePages, Errno> {
        if self.poisoned || self.pool.as_ref().is_some_and(PagePool::is_poisoned) {
            return Err(Errno::EIO);
        }
        let key = ImageKey { pid, generation };
        let (root, maximum, mut custody, objects) = {
            let image = self.images.get(&key).ok_or(Errno::ESRCH)?;
            if image.mapping.as_ref().is_some_and(|mapping| mapping.publication_locked()) {
                return Err(Errno::EAGAIN);
            }
            let root = image.allocation.ok_or(Errno::EAGAIN)?.controls.address();
            let mut payload = IoBuffer::try_with_capacity(image.payload.len())?;
            payload.extend_from_slice(&image.payload);
            let mut objects = IoBuffer::try_with_capacity(image.objects.len())?;
            for id in image.objects.keys() {
                objects.try_push(*id)?;
            }
            let mut custody = IoBuffer::try_filled(self.maximum_pages as usize, false)?;
            for frame in payload.iter().copied() {
                charge(&mut custody, frame)?;
            }
            (root, image.layout.maximum_pages, custody, objects)
        };
        for id in objects.iter().copied() {
            let pages = self.objects.get(&id).ok_or(Errno::EIO)?;
            let mut invalid = false;
            pages.pages.with_pages(|_, frames| {
                for frame in frames.iter().copied() {
                    if charge(&mut custody, frame).is_err() {
                        invalid = true;
                        break;
                    }
                }
            })?;
            if invalid {
                return Err(Errno::EIO);
            }
        }
        if memory.atomic_load(root + layout::ROOT_GROW_LOCK)? != 0 {
            return Err(Errno::EAGAIN);
        }
        let extent = memory.atomic_load(root)?;
        if extent > maximum || memory.atomic_load(root + 4)? != maximum {
            return Err(Errno::EIO);
        }
        let mut resident_pages = 0u32;
        // This walk holds no growth lock, so a peer can grow the backing
        // meanwhile. Frames below a size already read stay in bounds; read
        // it again only for a frame past it, not once per entry.
        let mut physical_pages = memory.current_pages()?;
        visit_nonzero(memory, root + layout::ROOT_HEADER_BYTES, extent, |index, entry| {
            let physical = entry >> 16;
            if physical >= physical_pages {
                physical_pages = memory.current_pages()?;
            }
            // Custody is exclusive: a marked entry's frame is in no payload
            // or object, and an unmarked entry's frame is in one of them.
            let held = if entry & super::COPY_ON_WRITE != 0 {
                custody.get(physical as usize) == Some(&false)
                    && self.cow_shares[physical as usize] != 0
            } else {
                custody.get(physical as usize) == Some(&true)
            };
            if entry & 0xfff8 != 0
                || physical == 0
                || physical >= physical_pages
                || physical >= self.maximum_pages
                || index >= extent
                || !held
            {
                return Err(Errno::EIO);
            }
            resident_pages = resident_pages.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            Ok(())
        })
        .map_err(|error| if error == Errno::EINVAL { Errno::EIO } else { error })?;
        let image = self.images.get(&key).ok_or(Errno::EAGAIN)?;
        if image.mapping.as_ref().is_some_and(|mapping| mapping.publication_locked())
            || memory.atomic_load(root + layout::ROOT_GROW_LOCK)? != 0
            || memory.atomic_load(root)? != extent
        {
            return Err(Errno::EAGAIN);
        }
        if self.poisoned
            || self.pool.as_ref().is_some_and(PagePool::is_poisoned)
            || memory.atomic_load(root + 4)? != maximum
        {
            return Err(Errno::EIO);
        }
        Ok(AddressSpacePages { virtual_pages: extent, resident_pages })
    }
}

fn charge(custody: &mut [bool], frame: u32) -> Result<(), Errno> {
    let slot = custody.get_mut(frame as usize).ok_or(Errno::EIO)?;
    *slot = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle_tests::running;
    use super::*;
    use crate::group_memory_change::{Description, Effect};
    use crate::memory_group::physical::tests::Memory;
    use wasm_posix_shared::program_extensions::memory_group_v3 as layout;

    const PAGE: u32 = layout::PAGE_BYTES;

    fn pages(storage: &Storage, memory: &Memory, pid: u32, generation: u64) -> AddressSpacePages {
        storage.resident_address_bytes(memory, pid, generation).unwrap()
    }

    fn pause(storage: &mut Storage, memory: &mut Memory, admission: GroupAdmission) -> u32 {
        let epoch = storage.begin_image_pause(memory, admission).unwrap();
        let descriptor = storage.descriptor(admission).unwrap();
        memory.atomic_store(descriptor.replica + layout::REPLICA_ACK, epoch).unwrap();
        epoch
    }

    fn description(admission: GroupAdmission, token: u64, effect: Effect) -> Description {
        Description {
            token,
            receipt: admission.record(),
            effect,
            population_address: 0,
            population_length: 0,
            shared_object: 0,
            shared_length: 0,
            shared_offset: 0,
        }
    }

    fn publish(storage: &mut Storage, memory: &mut Memory, admission: GroupAdmission, epoch: u32, change: Description) {
        let token = change.token;
        storage.stage_mapping(memory, admission, epoch, change, None).unwrap();
        storage.publish_mapping(memory, admission, token).unwrap();
        storage.finish_mapping(memory, admission, token).unwrap();
        storage.resume_image(memory, admission, epoch).unwrap();
    }

    #[test]
    fn the_walk_reads_the_backing_size_once_unless_a_frame_passes_it() {
        let (_groups, mut storage, mut memory, admission) = running();
        assert_eq!(storage.grow_private(&mut memory, admission, 6), Ok(2));
        // One query bounds the table walk; the other checks frames. Neither
        // grows with the number of resident pages.
        memory.current_pages_calls.set(0);
        assert_eq!(pages(&storage, &memory, 100, 1).resident_pages, 8);
        assert_eq!(memory.current_pages_calls.get(), 2);
        // Report a smaller size first, as if a peer grew during the walk.
        let root = storage.descriptor(admission).unwrap().root;
        let first = memory.atomic_load(root + layout::ROOT_HEADER_BYTES).unwrap() >> 16;
        memory.next_reported_pages.set(Some(first));
        memory.current_pages_calls.set(0);
        assert_eq!(pages(&storage, &memory, 100, 1).resident_pages, 8);
        assert_eq!(memory.current_pages_calls.get(), 3);
    }

    #[test]
    fn initial_pages_are_resident_and_a_hole_is_virtual_but_not_backed() {
        let (_groups, mut storage, mut memory, admission) = running();
        let before = pages(&storage, &memory, 100, 1);
        assert_eq!(before, AddressSpacePages { virtual_pages: 2, resident_pages: 2 });
        assert_eq!(storage.grow_private(&mut memory, admission, 2), Ok(2));
        assert_eq!(pages(&storage, &memory, 100, 1).resident_pages, 4);
        let charged = storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages;
        let root = storage.descriptor(admission).unwrap().root;
        let frame = memory.atomic_load(root + layout::ROOT_HEADER_BYTES).unwrap() & 0xffff0000;
        memory.fill(frame, PAGE, 0).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1).resident_pages, 4);
        let epoch = pause(&mut storage, &mut memory, admission);
        publish(&mut storage, &mut memory, admission, epoch, description(admission, 7, Effect::Unmap {
            addr: 2 * PAGE as usize,
            len: PAGE as usize,
        }));
        let after = pages(&storage, &memory, 100, 1);
        assert_eq!(after, AddressSpacePages { virtual_pages: 4, resident_pages: 3 });
        assert_eq!(storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages, charged);
        let epoch = pause(&mut storage, &mut memory, admission);
        publish(&mut storage, &mut memory, admission, epoch, description(admission, 8, Effect::Protect {
            addr: 0,
            len: PAGE as usize,
            prot: 0,
        }));
        assert_eq!(pages(&storage, &memory, 100, 1), after);
        assert_eq!(memory.atomic_load(root + layout::ROOT_HEADER_BYTES).unwrap() & 3, 0);
    }

    #[test]
    fn aliases_count_per_virtual_page_and_unmapped_object_pages_do_not() {
        let (_groups, mut storage, mut memory, admission) = running();
        let epoch = pause(&mut storage, &mut memory, admission);
        let model = crate::memory::GroupSharedMapping::new(admission.record().group, 100, 3 * PAGE as usize).unwrap();
        let mut first = description(admission, 100, Effect::Map {
            addr: 4 * PAGE as usize,
            len: PAGE as usize,
            prot: 3,
            flags: wasm_posix_shared::mmap::MAP_SHARED,
        });
        first.shared_object = 100;
        first.shared_length = 3 * u64::from(PAGE);
        first.shared_offset = u64::from(PAGE);
        first.population_length = 3 * PAGE as usize;
        let before = storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages;
        storage.stage_mapping(&mut memory, admission, epoch, first, Some(&model)).unwrap();
        storage.populate_mapping(&mut memory, admission, 100, 0, b"head").unwrap();
        storage.publish_mapping(&mut memory, admission, 100).unwrap();
        model.install_physical(storage.mapping_binding(admission, 100).unwrap().unwrap()).unwrap();
        storage.finish_mapping(&mut memory, admission, 100).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1), AddressSpacePages { virtual_pages: 5, resident_pages: 3 });
        let mut alias = description(admission, 101, Effect::Map {
            addr: 6 * PAGE as usize,
            len: PAGE as usize,
            prot: 1,
            flags: wasm_posix_shared::mmap::MAP_SHARED,
        });
        alias.shared_object = 100;
        alias.shared_length = 3 * u64::from(PAGE);
        storage.stage_mapping(&mut memory, admission, epoch, alias, Some(&model)).unwrap();
        storage.publish_mapping(&mut memory, admission, 101).unwrap();
        storage.finish_mapping(&mut memory, admission, 101).unwrap();
        storage.resume_image(&mut memory, admission, epoch).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1), AddressSpacePages { virtual_pages: 7, resident_pages: 4 });
        assert_eq!(storage.pool().unwrap().snapshot(&mut memory).unwrap().allocated_pages, before + 3);
    }

    #[test]
    fn threads_share_one_total_and_a_sibling_private_page_does_not() {
        let (mut groups, mut storage, mut memory, parent) = running();
        let before = pages(&storage, &memory, 100, 1);
        let thread = groups.prepare_thread(parent, 101).unwrap();
        storage.prepare_thread(&mut memory, thread).unwrap();
        groups.start(thread).unwrap();
        storage.publish(thread).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1), before);
        let epoch = pause(&mut storage, &mut memory, parent);
        let replica = storage.descriptor(parent).unwrap().replica;
        memory.atomic_store(replica + layout::REPLICA_ACK, epoch).unwrap();
        let thread_replica = storage.descriptor(thread).unwrap().replica;
        memory.atomic_store(thread_replica + layout::REPLICA_ACK, epoch).unwrap();
        let child = groups.prepare_image(parent.group(), 102, 1).unwrap();
        storage.prepare_private_fork(&mut memory, parent, epoch, child, &[(parent.record(), 16), (thread.record(), 16)], 16, true).unwrap();
        storage.resume_image(&mut memory, parent, epoch).unwrap();
        assert_eq!(pages(&storage, &memory, 102, 1), before);
        assert_eq!(storage.grow_private(&mut memory, parent, 1), Ok(2));
        assert_eq!(pages(&storage, &memory, 100, 1).resident_pages, before.resident_pages + 1);
        assert_eq!(pages(&storage, &memory, 102, 1), before);
    }

    #[test]
    fn exec_generation_and_retirement_select_the_live_table() {
        let (mut groups, mut storage, mut memory, current) = running();
        assert_eq!(storage.grow_private(&mut memory, current, 2), Ok(2));
        let grown = pages(&storage, &memory, 100, 1);
        assert_eq!(grown.resident_pages, 4);
        let replacement = groups.prepare_image(current.group(), 100, 2).unwrap();
        storage.prepare_image(&mut memory, replacement, ImageLayout {
            initial_pages: 1,
            maximum_pages: 32,
            scratch_bytes: PAGE,
        }).unwrap();
        let fresh = pages(&storage, &memory, 100, 2);
        assert_eq!(fresh, AddressSpacePages { virtual_pages: 1, resident_pages: 1 });
        assert_eq!(pages(&storage, &memory, 100, 1), grown);
        storage.note_quiescent(&mut memory, current).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1), grown);
        storage.revoke_source(&mut memory, current).unwrap();
        storage.release_stopped_image(&mut memory, current).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::ESRCH));
        assert_eq!(pages(&storage, &memory, 100, 2), fresh);
        assert_eq!(storage.resident_address_bytes(&memory, 100, 9), Err(Errno::ESRCH));
    }

    #[test]
    fn a_held_root_or_a_malformed_pte_is_not_a_number() {
        let (_groups, storage, mut memory, admission) = running();
        let root = storage.descriptor(admission).unwrap().root;
        memory.atomic_store(root + layout::ROOT_GROW_LOCK, 1).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::EAGAIN));
        memory.atomic_store(root + layout::ROOT_GROW_LOCK, 0).unwrap();
        let saved = memory.atomic_load(root).unwrap();
        memory.atomic_store(root, 33).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::EIO));
        memory.atomic_store(root, saved).unwrap();
        memory.atomic_store(root + 4, 31).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::EIO));
        memory.atomic_store(root + 4, 32).unwrap();
        let pte = root + layout::ROOT_HEADER_BYTES;
        let entry = memory.atomic_load(pte).unwrap();
        memory.atomic_store(pte, entry | 8).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::EIO));
        memory.atomic_store(pte, 30 * PAGE | 3).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::EIO));
        memory.atomic_store(pte, entry).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1).resident_pages, 2);
    }

    #[test]
    fn a_copy_on_write_frame_is_resident_in_every_image_that_names_it() {
        use super::super::lifecycle_tests::fork_published;
        let (mut groups, mut storage, mut memory, parent) = running();
        assert_eq!(storage.grow_private(&mut memory, parent, 2), Ok(2));
        let before = pages(&storage, &memory, 100, 1);
        assert_eq!(before, AddressSpacePages { virtual_pages: 4, resident_pages: 4 });
        let child = fork_published(&mut groups, &mut storage, &mut memory, parent, 101);
        // A shared frame counts fully in each image that names it.
        assert_eq!(pages(&storage, &memory, 100, 1), before);
        assert_eq!(pages(&storage, &memory, 101, 1), before);
        storage.write_execution_word(&mut memory, child, 2 * PAGE, 1).unwrap();
        assert_eq!(pages(&storage, &memory, 100, 1), before);
        assert_eq!(pages(&storage, &memory, 101, 1), before);
        // A marked entry naming a frame outside custody is not a number.
        let root = storage.descriptor(parent).unwrap().root;
        let slot = root + layout::ROOT_HEADER_BYTES;
        let own = memory.atomic_load(slot).unwrap();
        memory.atomic_store(slot, own | COPY_ON_WRITE).unwrap();
        assert_eq!(storage.resident_address_bytes(&memory, 100, 1), Err(Errno::EIO));
        memory.atomic_store(slot, own).unwrap();
    }
}
