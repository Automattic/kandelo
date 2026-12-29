//! The memory a process sets aside for each of its threads.
//!
//! A thread needs room in the process's memory that the program does not
//! know about: a slot, with a page the fork code uses and its syscall channel,
//! and a block with its thread-local variables. The kernel hands both out with
//! each new thread and takes them back when the host has proof that the
//! thread's Worker can no longer write there. A `vfork` child, which runs in
//! its parent's memory, gets a slot of the parent too, and in place of the
//! variables a page to work in; it does not count as a thread.
//!
//! WHY two regions: all slots are alike, whatever the program's variables need,
//! and a program that writes beyond its variables does not hit the fork page or
//! the channel. A forked child keeps the block of the thread that forked,
//! but not its slot: it uses the channel of a main thread.
//!
//! A program in a memory group gets both in one mapping, because the group
//! changes a program's address space only while all its threads stand still. It
//! takes a `group_operation` to make one; this only knows them by their ids.
//!
//! The host never touches them before the Worker that uses them.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use wasm_posix_shared::{Errno, thread_slot_contract as contract};
use wasm_posix_shared::memory_group::ReceiptRecord;
use wasm_posix_shared::process_memory::{PAGES_PER_THREAD_SLOT, THREAD_SLOT_CHANNEL_PRIMARY_PAGE};
use wasm_posix_shared::retirement::WORD_OFFSET;

use crate::group_place::Gone;
use crate::memory::MemoryManager;
use crate::process::{HostIO, Process};
use crate::process_table::ProcessTable;

const PAGE: usize = 0x1_0000;
/// Libc keeps a word behind a thread's variables, at the next multiple of 8:
/// the start of a list (`__kandelo_thread_blocks` in libc/glue/dlopen.c). It is
/// 0 when a thread starts.
const LIST_WORD: usize = 8;
/// The length of every slot.
pub const SLOT_LENGTH: usize = PAGES_PER_THREAD_SLOT as usize * PAGE;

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
    /// A thread's variables, or the page of a `vfork` child.
    pub block: Block,
}

/// What a slot's owner has for itself beside the slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    /// What is set aside, in whole pages.
    pub reserved: Region,
    /// The part that is used, aligned as the program needs it.
    pub used: Region,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub address: usize,
    pub length: usize,
}

/// What a program's thread-local variables need, by its own build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsLayout {
    length: usize,
    alignment: usize,
    reserved: usize,
}

impl TlsLayout {
    pub fn new(length: u64, alignment: u64) -> Result<Self, Errno> {
        let length = usize::try_from(length).map_err(|_| Errno::EINVAL)?;
        let alignment = usize::try_from(alignment).map_err(|_| Errno::EINVAL)?;
        if !alignment.is_power_of_two() {
            return Err(Errno::EINVAL);
        }
        // A region begins at a page.
        let reserved = length
            .checked_next_multiple_of(LIST_WORD)
            .and_then(|length| length.checked_add(LIST_WORD + alignment.saturating_sub(PAGE)))
            .and_then(|length| length.checked_next_multiple_of(PAGE))
            .ok_or(Errno::EINVAL)?;
        Ok(Self { length, alignment, reserved })
    }

    fn block_at(&self, address: usize) -> Block {
        Block {
            reserved: Region { address, length: self.reserved },
            used: Region { address: address.next_multiple_of(self.alignment), length: self.length },
        }
    }
}

impl ThreadSlot {
    /// Write it as `thread_slot_contract` lays it out.
    pub fn encode(&self, out: &mut [u8]) {
        let fields =
            [self.id as u64, self.address as u64, self.block.used.address as u64, self.block.used.length as u64];
        for (field, bytes) in fields.iter().zip(out[..contract::RECORD_BYTES as usize].chunks_exact_mut(8)) {
            bytes.copy_from_slice(&field.to_le_bytes());
        }
    }
}

