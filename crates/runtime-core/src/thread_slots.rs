//! The memory a process sets aside for each of its threads.
//!
//! A thread needs room in the process's memory that the program does not
//! know about: its TLS block, a page the fork code uses, and its syscall
//! channel. That room is a slot. The kernel hands one out with each new
//! thread and takes it back when the host has proof that the thread's Worker
//! can no longer write to it. A `vfork` child, which runs in its parent's
//! memory, gets a slot of the parent too; it does not count as a thread.
//!
//! The host never touches a slot before the Worker that uses it.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use wasm_posix_shared::Errno;
use wasm_posix_shared::process_memory::{PAGES_PER_THREAD_SLOT, THREAD_SLOT_CHANNEL_PRIMARY_PAGE};
use wasm_posix_shared::retirement::WORD_OFFSET;

use crate::memory::MemoryManager;
use crate::process::{HostIO, Process};

const PAGE: usize = 0x1_0000;
const CONTROL_LENGTH: usize = PAGES_PER_THREAD_SLOT as usize * PAGE;

/// Who works in a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotUse {
    Thread,
    VforkChild,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadSlot {
    /// Never used twice, so a slot of an image that exec replaced cannot be
    /// taken for one of the new image.
    pub id: u32,
    pub address: usize,
    pub length: usize,
    pub tls_address: usize,
    pub tls_length: usize,
}

/// What the program's own build says about its threads.
#[derive(Clone, Copy, Debug)]
struct Limits {
    threads: usize,
    tls_length: usize,
    tls_alignment: usize,
    /// The length of a thread's slot. A TLS block that does not fit the
    /// slot's own TLS page follows the slot's other pages.
    slot_length: usize,
}

#[derive(Debug, Default)]
pub struct ThreadSlots {
    limits: Option<Limits>,
    used: BTreeMap<u32, (usize, SlotUse)>,
    /// Slots that were given back, by address: those of threads, and those of
    /// `vfork` children where threads need longer ones.
    free: Vec<usize>,
    free_control: Vec<usize>,
}

/// Hand out a slot of `proc` ([`ThreadSlots::take`]) and make its memory
/// ready: it exists, nothing of its last owner is left there, and the channel
/// has its own address in its retirement word (`wasm_posix_shared::retirement`).
/// `ENOMEM` when the memory cannot grow over it.
pub fn take_ready(
    proc: &mut Process, host: &mut dyn HostIO, slot_use: SlotUse, threads: usize,
) -> Result<ThreadSlot, Errno> {
    let slot = proc.thread_slots.take(&mut proc.memory, slot_use, threads)?;
    let (pid, start) = (proc.pid as i32, slot.address as u64);
    let end = start + slot.length as u64;
    let Ok(new_from) = host.proc_grow_memory(pid, end) else {
        proc.thread_slots.give_back(slot.id)?;
        return Err(Errno::ENOMEM);
    };
    let used = end.min(new_from).saturating_sub(start);
    let channel = start + (THREAD_SLOT_CHANNEL_PRIMARY_PAGE as usize * PAGE) as u64;
    let cleared = if used == 0 { 0 } else { host.proc_clear_memory(pid, start, used) };
    let written = host.proc_write_bytes(pid, channel + WORD_OFFSET as u64, &channel.to_le_bytes());
    debug_assert_eq!((cleared, written), (0, 0), "the memory was grown over the slot");
    Ok(slot)
}

impl ThreadSlots {
    /// Set what a new image needs. It has no slots yet.
    pub fn configure(
        &mut self, threads: u32, tls_length: u64, tls_alignment: u64,
    ) -> Result<(), Errno> {
        let tls_length = usize::try_from(tls_length).map_err(|_| Errno::EINVAL)?;
        let tls_alignment = usize::try_from(tls_alignment).map_err(|_| Errno::EINVAL)?;
        if !tls_alignment.is_power_of_two() {
            return Err(Errno::EINVAL);
        }
        let outside = if tls_length <= PAGE && tls_alignment <= PAGE {
            0
        } else {
            tls_length
                .checked_add(tls_alignment.saturating_sub(PAGE))
                .and_then(|length| length.checked_next_multiple_of(PAGE))
                .ok_or(Errno::EINVAL)?
        };
        let slot_length = CONTROL_LENGTH.checked_add(outside).ok_or(Errno::EINVAL)?;
        let threads = threads as usize;
        *self = Self {
            limits: Some(Limits { threads, tls_length, tls_alignment, slot_length }),
            ..Self::default()
        };
        Ok(())
    }

