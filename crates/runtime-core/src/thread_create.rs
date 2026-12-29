//! `clone` for a new thread of the calling process.
//!
//! The kernel reads the request out of the caller's syscall channel, checks
//! it, makes the thread with its own slot (`thread_slots`) and writes its id
//! where the caller wants it. The host then starts a Worker for it. The caller
//! learns the result only when that Worker can run (`kernel_clone_done`); when
//! it cannot be started, [`launch_failed`] leaves no trace of the thread but its slot, which the host
//! gives back (`thread_slots::give_back`).
//!
//! In a memory group the slot takes longer to make (`group_operation`), because
//! the program's other threads have to stand still for it. All else is the same.

use wasm_posix_shared::channel::{ARG_SIZE, ARGS_OFFSET, DATA_OFFSET};
use wasm_posix_shared::{Errno, ProcessMemoryAccess, thread_slot_contract as contract};

use crate::guest_ptr::read_guest_bytes_into_at_any_address;
use crate::process::{HostIO, Process};
use crate::process_table::ProcessTable;
use crate::thread_slots::{SlotUse, ThreadSlot, take_ready};

const CLONE_PARENT_SETTID: u32 = 0x0010_0000;

/// What the host needs to start the thread. All addresses are the guest's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadLaunch {
    pub start: ThreadStart,
    pub slot: ThreadSlot,
}

/// How a thread starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadStart {
    pub tid: u32,
    /// The start routine, as an index into the program's function table, and
    /// what it is called with.
    pub function: u32,
    pub argument: u32,
    pub stack: usize,
    pub tls: usize,
    /// The word cleared when the thread ends, or 0.
    pub clear_tid: usize,
    /// The word of the caller that now holds the thread's id, or 0.
    pub parent_tid: usize,
}

impl ThreadLaunch {
    /// Write it as `thread_slot_contract` lays it out.
    pub fn encode(&self, out: &mut [u8; contract::LAUNCH_RECORD_BYTES as usize]) {
        let (slot, start) = out.split_at_mut(contract::RECORD_BYTES as usize);
        self.slot.encode(slot);
        let from = &self.start;
        let fields = [from.tid as u64, from.function as u64, from.argument as u64, from.stack as u64,
            from.tls as u64, from.clear_tid as u64, from.parent_tid as u64];
        for (field, bytes) in fields.iter().zip(start.chunks_exact_mut(8)) {
            bytes.copy_from_slice(&field.to_le_bytes());
        }
    }
}

/// The caller's request, as `__clone` in the C library writes it: the system
/// call's arguments, and in the data area the start routine and its argument.
struct Request {
    flags: u32,
    stack: usize,
    parent_tid: usize,
    tls: usize,
    child_tid: usize,
    function: u32,
    argument: u32,
}

impl Request {
    fn read(host: &mut dyn HostIO, pid: u32, pointer_width: u8, channel: u64) -> Result<Self, Errno> {
        const ARGUMENTS: usize = 5;
        let mut arguments = [0u8; ARGUMENTS * ARG_SIZE];
        let mut start = [0u8; 8];
        let address = |offset: usize| channel.checked_add(offset as u64).ok_or(Errno::EFAULT);
        read_guest_bytes_into_at_any_address(host, pid as i32, address(ARGS_OFFSET)?, &mut arguments)?;
        read_guest_bytes_into_at_any_address(host, pid as i32, address(DATA_OFFSET)?, &mut start)?;
        let argument = |index: usize| {
            let at = index * ARG_SIZE;
            let value = u64::from_le_bytes(arguments[at..at + ARG_SIZE].try_into().unwrap());
            if pointer_width == 4 { u64::from(value as u32) } else { value }
        };
        let pointer = |index: usize| usize::try_from(argument(index)).map_err(|_| Errno::EFAULT);
        Ok(Self {
            flags: argument(0) as u32,
            stack: pointer(1)?,
            parent_tid: pointer(2)?,
            tls: pointer(3)?,
            child_tid: pointer(4)?,
            function: u32::from_le_bytes(start[..4].try_into().unwrap()),
            argument: u32::from_le_bytes(start[4..].try_into().unwrap()),
        })
    }
}

