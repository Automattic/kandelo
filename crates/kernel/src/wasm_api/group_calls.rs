//! Calls that change the memory of a memory group
//! (`runtime_core::group_operation::GroupCall`).

use super::*;
use runtime_core::group_operation::GroupCall;

/// Serve call `nr` of the bound task `tid` of `pid`, or `None` if it is not
/// such a call.
pub(super) fn serve(pid: u32, tid: u32, nr: u32, raw: &[i64; 6]) -> Option<ChannelDispatchOutcome> {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let (result, errno) = match table.serve_group_call(pid, tid, nr, raw, &mut WasmHostIO)? {
        Ok(GroupCall::Done(value, errno)) => (value, errno),
        Ok(GroupCall::Waits(generation)) => {
            (generation as i64, wasm_posix_shared::wait_completion_wire::PARKED_ERRNO)
        }
        Err(error) => (-1, error as u32),
    };
    let export_result = if errno == 0 { result as i32 } else { -(errno as i32) };
    Some(ChannelDispatchOutcome { channel_result: result, channel_errno: errno, export_result })
}

/// Go on with those that wait, if it is time.
pub(super) fn settle() {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.next_group_call().is_none() {
        return;
    }
    let _gkl = GklGuard::acquire();
    // Without a clock it is always time.
    let now = crate::wait_park::now_ns(&mut WasmHostIO).unwrap_or(i64::MAX);
    table.settle_group_calls(now, &mut WasmHostIO);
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
