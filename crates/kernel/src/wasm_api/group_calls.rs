//! Calls that work on the memory of a whole memory group
//! (`runtime_core::group_operation`).

use super::*;
use runtime_core::fork_start::ForkLaunch;
use runtime_core::group_operation::{GroupCall, GroupThread};
use runtime_core::memory_group::StorageReply;
use wasm_posix_shared::memory_group::ReceiptRecord;
use wasm_posix_shared::thread_slot_contract as contract;

struct Forks;

impl runtime_core::group_operation::Forks for Forks {
    fn launch(&mut self, caller: ReceiptRecord, token: u64, fork: ForkLaunch) -> Result<(), Errno> {
        program_launch::launch_group_fork(caller, token, fork)
    }

    fn remove(&mut self, child: u32) {
        program_launch::take_back(child);
    }
}

/// Serve call `nr` of the bound task `tid` of `pid`, or `None` if it is not
/// such a call.
pub(super) fn serve(pid: u32, tid: u32, nr: u32, raw: &[i64; 6]) -> Option<ChannelDispatchOutcome> {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let (result, errno) = match table.serve_group_call(pid, tid, nr, raw, &mut Forks, &mut WasmHostIO)? {
        Ok(GroupCall::Done(value, errno)) => (value, errno),
        Ok(GroupCall::Waits(generation)) => {
            (generation as i64, wasm_posix_shared::wait_completion_wire::PARKED_ERRNO)
        }
        Err(error) => (-1, error as u32),
    };
    let export_result = if errno == 0 { result as i32 } else { -(errno as i32) };
    Some(ChannelDispatchOutcome { channel_result: result, channel_errno: errno, export_result })
}

/// Serve `fork` for `tid` of `pid`, or `None` if it is in no memory group.
/// Returns the generation of the caller's wait.
pub(super) fn fork(pid: u32, tid: u32) -> Option<Result<u64, Errno>> {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.serve_group_fork(pid, tid, &mut Forks, &mut WasmHostIO)
}

/// Serve `clone` for `tid` of `pid`, or `None` if it is in no memory group.
pub(super) fn create_thread(
    table: &mut crate::process_table::ProcessTable, pid: u32, tid: u32,
) -> Option<Result<GroupThread, Errno>> {
    let _gkl = GklGuard::acquire();
    table.create_group_thread(pid, tid, &mut Forks, &mut WasmHostIO)
}

/// Write what `kernel_thread_create` says about `made`, and return its answer.
pub(super) fn write_thread(made: GroupThread, out: &mut [u8]) -> Result<i32, Errno> {
    match made {
        GroupThread::Made((launch, descriptor)) => {
            let (record, place) = out.split_at_mut(contract::LAUNCH_RECORD_BYTES as usize);
            launch.encode(record.try_into().map_err(|_| Errno::EFAULT)?);
            StorageReply { descriptor: Some(descriptor), value: 0, wait: None }.encode(place)?;
            Ok(0)
        }
        GroupThread::Waits(generation) => {
            out[..8].copy_from_slice(&generation.to_le_bytes());
            Ok(contract::CREATE_WAITS)
        }
    }
}

/// Program `generation` of `pid` is gone: end what it had asked for.
pub(super) fn end_those_of(pid: u32, generation: u64) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.end_group_calls_of(pid, generation, now(), &mut Forks, &mut WasmHostIO);
}

/// Without a clock it is always time.
fn now() -> i64 {
    crate::wait_park::now_ns(&mut WasmHostIO).unwrap_or(i64::MAX)
}

/// Go on with those that wait, if it is time.
pub(super) fn settle() {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.next_group_call().is_none() {
        return;
    }
    let _gkl = GklGuard::acquire();
    let now = now();
    table.settle_group_calls(now, &mut Forks, &mut WasmHostIO);
    table.settle_group_requests(now, &mut WasmHostIO).unwrap_or_else(|error| channel_request::lost(error));
}

/// The wait `token` that `host_group_memory_wait` began on memory `resource`
/// is over: the word was notified, or the time has passed. The host then
/// collects the answers that this led to (`kernel_drain_wait_completions`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_group_memory_woken(resource: u64, token: u64) -> i32 {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.group_memory_woken(resource, token).map_or_else(|error| -(error as i32), |()| 0)
}