/// Whether a thread id can be stored at `address`.
fn check_word(host: &mut dyn HostIO, pid: u32, address: usize) -> Result<(), Errno> {
    if address == 0 || address % 4 != 0
        || host.proc_validate_range(pid as i32, address as u64, 4, ProcessMemoryAccess::Write) != 0
    {
        return Err(Errno::EFAULT);
    }
    Ok(())
}

/// Make the thread that task `caller` of `pid` asks for in its `channel`.
pub fn create(
    table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32, caller: u32, channel: u64,
) -> Result<ThreadLaunch, Errno> {
    if table.process_memory_group(pid)?.is_some() {
        return Err(Errno::EOPNOTSUPP);
    }
    let mut slot = None;
    let start = make(table, host, pid, caller, channel, |proc, host| {
        let threads = proc.threads.len() + 1;
        slot = Some(take_ready(proc, host, SlotUse::Thread, threads)?);
        Ok(slot.map(|slot| slot.id))
    });
    if let (Err(_), Some(slot), Some(proc)) = (start, slot, table.get_mut(pid)) {
        proc.thread_slots.give_back(slot.id)?;
    }
    Ok(ThreadLaunch { start: start?, slot: slot.ok_or(Errno::EAGAIN)? })
}

/// Everything of `create` but the slot, which `take_slot` provides if the
/// thread gets it now. The slot stays the caller's when this fails.
pub(crate) fn make(
    table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32, caller: u32, channel: u64,
    take_slot: impl FnOnce(&mut Process, &mut dyn HostIO) -> Result<Option<u32>, Errno>,
) -> Result<ThreadStart, Errno> {
    let proc = table.get(pid).ok_or(Errno::ESRCH)?;
    if !proc.is_live_explicit_tid(caller) {
        return Err(Errno::ESRCH);
    }
    let (pointer_width, vfork_child) = (proc.pointer_width, proc.vfork_child);
    let request = Request::read(host, pid, pointer_width, channel)?;
    let (tls, clear_tid) =
        crate::syscalls::thread_clone_settings(request.flags, request.tls, request.child_tid)?;
    if vfork_child {
        return Err(Errno::EAGAIN);
    }
    let parent_tid = if request.flags & CLONE_PARENT_SETTID != 0 {
        check_word(host, pid, request.parent_tid)?;
        request.parent_tid
    } else {
        0
    };
    if clear_tid != 0 {
        check_word(host, pid, clear_tid)?;
    }

    let slot = take_slot(table.get_mut(pid).ok_or(Errno::ESRCH)?, host)?;
    let tid = table.create_thread(pid, caller, request.stack, tls, clear_tid)?;
    if let Some(thread) = table.get_mut(pid).and_then(|proc| proc.get_thread_mut(tid)) {
        thread.slot = slot;
        thread.parent_tid_ptr = parent_tid;
    }
    if parent_tid != 0 && host.proc_write_bytes(pid as i32, parent_tid as u64, &tid.to_le_bytes()) != 0 {
        launch_failed(table, host, pid, tid)?;
        return Err(Errno::EFAULT);
    }
    Ok(ThreadStart {
        tid,
        function: request.function,
        argument: request.argument,
        stack: request.stack,
        tls,
        clear_tid,
        parent_tid,
    })
}