/// What the program's own build says about its threads.
#[derive(Clone, Copy, Debug)]
struct Limits {
    threads: usize,
    tls: TlsLayout,
}

#[derive(Debug, Default)]
pub struct ThreadSlots {
    limits: Option<Limits>,
    used: BTreeMap<u32, (ThreadSlot, SlotUse)>,
    /// What was given back, by address: slots, and blocks of either kind.
    free: Vec<usize>,
    free_tls: Vec<usize>,
    free_pages: Vec<usize>,
    /// Those of a program in a memory group, by the threads they are for.
    in_group: BTreeMap<u32, ReceiptRecord>,
    /// Whether somebody heard that the program may have no more threads.
    pub limit_told: bool,
}

/// The syscall channel of a slot.
pub fn channel_of(address: usize) -> u64 {
    (address + THREAD_SLOT_CHANNEL_PRIMARY_PAGE as usize * PAGE) as u64
}

/// Hand out a slot of `proc` ([`ThreadSlots::take`]) and make its memory
/// ready: it exists, nothing of its last owner is left there, and the channel
/// has its own address in its retirement word (`wasm_posix_shared::retirement`).
/// `ENOMEM` when the memory cannot grow over it.
pub fn take_ready(
    proc: &mut Process, host: &mut dyn HostIO, slot_use: SlotUse, threads: usize,
) -> Result<ThreadSlot, Errno> {
    let slot = proc.thread_slots.take(&mut proc.memory, slot_use, threads)?;
    let pid = proc.pid as i32;
    let regions = [Region { address: slot.address, length: SLOT_LENGTH }, slot.block.reserved]
        .map(|region| (region.address as u64, (region.address + region.length) as u64));
    let Ok(new_from) = host.proc_grow_memory(pid, regions[0].1.max(regions[1].1)) else {
        proc.thread_slots.give_back(slot.id)?;
        return Err(Errno::ENOMEM);
    };
    for (start, end) in regions {
        let used = end.min(new_from).saturating_sub(start);
        let cleared = if used == 0 { 0 } else { host.proc_clear_memory(pid, start, used) };
        debug_assert_eq!(cleared, 0, "the memory was grown over the region");
    }
    let channel = channel_of(slot.address);
    let written = host.proc_write_bytes(pid, channel + WORD_OFFSET as u64, &channel.to_le_bytes());
    debug_assert_eq!(written, 0, "the memory was grown over the slot");
    Ok(slot)
}

/// The host no longer runs anything in `slot` of `pid`; `gone` says how sure
/// it is. A slot that something may still write to is never used again. `EINTR`
/// when a memory group is busy: ask again. `EOWNERDEAD` when the rest of the
/// program cannot go on without this slot's thread: it is lost, too. `ESRCH`
/// and `EINVAL` say that the program that had the slot is gone.
pub fn give_back(
    table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32, slot: u32, gone: Gone,
) -> Result<(), Errno> {
    let proc = table.get_mut(pid).ok_or(Errno::ESRCH)?;
    match (proc.thread_slots.in_group.get(&slot).copied(), gone) {
        (None, Gone::Surely) => proc.thread_slots.give_back(slot),
        (None, Gone::Perhaps) => Ok(()),
        // A change of the program's memory waits for each of its threads.
        (Some(_), Gone::Perhaps) => Err(Errno::EOWNERDEAD),
        (Some(thread), Gone::Surely) => {
            table.release_group_thread(thread, host).map_err(crate::group_place::ask_again)?;
            if let Some(proc) = table.get_mut(pid) {
                proc.thread_slots.in_group.remove(&slot);
            }
            Ok(())
        }
    }
}

