//! The requests that programs make through their channels. A host says that one
//! is there, and hears what is left for it to do. The kernel reads the request
//! from the channel, serves it, and answers into the channel.

mod grouped;

pub(super) use grouped::{attach, lost};

use super::*;
use crate::cpu_time::At;
use crate::wait_park::{Answer, Request, RequestState};
use wasm_posix_shared::abi::{channel_request as left, extended_syscalls as ext, host_intercepted as host, serve_call};
use wasm_posix_shared::channel::*;
use wasm_posix_shared::channel_record::{RECORD_HEADER_BYTES, RECORD_INLINE_BUDGET, RECORD_LEN_OFFSET};
use wasm_posix_shared::kernel_scratch_wire as signal_wire;
use wasm_posix_shared::{ChannelStatus, Syscall};

const SIGNAL_BYTES: usize = signal_wire::SIGNAL_DELIVERY_BYTES as usize;
const CANCEL: u32 = REQUEST_FLAG_CANCELLATION_POINT | REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED;

/// Thread `tid` of `pid`, whose program is image `generation` of the process,
/// has a request in its channel at address `channel`. `scratch_ptr` is room for
/// a whole channel. Returns `channel_request` bits, or a negated errno if the
/// kernel has no such thread.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_channel_request(
    scratch_ptr: usize, capacity: u32, pid: u32, tid: u32, channel: u64, generation: u64,
) -> i32 {
    if scratch_ptr == 0 || capacity as usize != MIN_CHANNEL_SIZE {
        return -(Errno::EINVAL as i32);
    }
    request(scratch_ptr, pid, tid, channel, generation).map_or_else(|error| -(error as i32), |left| left as i32)
}

/// The Worker of thread `made` of `pid` runs (`started`), or there is none: then
/// nothing stays of the thread but its slot, which the host gives back
/// (`kernel_give_back_thread_slot`). Thread `tid`, whose `clone` made it, hears
/// of it if it still waits for that. Returns `channel_request` bits for `tid`,
/// or a negated errno.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_clone_done(pid: u32, tid: u32, made: u32, started: u32) -> i32 {
    let done = || {
        let _gkl = GklGuard::acquire();
        if started == 0 {
            let table = unsafe { &mut *PROCESS_TABLE.0.get() };
            match crate::thread_create::launch_failed(table, &mut WasmHostIO, pid, made) {
                // It is gone already, as after an exec.
                Ok(()) | Err(Errno::ESRCH) => {}
                Err(error) => return Err(error),
            }
        }
        let request = grouped::take_clone(pid, tid, made)
            .or_else(|| crate::wait_park::with(|parks| parks.take_clone(pid, tid, made)));
        let Some(request) = request else { return Ok(news()) };
        let (value, errno) = if started == 0 { (-1, Errno::ENOMEM as u32) } else { (made.into(), 0) };
        Ok(finish(pid, tid, request, value, errno, false)? | news())
    };
    done().map_or_else(|error| -(error as i32), |left| left as i32)
}

