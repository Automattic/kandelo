//! What the owner of a computer can learn of its processes, and the signals it
//! can send them. The forms are those of `machine_request_wire`.

use wasm_posix_shared::Errno;
use wasm_posix_shared::signal::NSIG;

use crate::IoBuffer;
use crate::machine_request::append_blob;
use crate::process::{HostIO, Process, ProcessState};
use crate::process_table::ProcessTable;

/// The processes that have not ended, for `KIND_LIST_PROCESSES`. One that
/// waits for its parent to take its status is in `/proc` only.
pub fn processes(table: &ProcessTable, host: &mut dyn HostIO) -> Result<IoBuffer<u8>, Errno> {
    let mut out = IoBuffer::new();
    for process in table.iter() {
        let state = match process.state {
            ProcessState::Running => b'R',
            ProcessState::Stopped => b'T',
            ProcessState::Exited | ProcessState::Limbo => continue,
        };
        let mapped = process.memory.mappings().iter().map(|mapping| mapping.len as u64).sum::<u64>();
        // To grow a memory to nothing says how large it is. That of a program
        // in a memory group belongs to the group.
        let memory = host.proc_grow_memory(process.pid as i32, 0).unwrap_or(0);
        let ids = [process.pid, process.ppid, process.effective_uid(), process.effective_gid(), state.into()];
        append_words(&mut out, &ids)?;
        append(&mut out, &mapped.to_le_bytes())?;
        append(&mut out, &memory.to_le_bytes())?;
        append_blob(&mut out, command(process))?;
        append_blob(&mut out, &crate::procfs::generate_cmdline(process)?)?;
    }
    Ok(out)
}

/// The last part of the name by which `process` was started.
fn command(process: &Process) -> &[u8] {
    let Some(name) = process.argv.first() else { return b"[kernel]" };
    name.rsplit(|byte| *byte == b'/').next().unwrap_or(name)
}

pub fn append(out: &mut IoBuffer<u8>, bytes: &[u8]) -> Result<(), Errno> {
    out.try_reserve(bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}

pub fn append_words(out: &mut IoBuffer<u8>, words: &[u32]) -> Result<(), Errno> {
    words.iter().try_for_each(|word| append(out, &word.to_le_bytes()))
}

/// Send `pid` a signal that comes from no process, or only find out whether it
/// is there if `signum` is 0. A signal that the process does not handle takes
/// effect at once, whatever its threads are doing.
pub fn signal(table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32, signum: u32) -> Result<(), Errno> {
    if signum >= NSIG {
        return Err(Errno::EINVAL);
    }
    let (process, locks) = table.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
    if !process.is_live_explicit_tid(process.pid) {
        return Err(Errno::ESRCH);
    }
    if signum == 0 {
        return Ok(());
    }
    // As if the process had sent it itself.
    let sender = process.real_uid();
    process.raise_signal_with_metadata(signum, 0, 0, pid, sender);
    if let Some(tid) = process.pick_thread_for_shared_signal(signum) {
        let _ = crate::signal::deliver_pending_signals_for_tid_with_locks(process, locks, host, tid);
    }
    crate::wait_park::with(|parks| parks.owe_settle());
    Ok(())
}
