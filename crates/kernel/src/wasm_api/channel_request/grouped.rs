//! Requests of programs in memory groups. Their channels lie in the group's
//! memory, whose own books say what may still be written there
//! (`runtime_core::group_completion`).

use super::*;
use runtime_core::group_completion::{Left, Taken};
use wasm_posix_shared::memory_group::ReceiptRecord;

fn table() -> &'static mut crate::process_table::ProcessTable {
    unsafe { &mut *PROCESS_TABLE.0.get() }
}

/// The group's record of a thread, if its program is in a group.
pub(super) fn receipt(pid: u32, tid: u32, generation: u64) -> Option<ReceiptRecord> {
    table().group_channel_receipt(pid, tid, generation)
}

/// The same for the program that `pid` runs now.
pub(super) fn current(pid: u32, tid: u32) -> Option<ReceiptRecord> {
    let generation = table().get(pid)?.exec_generation;
    receipt(pid, tid, generation)
}

/// Whether the thread's `clone` is served, waits for nothing in the kernel and
/// has made no thread yet: the host asks for that now.
fn goes_on(receipt: ReceiptRecord) -> bool {
    matches!(table().taken_group_request(receipt), Some(Taken::Served { syscall: ext::SYS_CLONE, cloned: false, .. }))
        && !crate::wait_park::with(|parks| parks.owns_task(receipt.pid, receipt.tid))
}

/// The kernel made the thread that the `clone` of `tid` asked for.
pub(in super::super) fn cloned(pid: u32, tid: u32) {
    if let Some(receipt) = current(pid, tid) {
        table().note_group_clone(receipt).unwrap_or_else(|error| lost(error));
    }
}

/// The request of a thread that the host has the answer to.
pub(super) fn served(pid: u32, tid: u32) -> Option<Request> {
    let receipt = current(pid, tid)?;
    let Some(Taken::Served { token, .. }) = table().taken_group_request(receipt) else { return None };
    Some(Request { channel: 0, flags: 0, state: RequestState::Waits, group: Some((receipt, token)) })
}

pub(super) fn request(scratch: usize, channel: u64, receipt: ReceiptRecord) -> Result<u32, Errno> {
    let ReceiptRecord { pid, tid, .. } = receipt;
    // A `clone` that waited for the group's memory goes on in the host.
    if goes_on(receipt) {
        return Ok(left::CLONE);
    }
    let taken = {
        let _gkl = GklGuard::acquire();
        table().take_group_request(receipt, &mut WasmHostIO).map_err(or_lost)?
    };
    let Left::Serve { token, flags } = taken else { return Ok(said(receipt, taken) | news()) };
    let header = read_header(pid, channel)?;
    let request = Request { channel, flags, state: RequestState::Waits, group: Some((receipt, token)) };
    act(scratch, pid, tid, request, &header)
}

/// The served call of a thread waits, in the kernel or in the host.
pub(super) fn waits(receipt: ReceiptRecord) -> Result<u32, Errno> {
    let _gkl = GklGuard::acquire();
    let left = table().group_request_waits(receipt, &mut WasmHostIO)?;
    Ok(said(receipt, left))
}

/// The `clone` of a thread waits for its group.
pub(in super::super) fn clone_waits(pid: u32, tid: u32) {
    if let Some(receipt) = current(pid, tid) {
        waits(receipt).unwrap_or_else(|error| lost(error));
    }
}

/// Give the thread the answer to call `token`.
pub(super) fn answer(receipt: ReceiptRecord, token: u64, value: i64, errno: u32, no_restart: bool) -> Result<u32, Errno> {
    let _gkl = GklGuard::acquire();
    table().complete_group_channel_request(receipt, token, value, errno)?;
    if no_restart {
        table().keep_group_answer(receipt, &mut WasmHostIO).map_err(or_lost)?;
    }
    go_on(receipt).map_err(or_lost)
}

