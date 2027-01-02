//! `fork` and `vfork`: makes the child, and says from where it goes on.
//!
//! The caller saved its stack in its own memory before it asked
//! (`docs/fork-instrumentation.md`), and waits. The child's host builds that
//! stack again in a new Worker: on a copy of the memory, or for `vfork` on the
//! memory itself.

use wasm_posix_shared::Errno;
use wasm_posix_shared::abi::wpk_fork_linked_chunk_header_size;
use wasm_posix_shared::fork_contract::Mode;
use wasm_posix_shared::process_memory::{FORK_SAVE_BUFFER_SIZE, THREAD_SLOT_CHANNEL_PRIMARY_PAGE};

use crate::guest_ptr::read_guest_bytes_into_at_any_address;
use crate::process::{HostIO, Process};
use crate::process_table::ProcessTable;
use crate::thread_slots::{Region, SlotUse, ThreadSlot, take_ready};

const PAGE: u64 = 0x1_0000;

/// What a host needs to start the child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForkLaunch {
    pub child: u32,
    /// The address of the caller's saved stack.
    pub continuation: u64,
    /// The memory with the caller's thread-local variables, if it is not the
    /// main thread. The child goes on with its copy of them.
    pub kept: Option<Region>,
    /// Where a `vfork` child works in its parent's memory. The parent's image
    /// has it back when the child no longer uses that memory.
    pub slot: Option<ThreadSlot>,
}

/// Make the child of task `caller` of `pid`, which waits in `fork` or `vfork`.
/// The child still needs `reserve`.
pub fn start(
    table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32, caller: u32, mode: Mode,
) -> Result<ForkLaunch, Errno> {
    // Memory groups fork through their own operation.
    if table.process_memory_group(pid)?.is_some() {
        return Err(Errno::EOPNOTSUPP);
    }
    let proc = table.get_mut(pid).ok_or(Errno::ESRCH)?;
    if !proc.is_live_explicit_tid(caller) {
        return Err(Errno::ESRCH);
    }
    let (kept, channel) = match proc.get_thread(caller) {
        Some(thread) => {
            let slot = thread.slot.and_then(|slot| proc.thread_slots.slot(slot)).ok_or(Errno::EINVAL)?;
            let channel = slot.address as u64 + u64::from(THREAD_SLOT_CHANNEL_PRIMARY_PAGE) * PAGE;
            (Some(slot.block.reserved), channel)
        }
        None => (proc.kept_variables, proc.main_channel_addr),
    };
    let continuation = saved_stack(proc, host, channel)?;
    let slot = match mode {
        Mode::Fork => None,
        // One child at a time can work in a memory that is not its own.
        Mode::Vfork if proc.vfork_child || proc.thread_slots.has_vfork_child() => {
            return Err(Errno::EAGAIN);
        }
        Mode::Vfork => {
            Some(take_ready(proc, host, SlotUse::VforkChild, 0).map_err(|_| Errno::EAGAIN)?)
        }
    };
    match table.fork_process_for_caller_with_mode(pid, caller, mode) {
        Ok(child) => Ok(ForkLaunch { child, continuation, kept, slot }),
        Err(error) => {
            if let Some(slot) = slot {
                returned(table, pid, slot, None);
            }
            Err(error)
        }
    }
}

/// Keep what the child's Worker uses of its memory free of anything else.
pub fn reserve(table: &mut ProcessTable, launch: &ForkLaunch) -> Result<(), Errno> {
    let child = table.get_mut(launch.child).ok_or(Errno::ESRCH)?;
    // It goes on from its saved stack, not from a flag.
    child.fork_child = false;
    child.kept_variables = launch.kept;
    if child.memory_pid() != child.pid {
        // Everything is reserved in its parent's memory, which it works in.
        return Ok(());
    }
    if let Some(Region { address, length }) = launch.kept {
        if child.memory.reserve_host_region_at(address, length) != address {
            return Err(Errno::ENOMEM);
        }
    }
    Ok(())
}

/// The `vfork` child of `parent`, if one was made, no longer uses its memory.
/// The image that lent `slot` may be gone, and the one that `parent` runs now
/// may have lent its memory to another child.
pub fn returned(table: &mut ProcessTable, parent: u32, slot: ThreadSlot, child: Option<u32>) {
    let Some(proc) = table.get_mut(parent) else { return };
    let _ = proc.thread_slots.give_back(slot.id);
    let borrower = proc.memory.borrower().filter(|&borrower| Some(borrower) == child);
    if let Some(child) = borrower.and_then(|child| table.get_mut(child)) {
        child.leave_shared_memory();
    }
}