/// Thread `tid` of `pid` is to leave its program, which is image `generation`
/// of the process, for `reason` (`channel_request`):
/// - `PROCESS_ENDED`: answer the request that it waits with, if there is one;
/// - `IMAGE_REPLACED`: that too, or let it leave when it comes to look;
/// - `HOST_STOPS`: also end its sleep in an in-thread call, and refuse what it
///   asks from now on;
/// - `CHANNEL_CLOSED`: it has left.
///
/// Returns `TOLD` and `LISTEN`. It writes where `pid` has its memory: a host
/// changes that only after the threads of a replaced image have left.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_channel_retire(pid: u32, tid: u32, channel: u64, generation: u64, reason: u32) -> u32 {
    use crate::process_table::ImageRequest;
    if let Some(receipt) = grouped::receipt(pid, tid, generation) {
        if reason == left::HOST_STOPS && !over(pid) {
            // Its group lets a thread go only with its program.
            kernel_mark_process_failed(pid, abi::HostProcessFailure::HostTeardown as u32, 0);
        }
        let told = grouped::retire(receipt, reason);
        return if told { left::TOLD | left::LISTEN } else { 0 };
    }
    if reason == left::CHANNEL_CLOSED {
        return 0;
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let ended = !table.get(pid).is_some_and(is_running) || over(pid);
    if reason == left::HOST_STOPS && !ended {
        crate::wait_park::with(|parks| parks.let_leave(pid));
    }
    let status = read_u32(pid, channel, STATUS_OFFSET).unwrap_or(ChannelStatus::Error as u32);
    if status != ChannelStatus::Pending as u32 {
        return if reason == left::PROCESS_ENDED { 0 } else { leave_unasked(pid, tid, channel, status, reason, ended) };
    }
    let nr = read_u32(pid, channel, SYSCALL_OFFSET).unwrap_or(0);
    if reason == left::HOST_STOPS && !ended && exits(nr) {
        // It leaves by itself, once the host brings the request.
        return left::LISTEN;
    }
    // A thread of the program that runs now can have the same number.
    let replaced = matches!(table.image_request(pid, generation), Ok(ImageRequest::ExecRetired));
    let why = if replaced { left::IMAGE_REPLACED } else if ended { left::PROCESS_ENDED } else { reason };
    if why != left::IMAGE_REPLACED {
        if let Some(proc) = table.get_mut(pid) {
            // What it waits for forgets it. A thread that is gone waits for nothing.
            let _ = syscalls::cancel_host_owned_wait_for_live_tid(proc, tid);
        }
        crate::wait_park::retire_task(pid, tid);
    }
    retire(pid, channel, nr, why);
    left::TOLD | if asks_again(nr) { left::LISTEN } else { 0 }
}

/// Let a thread leave that asks for nothing now.
fn leave_unasked(pid: u32, tid: u32, channel: u64, status: u32, reason: u32, ended: bool) -> u32 {
    let stops = reason == left::HOST_STOPS && status == ChannelStatus::Idle as u32;
    // Asleep in an in-thread call, it makes that call again on its channel.
    let asleep = stops && direct::end_sleep(pid, tid);
    if !asleep || ended {
        // One that computes leaves at its next look at either word: this one,
        // and the poll word after it.
        WasmHostIO.proc_write_bytes(pid as i32, channel + wasm_posix_shared::retirement::WORD_OFFSET as u64, &[0; 16]);
        if stops {
            // SAFETY: a host import without pointers.
            unsafe { host_close_channel(pid as i32, channel) };
            if !asleep && !direct::is_parked(pid, tid) {
                let table = unsafe { &mut *PROCESS_TABLE.0.get() };
                table.program_control().told_while_computing(pid, tid, channel);
            }
        }
    }
    if asleep { left::TOLD } else { 0 }
}

/// Whether a thread that hears that it is to leave may ask once more: libc
/// follows a returning exit_group with exit, and an import can make a call
/// before libc sees the signal. After exit nobody may listen: that would take
/// the first wake of a thread that gets the channel next.
fn asks_again(nr: u32) -> bool {
    nr != Syscall::Exit as u32
}

fn exits(nr: u32) -> bool {
    nr == Syscall::Exit as u32 || nr == ext::SYS_EXIT_GROUP
}

fn is_running(proc: &crate::process::Process) -> bool {
    matches!(proc.state, crate::process::ProcessState::Running | crate::process::ProcessState::Stopped)
}

/// Log the last call of thread `tid`, which ended with `answer` or waits.
fn log(pid: u32, tid: u32, answer: Option<Answer>) {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if !table.get(pid).is_some_and(|proc| crate::syscall_trace::logs_calls_of(proc.pointer_width)) {
        return;
    }
    let call = crate::syscall_trace::last_call(&mut WasmHostIO, pid, tid);
    let line = match answer {
        None => alloc::format!("{call} = (waits in the kernel)"),
        Some(Answer { value, errno: 0, .. }) if !(0..1 << 31).contains(&value) => alloc::format!("{call} = {value:#x}"),
        Some(Answer { value, errno: 0, .. }) => alloc::format!("{call} = {value}"),
        Some(Answer { value, errno, .. }) => match Errno::from_u32(errno) {
            Some(error) => alloc::format!("{call} = {value} ({error:?})"),
            None => alloc::format!("{call} = {value} (errno={errno})"),
        },
    };
    unsafe { host_debug_log(line.as_ptr(), line.len() as u32) };
}

