//! Requests of programs, each served in one kernel entry, and the calls among
//! them that wait in the kernel (`runtime_core::blocked_call`).

use super::*;
use crate::blocked_retry::result_needs_target;
use crate::cpu_time::At;
use crate::blocked_call::{Arguments, BlockedCall, Call, Wait, wait_of};
use crate::wait_park::Resume;
use crate::wait_queue::{WaitKind, WakeSource};

/// Serve one request of thread `tid` of `pid`. The channel at `scratch_ptr`
/// holds what the program wrote in its own: the number, the six argument words
/// and, with `serve_call::RECORD`, the record. The answer goes where
/// `kernel_handle_channel` puts it, and `EAGAIN` is always the program's. A
/// call that has to wait is `PARKED_ERRNO`. See `serve_call` for the rest.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_serve_call(scratch_ptr: usize, capacity: u32, pid: u32, tid: u32, options: u32) -> i32 {
    use wasm_posix_shared::abi::serve_call::*;
    use wasm_posix_shared::channel::*;
    use wasm_posix_shared::wait_completion_wire::PARKED_ERRNO;
    use wasm_posix_shared::wakeup_event_wire::SETTLED_NOT_SHARED as NOT_SHARED;
    if scratch_ptr == 0 || capacity as usize != MIN_CHANNEL_SIZE {
        return -(Errno::EINVAL as i32);
    }
    let bound = kernel_set_current_tid(pid, tid);
    if bound < 0 {
        return bound;
    }
    // SAFETY: the host lends the whole channel for this call. No other view of
    // it is alive while this one is used.
    let header = || unsafe { core::slice::from_raw_parts_mut(scratch_ptr as *mut u8, DATA_OFFSET) };
    let nr = u32::from_le_bytes(header()[SYSCALL_OFFSET..SYSCALL_OFFSET + 4].try_into().unwrap());
    let raw = core::array::from_fn(|index| {
        let at = ARGS_OFFSET + index * ARG_SIZE;
        i64::from_le_bytes(header()[at..at + ARG_SIZE].try_into().unwrap())
    });
    note_thread_at(pid, tid, At::Kernel);
    crate::syscall_trace::note(&mut WasmHostIO, pid, tid, nr, raw);
    let signals = options & SIGNALS != 0;
    if options & RECORD != 0 {
        // A record names its own memory. Anything that is none is `EINVAL`.
        let capture = syscalls::stat_lease::begin(nr, signals.into());
        handle_owned_channel_allocation(scratch_ptr, capacity as usize, pid, ChannelTransport::Record);
        drop(capture);
    } else {
        let outcome = serve(pid, nr, &raw);
        header()[RETURN_OFFSET..RETURN_OFFSET + 8].copy_from_slice(&outcome.channel_result.to_le_bytes());
        header()[ERRNO_OFFSET..ERRNO_OFFSET + 4].copy_from_slice(&outcome.channel_errno.to_le_bytes());
    }
    let ended = || Some(kernel_get_process_exit_signal(pid)).filter(|signal| *signal > 0).map(|signal| ENDED + signal);
    if let Some(ended) = ended() {
        return ended;
    }
    let errno = u32::from_le_bytes(header()[ERRNO_OFFSET..ERRNO_OFFSET + 4].try_into().unwrap());
    if errno == PARKED_ERRNO {
        note_thread_at(pid, tid, |_| At::Waiting);
        let at = ARGS_OFFSET + NEXT_TIMEOUT_ARGUMENT * ARG_SIZE;
        header()[at..at + ARG_SIZE].copy_from_slice(&next_timeout_after_park().to_le_bytes());
        return 0;
    }
    let mut caught = 0;
    if signals && signal_dequeue_has_work(pid, tid, true) != 0 {
        let record = (scratch_ptr + SIG_BASE) as *mut u8;
        caught = kernel_dequeue_signal(pid, tid, record, wasm_posix_shared::kernel_scratch_wire::SIGNAL_DELIVERY_BYTES);
        if let Some(ended) = ended() {
            return ended;
        }
        let result = i64::from_le_bytes(header()[RETURN_OFFSET..RETURN_OFFSET + 8].try_into().unwrap());
        if caught > 0 && options & RECORD == 0 && result > 0 {
            keep_answer(pid, tid, record);
        }
    }
    if options & SETTLE != 0 && caught >= 0 {
        // The program goes on with all that it shares with others, or not at all.
        let mut settled = kernel_settle_wakeup_events(pid) | SETTLED;
        if settled & NOT_SHARED != 0 {
            settled &= !NOT_SHARED;
            let failed = refuse(Errno::EIO);
            header()[RETURN_OFFSET..RETURN_OFFSET + 8].copy_from_slice(&failed.channel_result.to_le_bytes());
            header()[ERRNO_OFFSET..ERRNO_OFFSET + 4].copy_from_slice(&failed.channel_errno.to_le_bytes());
        }
        header()[STATUS_OFFSET..STATUS_OFFSET + 4].copy_from_slice(&settled.to_le_bytes());
    }
    note_thread_at(pid, tid, At::Program);
    caught
}