    /// What a fork child starts with: the limits of its program, which it goes
    /// on running, and no slots.
    pub fn for_child(&self) -> Self {
        Self { limits: self.limits, ..Self::default() }
    }

    /// Hand out a slot. `threads` is how many the process has beside its main
    /// one, with the one this slot is for. `EAGAIN` when that is more than the
    /// program may have, `ENOMEM` when its memory has no room for another slot.
    ///
    /// The slots in use do not say how many threads there are: a thread that
    /// was joined keeps its slot until its Worker is gone.
    pub fn take(
        &mut self, memory: &mut MemoryManager, slot_use: SlotUse, threads: usize,
    ) -> Result<ThreadSlot, Errno> {
        let limits = self.limits.ok_or(Errno::EAGAIN)?;
        if slot_use == SlotUse::Thread && threads > limits.threads {
            return Err(Errno::EAGAIN);
        }
        let length = limits.length_for(slot_use);
        // Giving a slot back must not fail.
        self.free.try_reserve(self.used.len() + 1).map_err(|_| Errno::ENOMEM)?;
        self.free_control.try_reserve(self.used.len() + 1).map_err(|_| Errno::ENOMEM)?;
        let address = match self.free_list(length).pop() {
            Some(address) => address,
            None => match memory.reserve_host_region(length) {
                wasm_posix_shared::mmap::MAP_FAILED => return Err(Errno::ENOMEM),
                address => address,
            },
        };
        let (tls_address, tls_length) = match slot_use {
            SlotUse::Thread if length > CONTROL_LENGTH => (
                (address + CONTROL_LENGTH).next_multiple_of(limits.tls_alignment),
                limits.tls_length,
            ),
            SlotUse::Thread => (address, limits.tls_length),
            SlotUse::VforkChild => (address, PAGE),
        };
        static LAST: AtomicU32 = AtomicU32::new(0);
        let id = LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        self.used.insert(id, (address, slot_use));
        Ok(ThreadSlot { id, address, length, tls_address, tls_length })
    }

    /// The address and length of a slot that is in use.
    pub fn place(&self, id: u32) -> Option<(usize, usize)> {
        let &(address, slot_use) = self.used.get(&id)?;
        Some((address, self.limits?.length_for(slot_use)))
    }

    /// Whether a `vfork` child has one.
    pub fn has_vfork_child(&self) -> bool {
        self.used.values().any(|&(_, slot_use)| slot_use == SlotUse::VforkChild)
    }

    /// Take back a slot that nothing can write to any more.
    pub fn give_back(&mut self, id: u32) -> Result<(), Errno> {
        let (address, slot_use) = self.used.remove(&id).ok_or(Errno::EINVAL)?;
        let length = self.limits.ok_or(Errno::EINVAL)?.length_for(slot_use);
        self.free_list(length).push(address);
        Ok(())
    }

    fn free_list(&mut self, length: usize) -> &mut Vec<usize> {
        let threads_need_more = self.limits.is_some_and(|limits| limits.slot_length > length);
        if threads_need_more { &mut self.free_control } else { &mut self.free }
    }
}