fn request(scratch: usize, pid: u32, tid: u32, channel: u64, generation: u64) -> Result<u32, Errno> {
    use crate::process_table::ImageRequest;
    if let Some(receipt) = grouped::receipt(pid, tid, generation) {
        return grouped::request(scratch, channel, receipt);
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    let header = read_header(pid, channel)?;
    let nr = header_word(&header, SYSCALL_OFFSET);
    // The program may be over, or another may run in its place. Its threads
    // can still ask, and leave with the answer.
    if !table.get(pid).is_some_and(is_running) {
        retire(pid, channel, nr, left::PROCESS_ENDED);
        return Ok(if asks_again(nr) { left::ANSWERED } else { 0 });
    }
    if table.image_request(pid, generation)? == ImageRequest::ExecRetired {
        retire(pid, channel, nr, left::IMAGE_REPLACED);
        return Ok(if asks_again(nr) { left::ANSWERED } else { 0 });
    }
    let leaves = leaves(pid);
    if leaves && !exits(nr) {
        crate::wait_park::retire_task(pid, tid);
        retire(pid, channel, nr, left::HOST_STOPS);
        return Ok(left::ANSWERED);
    }
    // One that is to leave is not continued any more, and may exit all the same.
    let stopped = is_stopped(pid) && !leaves;
    let kept = crate::wait_park::request(pid, tid);
    // The host may look at a channel whose request waits.
    if kept.is_some_and(|kept| kept.state != RequestState::New) || kept.is_some() && stopped {
        return Ok(left::WAITS);
    }
    if stopped {
        crate::wait_park::keep_request(pid, tid, Request { channel, flags: 0, state: RequestState::New, group: None });
        return Ok(left::WAITS | hold_if_stopped(pid, tid));
    }
    let _ = crate::wait_park::take_request(pid, tid);
    let flags = header_word(&header, REQUEST_FLAGS_OFFSET);
    // They count for this request only.
    WasmHostIO.proc_write_bytes(pid as i32, channel + REQUEST_FLAGS_OFFSET as u64, &[0; 4]);
    let request = Request { channel, flags, state: RequestState::Waits, group: None };
    let is_record = flags & REQUEST_FLAG_OPAQUE_RECORD != 0;
    if flags & !REQUEST_FLAGS_KNOWN_MASK != 0
        || flags & CANCEL == REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED
        || is_record && wasm_posix_shared::host_raw_syscalls::is_host_raw_syscall(nr)
    {
        return finish(pid, tid, request, -1, Errno::EINVAL as u32, false).map(|state| state | news());
    }
    act(scratch, pid, tid, request, &header)
}

type Header = [u8; DATA_OFFSET];

fn read_header(pid: u32, channel: u64) -> Result<Header, Errno> {
    let mut header = [0u8; DATA_OFFSET];
    if WasmHostIO.proc_read_bytes(pid as i32, channel, &mut header) != 0 {
        return Err(Errno::EFAULT);
    }
    Ok(header)
}

fn header_word(header: &Header, at: usize) -> u32 {
    u32::from_le_bytes(header[at..at + 4].try_into().unwrap())
}

/// The call waits. Its thread hears of the answer later.
fn keep(pid: u32, tid: u32, request: Request) -> Result<u32, Errno> {
    log(pid, tid, None);
    match request.group {
        Some((receipt, _)) => grouped::waits(receipt),
        None => {
            crate::wait_park::keep_request(pid, tid, request);
            Ok(left::WAITS)
        }
    }
}

/// Do what a running program asks for.
fn act(scratch: usize, pid: u32, tid: u32, request: Request, header: &Header) -> Result<u32, Errno> {
    let nr = header_word(header, SYSCALL_OFFSET);
    let raw: [i64; 6] = core::array::from_fn(|index| {
        let at = ARGS_OFFSET + index * ARG_SIZE;
        i64::from_le_bytes(header[at..at + ARG_SIZE].try_into().unwrap())
    });
    let note = || crate::syscall_trace::note(&mut WasmHostIO, pid, tid, nr, raw);
    if request.flags & REQUEST_FLAG_DEFER_SIGNAL_DELIVERY == 0 {
        note_program_call(pid, tid);
    }
    match nr {
        ext::SYS_CLONE => {
            note();
            clone(scratch, pid, tid, request)
        }
        host::SYS_FORK | host::SYS_VFORK | host::SYS_SPAWN | host::SYS_EXECVE | host::SYS_EXECVEAT => {
            note();
            launch(pid, tid, request, nr, &raw)
        }
        _ if nr == Syscall::Exit as u32 && tid != pid => {
            note();
            {
                let _gkl = GklGuard::acquire();
                kernel_thread_exit_in_table(unsafe { &mut *PROCESS_TABLE.0.get() }, pid, tid, true)?;
            }
            match request.group {
                Some((receipt, _)) => {
                    grouped::retire(receipt, left::PROCESS_ENDED);
                }
                None => publish(pid, request.channel, 0, 0),
            }
            Ok(left::THREAD_ENDED | news())
        }
        _ if nr == Syscall::Exit as u32 || nr == ext::SYS_EXIT_GROUP => {
            note();
            if !over(pid) {
                let bound = kernel_set_current_tid(pid, tid);
                if bound < 0 {
                    return Err(Errno::ESRCH);
                }
                commit_current_task_exit(raw[0] as i32);
            }
            // The end of the program answers all of its threads.
            Ok(news() | left::EVENTS)
        }
        _ => serve(scratch, pid, tid, request, nr, header),
    }
}

/// Make the thread that a `clone` asks for. The host starts it with what is in
/// `scratch` then (`thread_slot_contract`), and the caller hears of it when it
/// runs ([`kernel_clone_done`]).
fn clone(scratch: usize, pid: u32, tid: u32, request: Request) -> Result<u32, Errno> {
    use runtime_core::group_operation::GroupThread;
    use crate::memory_group::StorageReply;
    use wasm_posix_shared::thread_slot_contract::{GROUP_LAUNCH_BYTES, LAUNCH_RECORD_BYTES};
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    // SAFETY: the host lends a whole channel, and nothing else uses it now.
    let room = unsafe { slice::from_raw_parts_mut(scratch as *mut u8, GROUP_LAUNCH_BYTES as usize) };
    let (record, place) = room.split_at_mut(LAUNCH_RECORD_BYTES as usize);
    let made = match request.group {
        None => crate::thread_create::create(table, &mut WasmHostIO, pid, tid, request.channel),
        Some((receipt, _)) => match group_calls::create_thread(table, pid, tid).unwrap_or(Err(Errno::ESRCH)) {
            // The program's other threads have to stand still first.
            Ok(GroupThread::Waits(_)) => return Ok(grouped::waits(receipt)? | left::EVENTS),
            Ok(GroupThread::Made((launch, descriptor))) => {
                StorageReply { descriptor: Some(descriptor), value: 0, wait: None }.encode(place)?;
                Ok(launch)
            }
            Err(error) => Err(error),
        },
    };
    let launch = match made {
        Ok(launch) => launch,
        Err(error) => {
            if error == Errno::EAGAIN {
                tell_of_limit(pid);
            }
            return finish(pid, tid, request, -1, error as u32, false).map(|state| state | news());
        }
    };
    launch.encode(record.try_into().map_err(|_| Errno::EFAULT)?);
    let made = launch.start.tid;
    match request.group {
        Some((receipt, _)) => grouped::cloned(receipt, made, crate::thread_slots::channel_of(launch.slot.address)),
        None => crate::wait_park::keep_request(pid, tid, Request { state: RequestState::Cloning(made), ..request }),
    }
    Ok(left::CLONE)
}

/// Say once why `pid` gets no more threads.
fn tell_of_limit(pid: u32) {
    let Some(proc) = (unsafe { &mut *PROCESS_TABLE.0.get() }).get_mut(pid) else { return };
    if proc.vfork_child || core::mem::replace(&mut proc.thread_slots.limit_told, true) {
        return;
    }
    let line = alloc::format!(
        "[kernel] pid={pid} has as many threads as it may. Rebuild it with --kandelo-thread-slots=N, or raise the \
         host's defaultThreadSlots."
    );
    unsafe { host_debug_log(line.as_ptr(), line.len() as u32) };
}

/// Start a program for the calling thread, or in its place.
fn launch(pid: u32, tid: u32, request: Request, nr: u32, raw: &[i64; 6]) -> Result<u32, Errno> {
    use wasm_posix_shared::fork_contract::{MODE_FORK, MODE_VFORK};
    let word = |index: usize| raw[index] as u64;
    let begun = match nr {
        host::SYS_SPAWN => program_launch::kernel_launch_spawn(pid, tid, word(0), word(1), word(2), word(3), word(4)),
        host::SYS_EXECVE => {
            program_launch::kernel_launch_exec(pid, tid, wasm_posix_shared::flags::AT_FDCWD, word(0), word(1), word(2), 0)
        }
        host::SYS_EXECVEAT => {
            program_launch::kernel_launch_exec(pid, tid, raw[0] as i32, word(1), word(2), word(3), raw[4] as u32)
        }
        _ => {
            let mode = if nr == host::SYS_VFORK { MODE_VFORK } else { MODE_FORK };
            program_launch::kernel_launch_fork(pid, tid, mode, word(0), word(1))
        }
    };
    if begun < 0 {
        return finish(pid, tid, request, -1, -begun as u32, false).map(|state| state | news());
    }
    Ok(keep(pid, tid, request)? | left::PROGRAMS | left::EVENTS)
}

/// Serve a call that needs nothing of the host but its imports.
fn serve(scratch: usize, pid: u32, tid: u32, request: Request, nr: u32, header: &Header) -> Result<u32, Errno> {
    let Request { channel, flags, .. } = request;
    let is_record = flags & REQUEST_FLAG_OPAQUE_RECORD != 0;
    // SAFETY: the host lends the whole channel for this call. `guest_call::serve_call`
    // has it between the two uses here.
    let room = || unsafe { slice::from_raw_parts_mut(scratch as *mut u8, MIN_CHANNEL_SIZE) };
    room()[..DATA_OFFSET].copy_from_slice(header);
    room()[STATUS_OFFSET..STATUS_OFFSET + 4].fill(0);
    let data = channel + DATA_OFFSET as u64;
    let mut length = 0;
    if is_record {
        let head = &mut room()[DATA_OFFSET..DATA_OFFSET + RECORD_HEADER_BYTES];
        if WasmHostIO.proc_read_bytes(pid as i32, data, head) != 0 {
            return Err(Errno::EFAULT);
        }
        // The program says how long it is, and may be wrong.
        let said = u32::from_le_bytes(head[RECORD_LEN_OFFSET..RECORD_LEN_OFFSET + 4].try_into().unwrap()) as usize;
        length = said.clamp(RECORD_HEADER_BYTES, RECORD_INLINE_BUDGET);
        let rest = &mut room()[DATA_OFFSET + RECORD_HEADER_BYTES..DATA_OFFSET + length];
        if WasmHostIO.proc_read_bytes(pid as i32, data + RECORD_HEADER_BYTES as u64, rest) != 0 {
            return Err(Errno::EFAULT);
        }
    }
    // The books of a group say when its threads get a signal.
    let signals = flags & REQUEST_FLAG_DEFER_SIGNAL_DELIVERY == 0 && request.group.is_none();
    let options = serve_call::SETTLE
        | if is_record { serve_call::RECORD } else { 0 }
        | if signals { serve_call::SIGNALS } else { 0 }
        | if flags & CANCEL == CANCEL { serve_call::CANCEL_WAKES } else { 0 };
    let caught = guest_call::serve_call(scratch, MIN_CHANNEL_SIZE as u32, pid, tid, options);
    if caught < 0 {
        return Err(Errno::from_u32(caught.unsigned_abs()).unwrap_or(Errno::EIO));
    }
    if caught >= serve_call::ENDED {
        return Ok(news() | left::EVENTS);
    }
    let long = |at: usize| i64::from_le_bytes(room()[at..at + 8].try_into().unwrap());
    let word = |at: usize| u32::from_le_bytes(room()[at..at + 4].try_into().unwrap());
    let (value, errno) = (long(RETURN_OFFSET), word(ERRNO_OFFSET));
    if errno == wasm_posix_shared::wait_completion_wire::PARKED_ERRNO {
        let next = long(ARGS_OFFSET + serve_call::NEXT_TIMEOUT_ARGUMENT * ARG_SIZE);
        // -1: nothing is timed. -2: some wait is over already. 0: a time is
        // up, which the kernel says only once, and others may follow.
        let then = match next {
            -2 => left::EVENTS,
            0 => left::EVENTS | left::TIMER,
            -1 => 0,
            _ => left::TIMER,
        };
        return Ok(keep(pid, tid, request)? | then);
    }
    // What the call gives the program is there before the answer.
    if is_record {
        WasmHostIO.proc_write_bytes(pid as i32, data, &room()[DATA_OFFSET..DATA_OFFSET + length]);
    }
    if signals {
        let signal = if caught > 0 { &room()[SIG_BASE..SIG_BASE + SIGNAL_BYTES] } else { &[0; SIG_AREA_SIZE][..] };
        WasmHostIO.proc_write_bytes(pid as i32, channel + SIG_BASE as u64, signal);
    }
    let events = events(word(STATUS_OFFSET) & !serve_call::SETTLED);
    let errno = guest_call::answer(errno);
    // A call that did a part of its work is not made again.
    let no_restart = !is_record && value > 0;
    let state = match request.group {
        Some((receipt, token)) => {
            log(pid, tid, Some(Answer { value, errno, signal: false, no_restart }));
            grouped::answer(receipt, token, value, errno, no_restart)?
        }
        None => conclude(pid, tid, request, Answer { value, errno, signal: caught > 0, no_restart }),
    };
    let stat = [Syscall::Stat as u32, Syscall::Lstat as u32, Syscall::Fstatat as u32].contains(&nr);
    let certificate = is_record && signals && caught == 0 && value == 0 && errno == 0 && stat && state == left::ANSWERED;
    Ok(state | events | if certificate { left::STAT } else { 0 })
}

/// Give the thread the answer to a request that `guest_call::serve_call` did not
/// serve, or whose call had to wait, with a caught signal if there is one.
/// `no_restart`: the call is not made again after the signal's handler.
fn finish(pid: u32, tid: u32, request: Request, value: i64, errno: u32, no_restart: bool) -> Result<u32, Errno> {
    let mut caught = 0;
    if request.flags & REQUEST_FLAG_DEFER_SIGNAL_DELIVERY == 0 && request.group.is_none() {
        let mut record = [0u8; SIG_AREA_SIZE];
        if signal_dequeue_has_work(pid, tid, true) != 0 {
            caught = kernel_dequeue_signal(pid, tid, record.as_mut_ptr(), signal_wire::SIGNAL_DELIVERY_BYTES);
            if caught < 0 {
                return Err(Errno::ESRCH);
            }
            if caught > 0 && no_restart {
                guest_call::keep_answer(pid, tid, record.as_mut_ptr());
            }
        }
        if over(pid) {
            return Ok(left::EVENTS);
        }
        WasmHostIO.proc_write_bytes(pid as i32, request.channel + SIG_BASE as u64, &record);
    }
    // The program goes on with all that it shares with others, or not at all.
    let shared = shared_memory::exchange_at_completion(pid).is_ok();
    let (value, errno) = if shared { (value, errno) } else { (-1, Errno::EIO as u32) };
    if let Some((receipt, token)) = request.group {
        if over(pid) {
            return Ok(left::EVENTS);
        }
        log(pid, tid, Some(Answer { value, errno, signal: false, no_restart }));
        return grouped::answer(receipt, token, value, errno, no_restart);
    }
    Ok(conclude(pid, tid, request, Answer { value, errno, signal: caught > 0, no_restart }))
}

/// Publish an answer, or keep it while the process is stopped.
fn conclude(pid: u32, tid: u32, request: Request, answer: Answer) -> u32 {
    if over(pid) {
        return left::EVENTS;
    }
    if is_stopped(pid) {
        crate::wait_park::keep_request(pid, tid, Request { state: RequestState::Answered(answer), ..request });
        return left::WAITS | hold_if_stopped(pid, tid);
    }
    note_thread_at(pid, tid, At::Program);
    log(pid, tid, Some(answer));
    publish(pid, request.channel, answer.value, answer.errno);
    left::ANSWERED
}

/// The wait of thread `tid` ended with `value`, as `flags`
/// (`wait_completion_wire`) say. Give it the answer. Returns whether the host
/// has to hear of it: it listens to no channel whose request waits, and looks
/// for the thread's next request now.
pub(super) fn deliver(pid: u32, tid: u32, value: i32, flags: u32) -> bool {
    use wasm_posix_shared::wait_completion_wire::*;
    // `publish_directly` has answered it.
    if flags & FLAG_PUBLISHED != 0 {
        return true;
    }
    // Small negative numbers are errors. Others can be addresses.
    let errno = if (-4095..0).contains(&value) { value.unsigned_abs() } else { 0 };
    if let Some(receipt) = grouped::current(pid, tid) {
        return grouped::deliver(receipt, value, errno, flags);
    }
    let Some(request) = crate::wait_park::take_request(pid, tid) else { return true };
    if flags & FLAG_CONTINUED != 0 {
        match request.state {
            RequestState::Answered(answer) => {
                // A signal may have come while the process was stopped.
                let kept = Request { flags: request.flags, ..request };
                let left = if answer.signal || request.flags & REQUEST_FLAG_DEFER_SIGNAL_DELIVERY != 0 {
                    Ok(conclude(pid, tid, kept, answer))
                } else {
                    finish(pid, tid, kept, answer.value, answer.errno, answer.no_restart)
                };
                return has_answer(left);
            }
            // Nobody has looked at it yet. The host makes the request again.
            RequestState::New => return true,
            RequestState::Waits | RequestState::Cloning(_) => {
                crate::wait_park::keep_request(pid, tid, request);
                return false;
            }
        }
    }
    has_answer(finish(pid, tid, request, value.into(), errno, flags & FLAG_SUPPRESS_RESTART != 0))
}

/// The program may be over, or stopped once more.
fn has_answer(left: Result<u32, Errno>) -> bool {
    left.is_ok_and(|left| left & left::ANSWERED != 0)
}

/// Tell a thread that it is to leave its program: with the answer to its last
/// call if that was `exit`, and otherwise with a signal that no handler gets.
fn retire(pid: u32, channel: u64, nr: u32, reason: u32) {
    use wasm_posix_shared::group_completion::{RETIRE_EXEC_CODE, RETIRE_EXIT_CODE};
    if reason == left::PROCESS_ENDED && exits(nr) {
        return publish(pid, channel, 0, 0);
    }
    let code = match reason {
        left::PROCESS_ENDED => RETIRE_EXIT_CODE,
        left::IMAGE_REPLACED => RETIRE_EXEC_CODE,
        // The program still runs, and ends with its thread's exit.
        _ => 0,
    };
    for (at, word) in [(SIG_SIGNUM, wasm_posix_shared::signal::SIGKILL), (SIG_HANDLER, 0), (SIG_SI_CODE, code)] {
        WasmHostIO.proc_write_bytes(pid as i32, channel + at as u64, &word.to_le_bytes());
    }
    publish(pid, channel, -1, Errno::EINTR as u32);
}

fn publish(pid: u32, channel: u64, value: i64, errno: u32) {
    // Its memory is gone only with the program, and then nobody waits.
    let _ = unsafe { host_publish_wait_completion(pid as i32, channel, value, errno) };
}

fn read_u32(pid: u32, channel: u64, at: usize) -> Option<u32> {
    let mut word = [0; 4];
    (WasmHostIO.proc_read_bytes(pid as i32, channel + at as u64, &mut word) == 0).then(|| u32::from_le_bytes(word))
}

/// Whether an idle channel was closed (`host_close_channel`) and its thread has
/// not looked at it since: any request would have changed the word.
pub(super) fn is_closed(pid: u32, channel: u64) -> bool {
    read_u32(pid, channel, STATUS_OFFSET) == Some(ChannelStatus::Teardown as u32)
}

/// Whether the host ends `pid`, alone or with the machine, although its program
/// would go on.
fn leaves(pid: u32) -> bool {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.program_control().is_shutting_down() || crate::wait_park::with(|parks| parks.leaves(pid))
}

/// Whether a signal or a call has ended `pid`.
fn over(pid: u32) -> bool {
    kernel_get_process_exit_signal(pid) != -1
}

/// What an entry led to for others.
fn news() -> u32 {
    events(settle(0))
}

fn events(settled: u32) -> u32 {
    if settled & !wasm_posix_shared::settled::NOT_SHARED != 0 { left::EVENTS } else { 0 }
}