/// The address of the stack that the task with this `channel` saved. Only its
/// host knows the program's frame format, so this checks no more than that the
/// address can be one.
fn saved_stack(proc: &Process, host: &mut dyn HostIO, channel: u64) -> Result<u64, Errno> {
    let anchor = channel.checked_sub(u64::from(FORK_SAVE_BUFFER_SIZE)).ok_or(Errno::EFAULT)?;
    let mut bytes = [0u8; 8];
    let width = usize::from(proc.pointer_width);
    read_guest_bytes_into_at_any_address(host, proc.pid as i32, anchor, &mut bytes[..width])?;
    let stack = u64::from_le_bytes(bytes);
    let header = wpk_fork_linked_chunk_header_size(proc.pointer_width).ok_or(Errno::EINVAL)?;
    let chunk = stack.checked_sub(u64::from(header)).ok_or(Errno::EFAULT)?;
    if chunk == 0 || chunk % PAGE != 0 {
        return Err(Errno::EFAULT);
    }
    // The first chunk is at least a page.
    let mut last = [0u8; 1];
    read_guest_bytes_into_at_any_address(host, proc.pid as i32, chunk + PAGE - 1, &mut last)?;
    Ok(stack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_slots::SLOT_LENGTH;
    use crate::process::test_host::GuestMemoryHost;

    const CHANNEL: u64 = 0x2_0000;
    const STACK: u64 = 0x4_0000 + 32;

    fn setup() -> (ProcessTable, GuestMemoryHost, u32) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let proc = table.get_mut(pid).unwrap();
        proc.pointer_width = 4;
        proc.main_channel_addr = CHANNEL;
        proc.thread_slots.configure(4, crate::thread_slots::TlsLayout::new(100, 16).unwrap());
        let mut host = GuestMemoryHost::new(0, 0x5_0000);
        save(&mut host, CHANNEL, STACK);
        (table, host, pid)
    }

    fn save(host: &mut GuestMemoryHost, channel: u64, stack: u64) {
        host.poke(channel - u64::from(FORK_SAVE_BUFFER_SIZE), &(stack as u32).to_le_bytes());
    }

    #[test]
    fn a_child_of_the_main_thread_keeps_no_slot() {
        let (mut table, mut host, pid) = setup();
        let launch = start(&mut table, &mut host, pid, pid, Mode::Fork).unwrap();
        reserve(&mut table, &launch).unwrap();
        assert_eq!((launch.continuation, launch.kept, launch.slot), (STACK, None, None));
        let child = table.get(launch.child).unwrap();
        assert_eq!((child.ppid, child.fork_child, child.vfork_child), (pid, false, false));
    }

    #[test]
    fn a_child_of_a_thread_and_its_own_child_keep_the_threads_slot() {
        let (mut table, mut host, pid) = setup();
        let proc = table.get_mut(pid).unwrap();
        let slot = take_ready(proc, &mut host, SlotUse::Thread, 1).unwrap();
        let tid = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        let thread = table.get_mut(pid).unwrap().get_thread_mut(tid).unwrap();
        thread.slot = Some(slot.id);
        let channel = slot.address as u64 + PAGE;
        save(&mut host, channel, STACK);
        let launch = start(&mut table, &mut host, pid, tid, Mode::Fork).unwrap();
        reserve(&mut table, &launch).unwrap();
        let kept = slot.block.reserved;
        assert_eq!(launch.kept, Some(kept));
        // The child's own mappings stay clear of the variables, not of the slot.
        let child = table.get_mut(launch.child).unwrap();
        let Region { address, length } = kept;
        assert_ne!(child.memory.reserve_host_region_at(address, length), address);
        assert_eq!(child.memory.reserve_host_region_at(slot.address, SLOT_LENGTH), slot.address);

        child.main_channel_addr = CHANNEL;
        let again = start(&mut table, &mut host, launch.child, launch.child, Mode::Fork).unwrap();
        assert_eq!(again.kept, Some(kept));
    }

    #[test]
    fn one_vfork_child_at_a_time_works_in_a_memory() {
        let (mut table, mut host, pid) = setup();
        let thread = take_ready(table.get_mut(pid).unwrap(), &mut host, SlotUse::Thread, 1).unwrap();
        let thread_slot = thread.address;
        let launch = start(&mut table, &mut host, pid, pid, Mode::Vfork).unwrap();
        reserve(&mut table, &launch).unwrap();
        let slot = launch.slot.unwrap();
        assert!(table.get(launch.child).unwrap().vfork_child);
        // Its own mappings stay clear of its slot and of those of its parent's threads.
        let child = table.get_mut(launch.child).unwrap();
        let thread = thread.block.reserved;
        for address in [slot.address, slot.block.reserved.address, thread_slot, thread.address] {
            assert_ne!(child.memory.reserve_host_region_at(address, PAGE as usize), address);
        }
        assert_eq!(start(&mut table, &mut host, pid, pid, Mode::Vfork), Err(Errno::EAGAIN));
        // An ordinary fork copies the memory.
        assert!(start(&mut table, &mut host, pid, pid, Mode::Fork).is_ok());
        returned(&mut table, pid, slot, Some(launch.child));
        let next = start(&mut table, &mut host, pid, pid, Mode::Vfork).unwrap();
        assert_eq!((next.slot.unwrap().address, next.slot.unwrap().block), (slot.address, slot.block));
    }

    /// A `vfork` child of a process, and that process.
    fn lent() -> (ProcessTable, GuestMemoryHost, u32, u32) {
        let (mut table, mut host, pid) = setup();
        let launch = start(&mut table, &mut host, pid, pid, Mode::Vfork).unwrap();
        reserve(&mut table, &launch).unwrap();
        (table, host, pid, launch.child)
    }

    fn map(table: &mut ProcessTable, pid: u32) -> usize {
        use wasm_posix_shared::mmap::{MAP_ANONYMOUS, MAP_PRIVATE, PROT_WRITE};
        table.get_mut(pid).unwrap().memory.mmap_anonymous(0, PAGE as usize, PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS)
    }

    fn mapped(table: &ProcessTable, pid: u32, at: usize) -> bool {
        table.get(pid).unwrap().memory.is_mapped(at)
    }

    #[test]
    fn a_vfork_child_and_its_parent_never_get_the_same_place() {
        let (mut table, _, pid, child) = lent();
        let places = [map(&mut table, pid), map(&mut table, child), map(&mut table, pid), map(&mut table, child)];
        for (index, &at) in places.iter().enumerate() {
            assert!(!places[..index].contains(&at), "{places:x?}");
            assert!(mapped(&table, pid, at) && mapped(&table, child, at));
        }
        // Either can unmap what the other mapped.
        table.get_mut(pid).unwrap().memory.munmap(places[1], PAGE as usize).unwrap();
        assert!(!mapped(&table, child, places[1]));
        // An ordinary child of the vfork child has a memory of its own.
        let copy = table.fork_process_for_caller_with_mode(child, child, Mode::Fork).unwrap();
        assert!(mapped(&table, copy, places[3]));
        let own = map(&mut table, copy);
        assert!(!mapped(&table, pid, own));
    }

    #[test]
    fn what_a_vfork_child_maps_stays_when_it_ends_or_runs_a_program() {
        use crate::syscalls::{commit_exec_state, sys_exit};
        for how in ["exits", "is removed", "runs a program"] {
            let (mut table, mut host, pid, child) = lent();
            let at = map(&mut table, child);
            table.get_mut(child).unwrap().record_shm_mapping(at, i32::MAX, 4096).unwrap();
            table.get_mut(child).unwrap().memory.set_brk(0x0100_4000);
            match how {
                "exits" => sys_exit(table.get_mut(child).unwrap(), &mut host, 0),
                "is removed" => drop(table.remove_process(child)),
                _ => commit_exec_state(table.get_mut(child).unwrap(), &mut host, child).unwrap(),
            }
            let parent = table.get(pid).unwrap();
            assert!(mapped(&table, pid, at), "the child {how}");
            assert_eq!((parent.memory.get_brk(), parent.memory.shm_mappings.len()), (0x0100_4000, 1), "the child {how}");
            assert_ne!(map(&mut table, pid), at);
            if let Some(gone) = table.get(child) {
                assert_eq!((gone.memory_pid(), gone.memory.shm_mappings.len()), (child, 0), "the child {how}");
                assert!(!mapped(&table, child, at), "the child {how}");
            }
        }
    }

    /// The first child is still there when its parent has become another
    /// program, which has a child of its own.
    #[test]
    fn the_end_of_one_loan_does_not_end_the_next() {
        let (mut table, mut host, pid) = setup();
        let first = start(&mut table, &mut host, pid, pid, Mode::Vfork).unwrap();
        crate::syscalls::commit_exec_state(table.get_mut(pid).unwrap(), &mut host, pid).unwrap();
        let proc = table.get_mut(pid).unwrap();
        proc.main_channel_addr = CHANNEL;
        let slots = &mut proc.thread_slots;
        *slots = Default::default();
        slots.configure(4, crate::thread_slots::TlsLayout::new(100, 16).unwrap());
        let next = start(&mut table, &mut host, pid, pid, Mode::Vfork).unwrap();
        returned(&mut table, pid, first.slot.unwrap(), Some(first.child));
        assert_eq!(table.get(first.child).unwrap().memory_pid(), first.child);
        assert_eq!(table.get(next.child).unwrap().memory_pid(), pid);
        returned(&mut table, pid, next.slot.unwrap(), Some(next.child));
        assert_eq!(table.get(next.child).unwrap().memory_pid(), next.child);
    }

    /// Another thread of the parent runs a program or exits, or a signal kills
    /// it. The number of the parent can be that of another memory from then on.
    #[test]
    fn the_memory_is_the_childs_when_its_parent_goes_first() {
        use crate::syscalls::{commit_exec_state, sys_exit};
        for how in ["exits", "is removed", "runs a program"] {
            let (mut table, mut host, pid, child) = lent();
            assert_eq!(table.get(child).unwrap().memory_pid(), pid);
            let at = map(&mut table, pid);
            let proc = table.get_mut(pid).unwrap();
            proc.record_shm_mapping(at, i32::MAX, 4096).unwrap();
            proc.memory.retain_psync_address_space().unwrap();
            let key = proc.memory.psync_mapping_key(at);
            match how {
                "exits" => sys_exit(proc, &mut host, 0),
                "is removed" => drop(table.remove_process(pid)),
                _ => commit_exec_state(proc, &mut host, pid).unwrap(),
            }
            let heir = table.get(child).unwrap();
            assert_eq!((heir.memory_pid(), heir.memory.shm_mappings.len()), (child, 1), "the parent {how}");
            assert!(heir.memory.is_mapped(at) && heir.memory.psync_mapping_key(at) == key, "the parent {how}");
            assert_ne!(map(&mut table, child), at);
            if let Some(gone) = table.get(pid) {
                assert_eq!((gone.memory_pid(), gone.memory.shm_mappings.len()), (pid, 0), "the parent {how}");
                assert!(!gone.memory.is_mapped(at), "the parent {how}");
            }
        }
    }

    #[test]
    fn a_data_limit_is_only_that_of_the_process_that_set_it() {
        use crate::syscalls::{sys_brk, sys_setrlimit};
        use wasm_posix_shared::rlimit::RLIMIT_DATA;
        let (mut table, mut host, pid, child) = lent();
        host.grow_limit = Some(u64::MAX);
        let start = table.get(pid).unwrap().memory.get_brk();
        sys_setrlimit(table.get_mut(child).unwrap(), RLIMIT_DATA, 0, 0).unwrap();
        assert_eq!(sys_brk(table.get_mut(child).unwrap(), &mut host, start + 4096), start);
        assert_eq!(sys_brk(table.get_mut(pid).unwrap(), &mut host, start + 4096), start + 4096);
        assert_eq!(sys_brk(table.get_mut(child).unwrap(), &mut host, start + 8192), start + 4096);
    }

    #[test]
    fn what_cannot_be_a_saved_stack_makes_no_child() {
        for stack in [0, 32, 0x4_0000, 0x4_1020, 0x5_0020, 0xffff_0020] {
            let (mut table, mut host, pid) = setup();
            save(&mut host, CHANNEL, stack);
            for mode in [Mode::Fork, Mode::Vfork] {
                assert_eq!(start(&mut table, &mut host, pid, pid, mode), Err(Errno::EFAULT), "{stack:x}");
            }
            assert!(!table.get(pid).unwrap().thread_slots.has_vfork_child());
        }
        let (mut table, mut host, pid) = setup();
        assert_eq!(start(&mut table, &mut host, pid, pid + 9, Mode::Fork), Err(Errno::ESRCH));
    }
}
