//! Requests of programs, each served in one kernel entry, and the calls among
//! them that wait in the kernel (`runtime_core::blocked_call`).

use super::*;
use crate::blocked_retry::result_needs_target;
use crate::cpu_time::At;
use crate::blocked_call::{Arguments, BlockedCall, Call, Wait, wait_of};
use crate::wait_park::{Due, Resume};
use crate::wait_queue::{WaitKind, WaiterId, WakeSource};

/// Serve one request of thread `tid` of `pid`. The channel at `scratch_ptr`
/// holds what the program wrote in its own: the number, the six argument words
/// and, with `serve_call::RECORD`, the record. The answer goes where
/// `kernel_handle_channel` puts it, and `EAGAIN` is always the program's. A
/// call that has to wait is `PARKED_ERRNO`. See `serve_call` for the rest.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_serve_call(scratch_ptr: usize, capacity: u32, pid: u32, tid: u32, options: u32) -> i32 {
    use wasm_posix_shared::abi::serve_call::*;
    use wasm_posix_shared::channel::*;
    use wasm_posix_shared::program_extensions::checkpoint_v1;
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
    let signals = options & SIGNALS != 0;
    // A request that defers its signals takes no checkpoint request either
    // (`libc/glue/channel_syscall.c`): a freeze could not end its wait for a
    // turn, so it has none. Its clock read has no dispatch that brings the
    // reading: in a copy that follows a log which still grows, it waits for
    // the feed that does.
    let waits_for_turn = if signals {
        nr != checkpoint_v1::PARK_SYSCALL && !takes_turn(pid, tid, false)
    } else {
        nr == wasm_posix_shared::Syscall::ClockGettime as u32 && crate::replication::awaits_reading(pid, tid)
    };
    if !waits_for_turn {
        note_thread_at(pid, tid, At::Kernel);
        crate::syscall_trace::note(&mut WasmHostIO, pid, tid, nr, raw);
    }
    if waits_for_turn {
        // The thread makes the call again at its turn (`FLAG_CONTINUED`).
        unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
        let generation = crate::wait_park::with(|parks| parks.hold_for_turn(pid, tid));
        header()[RETURN_OFFSET..RETURN_OFFSET + 8].copy_from_slice(&generation.to_le_bytes());
        header()[ERRNO_OFFSET..ERRNO_OFFSET + 4].copy_from_slice(&PARKED_ERRNO.to_le_bytes());
    } else if options & RECORD != 0 {
        // A record names its own memory. Anything that is none is `EINVAL`.
        let capture = syscalls::stat_lease::begin(nr, signals.into());
        handle_owned_channel_allocation(scratch_ptr, capacity as usize, pid, ChannelTransport::Record);
        drop(capture);
    } else {
        let outcome = if nr == checkpoint_v1::PARK_SYSCALL {
            park_frozen(pid, tid)
        } else {
            group_calls::serve(pid, tid, nr, &raw).unwrap_or_else(|| serve(pid, nr, &raw))
        };
        header()[RETURN_OFFSET..RETURN_OFFSET + 8].copy_from_slice(&outcome.channel_result.to_le_bytes());
        header()[ERRNO_OFFSET..ERRNO_OFFSET + 4].copy_from_slice(&outcome.channel_errno.to_le_bytes());
    }
    let ended = || Some(kernel_get_process_exit_signal(pid)).filter(|signal| *signal > 0).map(|signal| ENDED + signal);
    if let Some(ended) = ended() {
        return ended;
    }
    let errno = u32::from_le_bytes(header()[ERRNO_OFFSET..ERRNO_OFFSET + 4].try_into().unwrap());
    if errno == PARKED_ERRNO {
        // A wait for a turn is no cancellation point: a cancel stays for the
        // call itself.
        if options & CANCEL_WAKES != 0 && !waits_for_turn {
            let generation = u64::from_le_bytes(header()[RETURN_OFFSET..RETURN_OFFSET + 8].try_into().unwrap());
            cancel_point(pid, tid, generation);
        }
        note_thread_at(pid, tid, |_| At::Waiting);
        if options & CHECKPOINT != 0 {
            let generation = u64::from_le_bytes(header()[RETURN_OFFSET..RETURN_OFFSET + 8].try_into().unwrap());
            crate::wait_park::with(|parks| parks.accept_freeze(generation));
            if crate::freeze::with(|freeze| freeze.is_armed()) {
                interrupt_for_freeze();
            }
        }
        let at = ARGS_OFFSET + NEXT_TIMEOUT_ARGUMENT * ARG_SIZE;
        header()[at..at + ARG_SIZE].copy_from_slice(&next_timeout_after_park().to_le_bytes());
        return 0;
    }
    let mut caught = 0;
    if signals && (checkpoint_requested() || signal_dequeue_has_work(pid, tid, true) != 0) {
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

/// Thread `tid` waits where `pthread_cancel` may end it. One that came before
/// ends the wait at once.
fn cancel_point(pid: u32, tid: u32, generation: u64) {
    if crate::wait_park::note_cancel_point(pid, tid, generation) {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        if let Some(proc) = table.get_mut(pid) {
            // The thread is alive: it just made this call.
            let _ = syscalls::cancel_host_owned_wait_for_live_tid(proc, tid);
        }
    }
}

/// Whether the kernel runs a call of thread `tid` of `pid` now, or runs it
/// `again` after it waited: a replay follows the order of its log
/// (`runtime_core::replication`), and a recording notes the dispatch. The
/// threads of a memory group follow no order.
fn takes_turn(pid: u32, tid: u32, again: bool) -> bool {
    if crate::replication::is_off() {
        return true;
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    !matches!(table.process_memory_group(pid), Ok(None)) || crate::replication::dispatch(pid, tid, again)
}

/// The Worker of `tid` stored the thread's stack: hold its request until the
/// thaw. With no freeze armed, because it ended while the thread unwound, the
/// thread runs on. The freeze keeps the clock reading of the park
/// (`kernel_freeze_restored`).
fn park_frozen(pid: u32, tid: u32) -> ChannelDispatchOutcome {
    let now_ns = match WasmHostIO.host_monotonic_ns() {
        Ok(now_ns) => now_ns,
        Err(error) => return refuse(error),
    };
    if !crate::freeze::with(|freeze| freeze.parked(pid, tid, now_ns)) {
        return ChannelDispatchOutcome::narrow(0);
    }
    let parked = wasm_posix_shared::wait_completion_wire::PARKED_ERRNO;
    ChannelDispatchOutcome {
        channel_result: crate::wait_park::with(|parks| parks.hold_frozen(pid, tid)) as i64,
        channel_errno: parked,
        export_result: -(parked as i32),
    }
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
        let Some(Wait { sources, timeout_ns, until, timed_out }) = wait_of(proc, tid, &call) else { return Ok(None) };
        let left = match until {
            Some(until) => Some(until_realtime(until)?),
            None => timeout_ns.map(|ns| i64::try_from(ns).unwrap_or(i64::MAX)),
        };
        let ends = crate::wait_park::take_wait_until();
        let now = if left.is_some() { crate::wait_park::now_ns_for(&mut WasmHostIO, pid, tid)? } else { 0 };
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
        let call = BlockedCall { call, token, timed_out, over: false, restartable, missed: false, delivered };
        crate::wait_park::with(|parks| {
            if delivered > 0 {
                parks.go_on_next_turn();
            }
            let parked = parks.park(pid, tid, kind, sources, deadline, Resume::Call(call));
            // The log of a replay can name a retry of this call next, before
            // the call waits here.
            if parked.is_ok() && crate::replication::retry_is_next(pid, tid) {
                parks.turn_came(pid, tid);
            }
            parked
        })
        .map(Some)
    })();
    if token > 0 && !matches!(parked, Ok(Some(_))) {
        release_pin(pid, tid, token);
    }
    parked
}