fn go_on(receipt: ReceiptRecord) -> Result<u32, Errno> {
    let left = table().go_on_with_group_request(receipt, &mut WasmHostIO)?;
    Ok(said(receipt, left))
}

/// What the host has to do after `left`.
fn said(receipt: ReceiptRecord, left: Left) -> u32 {
    let ReceiptRecord { pid, tid, .. } = receipt;
    match left {
        Left::Over => {
            note_thread_at(pid, tid, At::Program);
            left::ANSWERED
        }
        Left::Gone => 0,
        Left::Waits { stopped } => {
            if stopped {
                kernel_hold_if_stopped(pid, tid);
            }
            left::WAITS | if table().next_group_call().is_some() { left::TIMER } else { 0 }
        }
        Left::Serve { .. } => unreachable!("a call is served once"),
    }
}

/// See `super::deliver`. To listen while a request waits would also pin the
/// page of its channel, for which there may be no room while the group's memory
/// changes.
pub(super) fn deliver(receipt: ReceiptRecord, value: i32, errno: u32, flags: u32) -> bool {
    use wasm_posix_shared::wait_completion_wire::{FLAG_CONTINUED, FLAG_SUPPRESS_RESTART};
    let _gkl = GklGuard::acquire();
    let ReceiptRecord { pid, tid, .. } = receipt;
    let went = match table().taken_group_request(receipt) {
        // The host makes the request again, goes on with the clone, or looks
        // for the next request.
        Some(Taken::New) | None if flags & FLAG_CONTINUED != 0 => return true,
        Some(Taken::Served { syscall: ext::SYS_CLONE, .. }) if flags & FLAG_CONTINUED != 0 => return true,
        // It was answered when its program ended.
        Some(Taken::New) | None => return false,
        // It waits for more than for its process.
        Some(Taken::Served { .. }) if flags & FLAG_CONTINUED != 0 => return false,
        Some(Taken::Answered) => go_on(receipt),
        Some(Taken::Served { token, .. }) => finish(
            pid, tid,
            Request { channel: 0, flags: 0, state: RequestState::Waits, group: Some((receipt, token)) },
            value.into(), errno, flags & FLAG_SUPPRESS_RESTART != 0,
        ),
    };
    went.unwrap_or_else(|error| lost(error)) & left::ANSWERED != 0
}

/// Nobody can say what the programs of a group whose memory is lost still see.
pub(in super::super) fn lost(error: Errno) -> ! {
    panic!("the memory of a group is lost: {error:?}")
}

/// `EIO` says that the group's memory is lost, whoever asked. Other errors
/// concern one program.
fn or_lost(error: Errno) -> Errno {
    if error == Errno::EIO { lost(error) } else { error }
}

/// Let the thread leave its program, or (`CHANNEL_CLOSED`) forget its channel.
/// Returns whether it was told to.
pub(super) fn retire(receipt: ReceiptRecord, reason: u32) -> bool {
    let _gkl = GklGuard::acquire();
    let told = if reason == left::CHANNEL_CLOSED {
        table().detach_group_channel(receipt, &mut WasmHostIO).map(|()| false)
    } else {
        table().retire_group_request(receipt, &mut WasmHostIO)
    };
    match told {
        Ok(told) => told,
        // The program still runs. The group's stop ends its threads.
        Err(Errno::ESRCH) => false,
        Err(error) => lost(error),
    }
}

/// The host has a channel for thread `tid` of `pid`, if that is in a group.
pub(super) fn attach(pid: u32, tid: u32, channel: u64) -> Result<(), Errno> {
    let _gkl = GklGuard::acquire();
    // Its image may still be on the way: `current` would not find it.
    let Some(admission) = table().memory_group_task(pid, tid)? else { return Ok(()) };
    table().bind_group_completion_channel(admission.record(), u32::try_from(channel).map_err(|_| Errno::EFAULT)?)
}