/// The call whose signal was just caught did something, and must not be made
/// again for `SA_RESTART`. `record` is the delivery record.
fn keep_answer(pid: u32, tid: u32, record: *mut u8) {
    use wasm_posix_shared::channel::{SIG_BASE, SIG_FLAGS};
    let _ = kernel_signal_suppress_restart(pid, tid);
    // SAFETY: a whole record is there.
    unsafe {
        let flags = record.add(SIG_FLAGS - SIG_BASE).cast::<u32>();
        flags.write_unaligned((u32::from_le(flags.read_unaligned()) & !wasm_posix_shared::signal::SA_RESTART).to_le());
    }
}

/// Whether a call that ended with `errno` has not been answered.
fn would_block(nr: u32, errno: u32) -> bool {
    errno == crate::entropy_read::UNFINISHED as u32 || result_needs_target(nr, errno)
}

fn refuse(error: Errno) -> ChannelDispatchOutcome {
    ChannelDispatchOutcome::narrow(-(error as i32))
}

/// The error a program gets for `errno`: a caller that does not want to wait
/// gets `EAGAIN`.
fn answer(errno: u32) -> u32 {
    if errno == wasm_posix_shared::wait_completion_wire::FINAL_EAGAIN_ERRNO { Errno::EAGAIN as u32 } else { errno }
}

fn serve(pid: u32, nr: u32, raw: &[i64; 6]) -> ChannelDispatchOutcome {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let tid = table.current_tid();
    let Some(proc) = table.get(pid) else { return refuse(Errno::ESRCH) };
    let mut call = match Call::read(&mut WasmHostIO, pid, proc.pointer_width, nr, raw) {
        Ok(call) => call,
        Err(error) => {
            table.clear_current_tid_binding();
            return refuse(error);
        }
    };
    let outcome = run(pid, &mut call, 0, false);
    if !would_block(nr, outcome.channel_errno) {
        return ChannelDispatchOutcome { channel_errno: answer(outcome.channel_errno), ..outcome };
    }
    match park(pid, tid, call) {
        Ok(None) => outcome,
        Ok(Some(generation)) => {
            let parked = wasm_posix_shared::wait_completion_wire::PARKED_ERRNO;
            ChannelDispatchOutcome {
                channel_result: generation as i64,
                channel_errno: parked,
                export_result: -(parked as i32),
            }
        }
        Err(error) => refuse(error),
    }
}

/// Run `call` for the task that is bound, on what `token` pins, for the `last`
/// time if its time is up.
fn run(pid: u32, call: &mut Call, token: i64, last: bool) -> ChannelDispatchOutcome {
    let _ = crate::wait_park::take_wait_until();
    // SAFETY: nothing is in an empty region.
    let nothing = || ChannelScratchRegion::new(8, 0).expect("an empty region");
    match &mut call.arguments {
        Arguments::Buffer(args) => dispatch_request::<true>(pid, call.nr, args, nothing(), token),
        Arguments::Structures(args) => dispatch_request::<false>(pid, call.nr, args, nothing(), token),
        Arguments::Copied(request) => {
            let region = match request.region() {
                Ok(region) => region,
                Err(error) => return refuse(error),
            };
            let outcome = dispatch_request::<false>(pid, call.nr, request.args(), region, token);
            let result = (outcome.channel_errno == 0).then_some(outcome.channel_result);
            match request.write_results(&mut WasmHostIO, pid, result) {
                Ok(()) => outcome,
                Err(error) => refuse(error),
            }
        }
        Arguments::Readiness(request) => {
            let region = match request.region() {
                Ok(region) => region,
                Err(error) => return refuse(error),
            };
            let outcome = dispatch_request::<false>(pid, call.nr, request.attempt(call.nr, last), region, token);
            if outcome.channel_errno != 0 {
                return outcome;
            }
            match request.write_results(&mut WasmHostIO, pid) {
                Ok(()) => outcome,
                Err(error) => refuse(error),
            }
        }
    }
}

/// Whether `call` is one that tells what is ready.
fn asks_what_is_ready(call: &Call) -> bool {
    matches!(call.arguments, Arguments::Readiness(_))
}

/// The pin that the attempt of `tid` which just ended made, or 0.
fn pin_of(pid: u32, tid: u32) -> i64 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    table.get(pid).and_then(|proc| proc.blocked_retries.token_of(tid)).unwrap_or(0)
}

/// How much `tid` has of a read of random bytes that goes on, or 0.
fn delivered_to(pid: u32, tid: u32) -> i32 {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    table.get(pid).and_then(|proc| proc.entropy_reads.delivered(tid)).unwrap_or(0)
}

fn release_pin(pid: u32, tid: u32, token: i64) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if let Some((proc, locks)) = table.process_and_advisory_locks(pid) {
        let _ = syscalls::release_blocking_retry_binding(proc, locks, &mut WasmHostIO, tid, token);
    }
}