/// Look again whether the epoll that `tid` waits on has something to report.
fn retry_epoll(id: WaiterId, pid: u32, tid: u32, request: crate::wait_epoll::Request) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if table.bind_current_tid(pid, tid).is_err() {
        return;
    }
    let mut goes_on = None;
    let result = match table.current_process_peers_and_locks() {
        Some((proc, mut peers, _)) => {
            let result = request.retry(proc, &mut peers, &mut WasmHostIO, tid);
            if result == Err(Errno::EAGAIN) {
                goes_on = crate::wait_epoll::waits_for(proc, tid);
            }
            result
        }
        None => Err(Errno::EAGAIN),
    };
    table.clear_current_tid_binding();
    let value = match result {
        Err(Errno::EAGAIN) => {
            if let Some((_, sources)) = goes_on {
                crate::wait_park::with(|parks| parks.watch(id, sources));
            }
            return;
        }
        Ok(value) => value,
        Err(error) => -(error as i32),
    };
    crate::wait_park::with(|parks| parks.finish_epoll_waiter(id, value));
}

/// Look at every wait again for which `dirty` or the time `now` says so.
/// Returns whether there was one.
pub(super) fn settle_waits(dirty: &[WakeSource], now: Option<i64>) -> bool {
    let waits = crate::wait_park::with(|parks| parks.take_due(dirty, now, &is_stopped));
    let mut any = false;
    for (id, pid, tid, due) in waits {
        let mut blocked = match due {
            Due::Call(blocked) => blocked,
            Due::Epoll(request) => {
                if takes_turn(pid, tid, true) {
                    any = true;
                    retry_epoll(id, pid, tid, request);
                }
                continue;
            }
        };
        if kernel_set_current_tid(pid, tid) < 0 {
            // The signal sweep retires the wait of a task that is gone.
            any = true;
            crate::wait_park::with(|parks| parks.keep_call(id, blocked));
            continue;
        }
        if !takes_turn(pid, tid, true) {
            // `Parks::turn_came` marks the wait when a replay names its task.
            unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
            crate::wait_park::with(|parks| parks.keep_call(id, blocked));
            continue;
        }
        any = true;
        let outcome = run(pid, &mut blocked.call, blocked.token, blocked.over);
        let blocks = would_block(blocked.call.nr, outcome.channel_errno);
        if blocks && !blocked.over {
            blocked.token = pin_of(pid, tid);
            blocked.delivered = delivered_to(pid, tid);
            // What an epoll among its descriptors watches may have changed.
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            let wait = table.get(pid).filter(|_| asks_what_is_ready(&blocked.call))
                .and_then(|proc| wait_of(proc, tid, &blocked.call));
            crate::wait_park::with(|parks| {
                parks.keep_call(id, blocked);
                if let Some(wait) = wait {
                    parks.watch(id, wait.sources);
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