/// A number that no slot had before.
fn next_id() -> u32 {
    static LAST: AtomicU32 = AtomicU32::new(0);
    LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

impl ThreadSlots {
    /// Set what a new image needs. It has no slots yet.
    pub fn configure(&mut self, threads: u32, tls: TlsLayout) {
        *self = Self { limits: Some(Limits { threads: threads as usize, tls }), ..Self::default() };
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
        // Giving a slot back must not fail.
        for free in [&mut self.free, &mut self.free_tls, &mut self.free_pages] {
            free.try_reserve(self.used.len() + 1).map_err(|_| Errno::ENOMEM)?;
        }
        let address = region(&mut self.free, memory, SLOT_LENGTH)?;
        let block = match slot_use {
            SlotUse::Thread => region(&mut self.free_tls, memory, limits.tls.reserved)
                .map(|address| limits.tls.block_at(address)),
            SlotUse::VforkChild => region(&mut self.free_pages, memory, PAGE).map(|address| {
                let page = Region { address, length: PAGE };
                Block { reserved: page, used: page }
            }),
        }
        .inspect_err(|_| self.free.push(address))?;
        let slot = ThreadSlot { id: next_id(), address, block };
        self.used.insert(slot.id, (slot, slot_use));
        Ok(slot)
    }

    /// The length of the one mapping that a thread of a memory group has: a slot
    /// with the variables behind it.
    pub(crate) fn length_in_group(&self) -> Result<usize, Errno> {
        let limits = self.limits.ok_or(Errno::EAGAIN)?;
        SLOT_LENGTH.checked_add(limits.tls.reserved).ok_or(Errno::ENOMEM)
    }

    /// The slot at `address` that the group made for `thread`.
    pub(crate) fn take_in_group(&mut self, thread: ReceiptRecord, address: usize) -> Result<ThreadSlot, Errno> {
        let block = self.limits.ok_or(Errno::EAGAIN)?.tls.block_at(address + SLOT_LENGTH);
        let id = next_id();
        self.in_group.insert(id, thread);
        Ok(ThreadSlot { id, address, block })
    }

    /// A slot that is in use.
    pub fn slot(&self, id: u32) -> Option<ThreadSlot> {
        self.used.get(&id).map(|&(slot, _)| slot)
    }

    /// The syscall channel in a slot that is in use.
    pub fn channel(&self, id: u32) -> Option<u64> {
        self.slot(id).map(|slot| channel_of(slot.address))
    }

    /// Whether a `vfork` child has one.
    pub fn has_vfork_child(&self) -> bool {
        self.used.values().any(|&(_, slot_use)| slot_use == SlotUse::VforkChild)
    }

    /// Take back a slot that nothing can write to any more.
    pub fn give_back(&mut self, id: u32) -> Result<(), Errno> {
        let (slot, slot_use) = self.used.remove(&id).ok_or(Errno::EINVAL)?;
        self.free.push(slot.address);
        match slot_use {
            SlotUse::Thread => &mut self.free_tls,
            SlotUse::VforkChild => &mut self.free_pages,
        }
        .push(slot.block.reserved.address);
        Ok(())
    }
}

/// One of the `free` regions, which all have `length`, or a new one.
fn region(free: &mut Vec<usize>, memory: &mut MemoryManager, length: usize) -> Result<usize, Errno> {
    if let Some(address) = free.pop() {
        return Ok(address);
    }
    match memory.reserve_host_region(length) {
        wasm_posix_shared::mmap::MAP_FAILED => Err(Errno::ENOMEM),
        address => Ok(address),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(threads: u32, tls_length: usize, tls_alignment: usize) -> (ThreadSlots, MemoryManager) {
        let mut slots = ThreadSlots::default();
        slots.configure(threads, TlsLayout::new(tls_length as u64, tls_alignment as u64).unwrap());
        (slots, MemoryManager::new())
    }

    fn regions(slot: &ThreadSlot) -> [Region; 2] {
        [Region { address: slot.address, length: SLOT_LENGTH }, slot.block.reserved]
    }

    fn overlap(a: &ThreadSlot, b: &ThreadSlot) -> bool {
        regions(a).iter().any(|a| {
            regions(b).iter().any(|b| a.address < b.address + b.length && b.address < a.address + a.length)
        })
    }

    #[test]
    fn a_thread_gets_a_slot_of_its_own_and_the_last_one_given_back_first() {
        let (mut slots, mut memory) = slots(3, 100, 16);
        let first = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        let [slot, block] = regions(&first);
        assert_eq!((slot.length, block.length, first.block.used.length), (3 * PAGE, PAGE, 100));
        assert!(block.address >= slot.address + slot.length || slot.address >= block.address + PAGE);
        let second = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        let third = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert!(!overlap(&first, &second) && !overlap(&second, &third) && !overlap(&first, &third));
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 4), Err(Errno::EAGAIN));
        slots.give_back(first.id).unwrap();
        slots.give_back(second.id).unwrap();
        let again = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert_eq!((again.address, again.block), (second.address, second.block));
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
        assert_eq!((child.block.used, child.block.reserved.length), (child.block.reserved, PAGE));
        assert_eq!(slots.take(&mut memory, SlotUse::Thread, 1), Err(Errno::EAGAIN));
        slots.give_back(child.id).unwrap();
        // A slot serves both, but a thread's block is not the child's page.
        slots.limits.as_mut().unwrap().threads = 1;
        let thread = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert_eq!(thread.address, child.address);
        assert_ne!(thread.block.reserved.address, child.block.reserved.address);
    }

    #[test]
    fn a_large_tls_block_is_aligned_and_used_again() {
        let (length, alignment) = (4 * PAGE + 1, 2 * PAGE);
        let (mut slots, mut memory) = slots(2, length, alignment);
        let threads = [1, 2].map(|_| slots.take(&mut memory, SlotUse::Thread, 1).unwrap());
        assert!(!overlap(&threads[0], &threads[1]));
        for slot in threads {
            let Block { reserved, used } = slot.block;
            assert_eq!((reserved.length, used.length, used.address % alignment), (6 * PAGE, length, 0));
            assert!(used.address >= reserved.address && used.address + length <= reserved.address + reserved.length);
        }
        slots.give_back(threads[0].id).unwrap();
        let again = slots.take(&mut memory, SlotUse::Thread, 1).unwrap();
        assert_eq!((again.address, again.block), (threads[0].address, threads[0].block));
        // In a memory group both are one mapping.
        assert_eq!(slots.length_in_group(), Ok(9 * PAGE));
        let tls = slots.limits.unwrap().tls;
        let block = tls.block_at(128 * PAGE + SLOT_LENGTH);
        assert_eq!((block.reserved.address, block.used.address), (131 * PAGE, 132 * PAGE));
    }

    #[test]
    fn a_full_memory_refuses_a_slot_and_loses_none() {
        for spare in [0, 1, 3, 4] {
            a_memory_with_room_for_two_and(spare * PAGE);
        }
    }

    /// `spare` can be enough for a slot without its block.
    fn a_memory_with_room_for_two_and(spare: usize) {
        let (mut slots, mut memory) = slots(1000, 0, 1);
        let mut last: Option<ThreadSlot> = None;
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
        slots.configure(1, TlsLayout::new(0, 1).unwrap());
        assert_eq!(slots.give_back(old.id), Err(Errno::EINVAL));
        assert!(slots.take(&mut memory, SlotUse::Thread, 1).is_ok());

        let mut none = ThreadSlots::default();
        assert_eq!(none.take(&mut memory, SlotUse::Thread, 1), Err(Errno::EAGAIN));
        for (length, alignment) in [(0, 0), (0, 3), (u64::MAX, 1)] {
            assert_eq!(TlsLayout::new(length, alignment), Err(Errno::EINVAL), "{length} {alignment}");
        }
        // More than any memory has.
        none.configure(1, TlsLayout::new(1, 1 << 63).unwrap());
        assert_eq!(none.take(&mut memory, SlotUse::Thread, 1), Err(Errno::ENOMEM));
    }
}