/// Undo `create`, up to the slot: no Worker runs the thread. `ESRCH` when the
/// thread is gone already, as after an exec.
pub fn launch_failed(table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32, tid: u32) -> Result<(), Errno> {
    let thread = table.get(pid).and_then(|proc| proc.get_thread(tid)).ok_or(Errno::ESRCH)?;
    let parent_tid = thread.parent_tid_ptr;
    table.exit_thread_with_io(pid, tid, false, host)?;
    if parent_tid != 0 {
        // The caller may have gone on and started another thread there.
        let mut word = [0u8; 4];
        if host.proc_read_bytes(pid as i32, parent_tid as u64, &mut word) == 0
            && u32::from_le_bytes(word) == tid
        {
            // Its memory may be gone; then nobody reads the word either.
            let _ = host.proc_write_bytes(pid as i32, parent_tid as u64, &[0; 4]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group_place::Gone;
    use crate::process::test_host::GuestMemoryHost;
    use crate::thread_slots::{SLOT_LENGTH, TlsLayout, give_back};
    use wasm_posix_shared::retirement::WORD_OFFSET;

    const CHANNEL: u64 = 0x1_0000;
    const PARENT_WORD: u64 = 0x3_0000;
    const CHILD_WORD: u64 = 0x3_0010;
    /// CLONE_VM, CLONE_THREAD, CLONE_SETTLS, CLONE_PARENT_SETTID and
    /// CLONE_CHILD_CLEARTID.
    const FLAGS: u32 = 0x0039_0100;

    fn setup(threads: u32) -> (ProcessTable, GuestMemoryHost, u32) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let proc = table.get_mut(pid).unwrap();
        proc.pointer_width = 4;
        proc.thread_slots.configure(threads, TlsLayout::new(100, 16).unwrap());
        (table, GuestMemoryHost::new(CHANNEL, 0x3_0000), pid)
    }

    fn ask(host: &mut GuestMemoryHost, flags: u32, parent_word: u64, child_word: u64) {
        // A wasm32 program may leave sign bits above an address.
        let arguments = [u64::from(flags), 0xffff_ffff_8000_0000, parent_word, 0x9000, child_word];
        for (index, argument) in arguments.iter().enumerate() {
            host.poke(CHANNEL + (ARGS_OFFSET + index * ARG_SIZE) as u64, &argument.to_le_bytes());
        }
        host.poke(CHANNEL + DATA_OFFSET as u64, &71u32.to_le_bytes());
        host.poke(CHANNEL + DATA_OFFSET as u64 + 4, &72u32.to_le_bytes());
    }

    fn word(host: &GuestMemoryHost) -> u32 {
        u32::from_le_bytes(host.peek(PARENT_WORD, 4).try_into().unwrap())
    }

    #[test]
    fn a_clone_makes_the_thread_with_its_slot_and_tells_the_parent() {
        let (mut table, mut host, pid) = setup(1);
        ask(&mut host, FLAGS, PARENT_WORD, CHILD_WORD);
        let launch = create(&mut table, &mut host, pid, pid, CHANNEL).unwrap();
        let start = launch.start;
        assert_eq!((start.function, start.argument), (71, 72));
        assert_eq!((start.stack, start.tls), (0x8000_0000, 0x9000));
        assert_eq!((start.clear_tid, start.parent_tid), (CHILD_WORD as usize, PARENT_WORD as usize));
        assert_eq!(word(&host), start.tid);
        let thread = table.get(pid).unwrap().get_thread(start.tid).unwrap();
        assert_eq!((thread.ctid_ptr, thread.slot), (CHILD_WORD as usize, Some(launch.slot.id)));
        assert_eq!(create(&mut table, &mut host, pid, pid, CHANNEL), Err(Errno::EAGAIN));
        assert_eq!(word(&host), start.tid);
    }

    #[test]
    fn unused_words_are_not_looked_at() {
        let (mut table, mut host, pid) = setup(1);
        ask(&mut host, 0x0001_0100, 3, 5);
        let launch = create(&mut table, &mut host, pid, pid, CHANNEL).unwrap().start;
        assert_eq!((launch.tls, launch.clear_tid, launch.parent_tid), (0, 0, 0));
    }

    #[test]
    fn a_bad_request_changes_nothing() {
        for (flags, parent_word, child_word, error) in [
            (0, PARENT_WORD, CHILD_WORD, Errno::ENOSYS),
            (0x100, PARENT_WORD, CHILD_WORD, Errno::ENOSYS),
            (FLAGS, 0, CHILD_WORD, Errno::EFAULT),
            (FLAGS, PARENT_WORD + 2, CHILD_WORD, Errno::EFAULT),
            (FLAGS, 0x4_0000, CHILD_WORD, Errno::EFAULT),
            (FLAGS, PARENT_WORD, CHILD_WORD + 1, Errno::EFAULT),
            (FLAGS, PARENT_WORD, 0x3_fffe, Errno::EFAULT),
        ] {
            let (mut table, mut host, pid) = setup(1);
            ask(&mut host, flags, parent_word, child_word);
            assert_eq!(create(&mut table, &mut host, pid, pid, CHANNEL), Err(error), "{flags:x} {parent_word:x} {child_word:x}");
            assert_eq!(word(&host), 0);
            assert!(table.get(pid).unwrap().threads.is_empty());
            // The slot was not used up either.
            ask(&mut host, FLAGS, PARENT_WORD, CHILD_WORD);
            create(&mut table, &mut host, pid, pid, CHANNEL).unwrap();
        }
        let (mut table, mut host, pid) = setup(1);
        ask(&mut host, FLAGS, PARENT_WORD, CHILD_WORD);
        assert_eq!(create(&mut table, &mut host, pid, pid, 0x9_0000), Err(Errno::EFAULT));
        assert_eq!(create(&mut table, &mut host, pid, pid + 1, CHANNEL), Err(Errno::ESRCH));
        table.get_mut(pid).unwrap().vfork_child = true;
        assert_eq!(create(&mut table, &mut host, pid, pid, CHANNEL), Err(Errno::EAGAIN));
    }

    #[test]
    fn a_memory_that_cannot_grow_gets_no_thread() {
        let (mut table, mut host, pid) = setup(1);
        ask(&mut host, FLAGS, PARENT_WORD, CHILD_WORD);
        host.grow_limit = Some(0);
        assert_eq!(create(&mut table, &mut host, pid, pid, CHANNEL), Err(Errno::ENOMEM));
        assert!(table.get(pid).unwrap().threads.is_empty());
        host.grow_limit = None;
        create(&mut table, &mut host, pid, pid, CHANNEL).unwrap();
        assert!(host.cleared.is_empty());
    }

    #[test]
    fn a_failed_launch_leaves_no_trace() {
        let (mut table, mut host, pid) = setup(1);
        ask(&mut host, FLAGS, PARENT_WORD, CHILD_WORD);
        let first = create(&mut table, &mut host, pid, pid, CHANNEL).unwrap();
        launch_failed(&mut table, &mut host, pid, first.start.tid).unwrap();
        assert_eq!(word(&host), 0);
        assert_eq!(launch_failed(&mut table, &mut host, pid, first.start.tid), Err(Errno::ESRCH));
        give_back(&mut table, &mut host, pid, first.slot.id, Gone::Surely).unwrap();

        let second = create(&mut table, &mut host, pid, pid, CHANNEL).unwrap();
        assert_eq!(second.slot.address, first.slot.address);
        // Nothing of the first thread is left there.
        let (slot, block) = (second.slot.address, second.slot.block.reserved);
        let channel = slot + 0x1_0000;
        assert_eq!(host.cleared, [(slot as u64, SLOT_LENGTH as u64), (block.address as u64, block.length as u64)]);
        assert_eq!(host.memory.len(), (slot + SLOT_LENGTH).max(block.address + block.length) - CHANNEL as usize);
        assert_eq!(host.peek((channel + WORD_OFFSET) as u64, 8), (channel as u64).to_le_bytes());
        // A Worker may still write to this slot, and the caller reused its word.
        host.poke(PARENT_WORD, &9u32.to_le_bytes());
        launch_failed(&mut table, &mut host, pid, second.start.tid).unwrap();
        assert_eq!(word(&host), 9);
        give_back(&mut table, &mut host, pid, second.slot.id, Gone::Perhaps).unwrap();
        let third = create(&mut table, &mut host, pid, pid, CHANNEL).unwrap();
        assert_ne!(third.slot.address, second.slot.address);
        give_back(&mut table, &mut host, pid, second.slot.id, Gone::Surely).unwrap();
    }
}