/// Nanoseconds until `seconds` and `nanoseconds` on the real-time clock.
fn until_realtime((seconds, nanoseconds): (i64, i64)) -> Result<i64, Errno> {
    let (now, part) = HostIO::host_clock_gettime(&mut WasmHostIO, wasm_posix_shared::clock::CLOCK_REALTIME)?;
    let left = seconds.saturating_sub(now).saturating_mul(1_000_000_000);
    Ok(left.saturating_add(nanoseconds.saturating_sub(part)).max(0))
}

/// Let `call`, which found nothing, wait. `None` if it must not.
fn park(pid: u32, tid: u32, call: Call) -> Result<Option<u64>, Errno> {
    let token = pin_of(pid, tid);
    let parked = (|| {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        // Gone if a signal ended the process in the attempt.
        let Some(proc) = table.get(pid).filter(|proc| proc.is_live_explicit_tid(tid)) else { return Ok(None) };
        let Some(Wait { sources, probe, timeout_ns, until, timed_out }) = wait_of(proc, tid, &call) else { return Ok(None) };
        let left = match until {
            Some(until) => Some(until_realtime(until)?),
            None => timeout_ns.map(|ns| i64::try_from(ns).unwrap_or(i64::MAX)),
        };
        let ends = crate::wait_park::take_wait_until();
        let now = if probe || left.is_some() { crate::wait_park::now_ns(&mut WasmHostIO)? } else { 0 };
        let deadline = left.map(|left| now.saturating_add(left)).or(ends);
        let delivered = delivered_to(pid, tid);
        let readiness = asks_what_is_ready(&call);
        let kind = if readiness {
            WaitKind::Poll
        } else {
            crate::blocked_retry::BlockingRetryOperation::from_syscall(call.nr)
                .map_or(WaitKind::Call, |operation| WaitKind::Transfer { operation })
        };
        // `crate::syscall_restart` decides for a call that asks what is ready.
        let restartable = readiness || timeout_ns.is_none();
        let call = BlockedCall { call, token, probe, timed_out, over: false, restartable, missed: false, delivered };
        crate::wait_park::with(|parks| {
            if probe {
                parks.probe_calls_from(now);
            }
            if delivered > 0 {
                parks.go_on_next_turn();
            }
            parks.park(pid, tid, kind, sources, deadline, Resume::Call(call))
        })
        .map(Some)
    })();
    if token > 0 && !matches!(parked, Ok(Some(_))) {
        release_pin(pid, tid, token);
    }
    parked
}

/// What `call`, which goes on waiting, has to wait for now, if that can have
/// changed: an epoll that it asks about may watch more than before.
fn wait_again(pid: u32, tid: u32, blocked: &mut BlockedCall) -> Option<Vec<WakeSource>> {
    if !asks_what_is_ready(&blocked.call) {
        return None;
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let wait = wait_of(table.get(pid)?, tid, &blocked.call)?;
    if wait.probe && !blocked.probe {
        let now = crate::wait_park::now_ns(&mut WasmHostIO).ok()?;
        crate::wait_park::with(|parks| parks.probe_calls_from(now));
    }
    blocked.probe = wait.probe;
    Some(wait.sources)
}

/// Run every waiting call again for which `dirty` or the time `now` says so.
/// Returns whether there was one.
pub(super) fn settle_calls(dirty: &[WakeSource], now: Option<i64>) -> bool {
    let calls = crate::wait_park::with(|parks| parks.take_calls(dirty, now, &is_stopped));
    let any = !calls.is_empty();
    for (id, pid, tid, mut blocked) in calls {
        if kernel_set_current_tid(pid, tid) < 0 {
            // The signal sweep retires the wait of a task that is gone.
            crate::wait_park::with(|parks| parks.keep_call(id, blocked));
            continue;
        }
        let outcome = run(pid, &mut blocked.call, blocked.token, blocked.over);
        let blocks = would_block(blocked.call.nr, outcome.channel_errno);
        if blocks && !blocked.over {
            blocked.token = pin_of(pid, tid);
            blocked.delivered = delivered_to(pid, tid);
            let sources = wait_again(pid, tid, &mut blocked);
            crate::wait_park::with(|parks| {
                parks.keep_call(id, blocked);
                if let Some(sources) = sources {
                    parks.watch(id, sources);
                }
            });
            continue;
        }
        if let (true, Arguments::Readiness(request)) = (blocked.over, &blocked.call.arguments) {
            // An image-build kernel's task spent the time it waited.
            crate::image_build_determinism::credit_task_wait(pid, tid, request.timeout_ns.unwrap_or(0));
        }
        let value = match outcome.channel_errno {
            _ if blocks => blocked.timed_out,
            0 => outcome.channel_result as i32,
            errno => -(answer(errno) as i32),
        };
        let flags = publish_directly(pid, tid, value);
        crate::wait_park::with(|parks| parks.finish_call(id, blocked, value, flags));
    }
    any
}