impl Limits {
    fn length_for(&self, slot_use: SlotUse) -> usize {
        match slot_use {
            SlotUse::Thread => self.slot_length,
            SlotUse::VforkChild => CONTROL_LENGTH,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(threads: u32, tls_length: usize, tls_alignment: usize) -> (ThreadSlots, MemoryManager) {
        let mut slots = ThreadSlots::default();
        slots.configure(threads, tls_length as u64, tls_alignment as u64).unwrap();
        (slots, MemoryManager::new())
    }

    fn overlap(a: &ThreadSlot, b: &ThreadSlot) -> bool {
        a.address < b.address + b.length && b.address < a.address + a.length
    }

    #[test]
    fn a_thread_gets_a_slot_of_its_own_and_the_last_one_given_back_first() {
        let (mut slots, mut memory) = slots(3, 100, 16);
        let first = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert_eq!(first.length, 4 * PAGE);
        assert_eq!((first.tls_address, first.tls_length), (first.address, 100));
        let second = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        let third = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert!(!overlap(&first, &second) && !overlap(&second, &third) && !overlap(&first, &third));
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 4), Err(Errno::EAGAIN));
        slots.give_back(first.id).unwrap();
        slots.give_back(second.id).unwrap();
        let again = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert_eq!(again.address, second.address);
        assert_ne!(again.id, second.id);
        assert_eq!(slots.give_back(second.id), Err(Errno::EINVAL));
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 1).unwrap().address, first.address);
    }

    #[test]
    fn a_joined_thread_leaves_room_before_its_slot_is_back() {
        let (mut slots, mut memory) = slots(1, 0, 1);
        let joined = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 2), Err(Errno::EAGAIN));
        let next = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert!(!overlap(&joined, &next));
    }

    #[test]
    fn a_vfork_child_does_not_count_as_a_thread() {
        let (mut slots, mut memory) = slots(0, 100, 16);
        let child = slots.take(&mut memory, SlotUse::VforkChild, 0).unwrap();
        assert_eq!((child.length, child.tls_length), (4 * PAGE, PAGE));
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 1), Err(Errno::EAGAIN));
        slots.give_back(child.id).unwrap();
        // Slots of one length serve both.
        slots.limits.as_mut().unwrap().threads = 1;
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 1).unwrap().address, child.address);
    }

    #[test]
    fn a_large_tls_block_follows_the_slot_and_is_aligned() {
        let (length, alignment) = (4 * PAGE + 1, 2 * PAGE);
        let (mut slots, mut memory) = slots(2, length, alignment);
        let child = slots.take(&mut memory, SlotUse::VforkChild, 0).unwrap();
        slots.give_back(child.id).unwrap();
        for _ in 0..2 {
            let slot = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
            assert_ne!(slot.address, child.address);
            assert_eq!(slot.length, 10 * PAGE);
            assert_eq!(slot.tls_address % alignment, 0);
            assert!(slot.tls_address >= slot.address + 4 * PAGE);
            assert_eq!(slot.tls_length, length);
            assert!(slot.tls_address + length <= slot.address + slot.length);
        }
        assert_eq!(slots.take(&mut memory, SlotUse::VforkChild, 0).unwrap().address, child.address);
    }

    #[test]
    fn a_full_memory_refuses_a_slot_and_loses_none() {
        let (mut slots, mut memory) = slots(1000, 0, 1);
        let mut last = None;
        let error = loop {
            match slots.take(&mut memory, SlotUse::Thread, 1) {
                Ok(slot) => last = Some(slot),
                Err(error) => break error,
            }
            // Leave room for two slots only.
            if slots.used.len() == 1 {
                memory.set_max_addr(last.unwrap().address + 8 * PAGE);
            }
        };
        assert_eq!(error, Errno::ENOMEM);
        let last = last.unwrap();
        slots.give_back(last.id).unwrap();
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 1).unwrap().address, last.address);
    }

    #[test]
    fn a_new_image_starts_over_and_knows_none_of_the_old_slots() {
        let (mut slots, mut memory) = slots(1, 0, 1);
        let old = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        slots.configure(1, 0, 1).unwrap();
        assert_eq!(slots.give_back(old.id), Err(Errno::EINVAL));
        assert!(slots.take(&mut memory, SlotUse::Thread, 1).is_ok());

        let mut none = ThreadSlots::default();
        assert_eq!(none.take(&mut memory, SlotUse::Thread, 1), Err(Errno::EAGAIN));
        for (length, alignment) in [(0, 0), (0, 3), (u64::MAX, 1)] {
            assert_eq!(none.configure(1, length, alignment), Err(Errno::EINVAL), "{length} {alignment}");
        }
        // More than any memory has.
        none.configure(1, 1, 1 << 63).unwrap();
        assert_eq!(none.take(&mut memory, SlotUse::Thread, 1), Err(Errno::ENOMEM));
    }
}
