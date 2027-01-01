//! What a launch (`runtime_core::program_control`) does in the kernel, and the
//! calls that begin one.

use super::*;
use crate::exchange::activation;
use crate::process::ProcessState;
use crate::process_table::SYNTHETIC_INIT_PID;
use crate::program_control::{Backend, Found, LaunchKernel, NotOpen, Order, Place, ProgramControl};
use alloc::collections::BTreeMap;
use core::cell::UnsafeCell;
use runtime_core::fork_start::{self, ForkLaunch};
use wasm_posix_shared::fork_contract::Mode;
use wasm_posix_shared::process_memory::{FORK_SAVE_BUFFER_SIZE, WASM_PAGE_SIZE};
use runtime_core::memgroup::{Backend as GroupBackend, LaunchTarget};

/// What a program was asked for with. Its order names it.
enum Asked {
    Spawn {
        path: crate::IoBuffer<u8>,
        request: crate::spawn::ParsedBlob,
        /// Where the caller wants the pid, or 0.
        pid_out: u64,
        /// See `probe_spawn_target`.
        opened: u8,
    },
    /// By `execve` or `execveat`, for the caller's own process.
    Exec { request: u32 },
    /// By the owner of the computer, whose request `id` ends with it
    /// (`runtime_core::owner_program`).
    Owner { id: u32, request: u32 },
    /// The exchange agent, which has its process and its request already.
    /// Nobody waits for it.
    Agent { pid: u32, request: u32 },
    /// By `fork` or `vfork`, which keep room for a `vfork` child's own work
    /// (`fork_launch_contract`).
    Fork { mode: Mode, room: [u32; 2], launch: Option<ForkLaunch> },
}

struct AskedFor(UnsafeCell<BTreeMap<u64, Asked>>);
// SAFETY: only the exports below reach it, and the host serializes them.
unsafe impl Sync for AskedFor {}
static ASKED: AskedFor = AskedFor(UnsafeCell::new(BTreeMap::new()));

/// Run `operation` on the computer's program control. It is out of the process
/// table meanwhile, because a launch uses all of the table.
fn with_program_control<R>(operation: impl FnOnce(&mut ProgramControl, &mut Launches) -> R) -> R {
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let mut control = core::mem::take(table.program_control());
    let result = operation(&mut control, &mut Launches);
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    *table.program_control() = control;
    result
}

struct Launches;

impl Launches {
    fn asked(&self) -> &'static mut BTreeMap<u64, Asked> {
        // SAFETY: see `AskedFor`. No reference is kept across another call.
        unsafe { &mut *ASKED.0.get() }
    }

    /// Make the child of a `posix_spawn`, with its attributes and file actions
    /// applied exactly once.
    fn spawn(
        &self,
        order: &Order,
        path: &[u8],
        request: &crate::spawn::ParsedBlob,
        opened: &mut u8,
    ) -> Result<(u32, u32), NotOpen> {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let mut host = WasmHostIO;
        let (caller, locks) = table.process_and_advisory_locks(order.caller_pid).ok_or(Errno::ESRCH)?;
        if !caller.is_live_explicit_tid(order.caller_tid) {
            return Err(NotOpen::Refused(Errno::ESRCH));
        }
        crate::exec_target::probe_spawn_target(caller, locks, &mut host, path, opened)?;
        let argv: Vec<&[u8]> = request.argv.iter().map(|entry| entry.as_slice()).collect();
        let envp: Vec<&[u8]> = request.envp.iter().map(|entry| entry.as_slice()).collect();
        let (pid, tid) = (order.caller_pid, order.caller_tid);
        if !table.has_room_for_task() {
            return Err(NotOpen::Refused(Errno::EAGAIN));
        }
        let child =
            table.spawn_child_for_caller(pid, tid, &argv, &envp, &request.file_actions, &request.attrs, &mut host)?;
        // The child's own state decides what its path names: its file actions
        // may have changed the working directory, and its attributes the
        // credentials.
        let program = table.request_spawn_program(pid, child, path);
        if program.is_err() {
            take_back(child);
        }
        Ok((child, program?))
    }

    /// Tell the caller of `posix_spawn` about its child, and then the child's
    /// parent. A caller that cannot be told gets no child.
    fn publish(&self, order: &Order, pid_out: u64) -> Result<(), Errno> {
        if pid_out != 0 {
            let pid = order.pid.to_le_bytes();
            crate::guest_ptr::write_guest_bytes(&mut WasmHostIO, order.caller_pid as i32, pid_out, &pid)?;
        }
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        table.publish_spawn_child(order.caller_pid, order.pid).map(drop)
    }
}

/// Make the child of a `fork` or `vfork`.
fn fork(order: &Order, mode: Mode, launch: &mut Option<ForkLaunch>) -> Result<(u32, u32), Errno> {
    // What the caller wrote to a shared mapping is in its own memory yet, and
    // the child has to see it.
    shared_memory::publish_all(order.caller_pid)?;
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let made = fork_start::start(table, &mut WasmHostIO, order.caller_pid, order.caller_tid, mode)?;
    if let Err(error) = fork_start::reserve(table, &made) {
        take_back(made.child);
        lent_slot_is_back(order, &made);
        return Err(error);
    }
    *launch = Some(made);
    Ok((made.child, 0))
}

fn lent_slot_is_back(order: &Order, launch: &ForkLaunch) {
    if let Some(slot) = launch.slot {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        fork_start::returned(table, order.caller_pid, slot, Some(launch.child));
    }
}

/// Remove a process that its launch made. A reap can have been first.
pub(super) fn take_back(pid: u32) {
    let removed = remove_process_and_cleanup(pid);
    if removed != 0 && removed != -(Errno::ESRCH as i32) {
        panic!("process {pid} could not be taken back: {removed}");
    }
}

impl LaunchKernel for Launches {
    fn open(&mut self, order: &Order) -> Result<(u32, u32), NotOpen> {
        if let Some(Asked::Fork { mode, launch, .. }) = self.asked().get_mut(&order.id) {
            return match launch {
                // Its memory group made it.
                Some(launch) => Ok((launch.child, 0)),
                None => fork(order, *mode, launch).map_err(NotOpen::Refused),
            };
        }
        // A program is read from its file as mappings last published it; see
        // `fence_channel_storage`.
        fence_all_mapped_files()?;
        match self.asked().get_mut(&order.id) {
            Some(Asked::Spawn { path, request, opened, .. }) => self.spawn(order, path, request, opened),
            Some(Asked::Exec { request } | Asked::Owner { request, .. }) => Ok((order.caller_pid, *request)),
            Some(Asked::Agent { pid, request }) => Ok((*pid, *request)),
            Some(Asked::Fork { .. }) | None => Err(NotOpen::Refused(Errno::ESRCH)),
        }
    }

    fn find(&mut self, order: &Order, image_tried: bool) -> Result<Found, Errno> {
        fence_all_mapped_files()?;
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let abi = wasm_posix_shared::ABI_VERSION;
        let target = table.resolve_exec_request(&mut WasmHostIO, order.pid, order.request, abi)?;
        let backend = match table.launch_memory_group(order.pid)? {
            LaunchTarget::None => Backend::Own,
            _ if !image_tried => Backend::Unknown,
            _ => match table.exec_target_backend(order.pid, target).inspect_err(|error| {
                if *error == Errno::ENOEXEC {
                    let why = "it has no build for a memory group; its package must declare a shared_memory_from output";
                    table.explain_refusal(order.pid, order.request, why);
                }
            })? {
                GroupBackend::Ordinary => Backend::Own,
                GroupBackend::Grouped(group) => Backend::Group(group.as_raw()),
            },
        };
        // Its caller waits for the memory that this child runs on.
        if matches!(backend, Backend::Group(_)) && table.get(order.pid).is_some_and(|proc| proc.vfork_child) {
            return Err(Errno::EOPNOTSUPP);
        }
        Ok(Found { target, backend })
    }

    fn ended(&mut self, pid: u32) -> bool {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        !matches!(table.get(pid).map(|proc| proc.state), Some(ProcessState::Running | ProcessState::Stopped))
    }

    fn reap(&mut self, pid: u32) {
        // The guest parent of any other waits for it, or init has reaped it.
        if (unsafe { &*PROCESS_TABLE.0.get() }).is_exited_child_of(0, pid) {
            let _ = reap_process_and_cleanup(pid);
        }
    }

    fn in_group(&mut self, pid: u32) -> bool {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        table.memory_groups().has_image_of(pid)
    }

    fn is_channel_closed(&mut self, pid: u32, channel: u64) -> bool {
        super::channel_request::is_closed(pid, channel)
    }

    fn commit(&mut self, order: &Order, target: u32) -> Result<bool, Errno> {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let (pid, caller) = (order.pid, order.caller_pid);
        match order.place {
            Place::Child => {
                let request = LifecycleRequest::SpawnExec { parent: caller, child: pid, target };
                lifecycle::run(table, &mut WasmHostIO, request)?;
            }
            Place::Caller => {
                // Last, because the other threads of the old program run on.
                shared_memory::publish_all(pid).map_err(|_| Errno::EIO)?;
                let request = LifecycleRequest::Exec { pid, tid: order.caller_tid, target };
                lifecycle::run(table, &mut WasmHostIO, request)?;
                shared_memory::forget_replaced(pid);
            }
            Place::Empty => table.commit_initial_target(&mut WasmHostIO, pid, target)?,
            Place::Fork | Place::Vfork => return Err(Errno::EINVAL),
        }
        Ok(table.get(pid).is_some_and(|proc| proc.secure_exec))
    }

    fn answer(&mut self, order: &Order, result: Result<(), Errno>, runs: bool) -> bool {
        let Some(asked) = self.asked().remove(&order.id) else { return false };
        if let Asked::Fork { launch: Some(launch), .. } = &asked {
            lent_slot_is_back(order, launch);
        }
        let waits = crate::wait_park::with(|parks| parks.launch_waiter(order.id)).is_some();
        let result = result.and_then(|()| match asked {
            Asked::Spawn { .. } if !waits => Err(Errno::ECHILD),
            Asked::Spawn { pid_out, .. } => self.publish(order, pid_out),
            Asked::Agent { .. } => self.publish(order, 0),
            Asked::Owner { id, .. } => {
                crate::owner_program::with(|programs| programs.runs(id));
                Ok(())
            }
            Asked::Exec { .. } | Asked::Fork { .. } => Ok(()),
        });
        if let Err(error) = result {
            match asked {
                Asked::Exec { request } => {
                    // Its files go with it. The process may be gone already.
                    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
                    let _ = table.end_exec_request(&mut WasmHostIO, order.pid, request);
                }
                Asked::Owner { id, request } => {
                    let table = unsafe { &*PROCESS_TABLE.0.get() };
                    let refused = table.get(order.pid).and_then(|proc| proc.exec_requests.get(request).ok());
                    let reason = refused.map(|request| request.refusal().into()).unwrap_or_default();
                    super::run_program::refuse(id, order.pid, error, reason);
                }
                _ if runs => {
                    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
                    // Whoever its parent is now can wait for it.
                    if let Some(parent) = table.get(order.pid).map(|child| child.ppid) {
                        let _ = table.publish_spawn_child(parent, order.pid);
                    }
                }
                _ if order.pid != 0 => take_back(order.pid),
                _ => {}
            }
            if let Asked::Agent { pid, .. } = asked {
                activation::on_launch_failed(pid, error as u32);
            }
        }
        // Last, because the caller may run from here on.
        if waits {
            let made = if matches!(asked, Asked::Fork { .. }) { order.pid as i32 } else { 0 };
            let value = result.map_or_else(|error| -(error as i32), |()| made);
            crate::wait_park::with(|parks| parks.finish_launch(order.id, value));
        }
        runs || result.is_ok()
    }

    fn contain(&mut self, order: &Order) -> u32 {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        let lent = match self.asked().remove(&order.id) {
            Some(Asked::Fork { launch: Some(ForkLaunch { slot: Some(slot), .. }), .. }) => slot.id,
            _ => return 0,
        };
        // An exec by another thread gave the caller's process a memory of its
        // own, which has other slots.
        let runs_there = table.get(order.caller_pid).is_some_and(|proc| proc.thread_slots.place(lent).is_some());
        if runs_there { order.caller_pid } else { 0 }
    }
}

/// Take in what the host saw of its programs and answer with what it does
/// now (`wasm_posix_shared::program_control`, `runtime_core::program_control`).
///
/// Both extents hold whole records. Returns the bytes written to `out_ptr`,
/// or a negative errno, in which case nothing was learned. When the result
/// fills the extent, an empty report (`facts_len` 0) returns the rest.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_program_report(
    facts_ptr: *const u8,
    facts_len: u32,
    out_ptr: *mut u8,
    out_len: u32,
) -> i32 {
    if facts_ptr.is_null() || out_ptr.is_null() {
        return -(Errno::EFAULT as i32);
    }
    // The records are decoded before anything is written, but the two slices
    // exist at once, so the extents must not overlap.
    let (facts, out) = unsafe {
        (
            core::slice::from_raw_parts(facts_ptr, facts_len as usize),
            core::slice::from_raw_parts_mut(out_ptr, out_len as usize),
        )
    };
    match with_program_control(|control, launches| control.report_wire(launches, facts, out)) {
        Ok(written) => written as i32,
        Err(error) => -(error as i32),
    }
}

/// Handle SYS_SPAWN for `caller_tid` of `pid`, whose arguments come as the
/// caller passed them: read the path and the request
/// from the caller's memory, and launch what they ask for. The pid goes to
/// `pid_out` (or nowhere if that is 0) once the program is committed.
///
/// Returns the generation of the caller's wait, which the launch ends with 0
/// or a negated errno, or a negated errno if no launch began. The host then
/// makes a program report for what it has to do.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_launch_spawn(
    pid: u32,
    caller_tid: u32,
    path: u64,
    path_len: u64,
    blob: u64,
    blob_len: u64,
    pid_out: u64,
) -> i64 {
    let begun = (|| {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let caller = table.get(pid).ok_or(Errno::ESRCH)?;
        if !caller.is_live_explicit_tid(caller_tid) {
            return Err(Errno::ESRCH);
        }
        let width = caller.pointer_width;
        let address = |raw: u64| crate::guest_request::address(raw as i64, width);
        let length = |raw: u64| crate::guest_request::length(raw as i64, width);
        let pid_out = address(pid_out)?;
        let (path, request) = crate::spawn::read_request(
            &mut WasmHostIO, pid, width, address(path)?, length(path_len)?, address(blob)?, length(blob_len)?,
        )?;
        begin(Place::Child, pid, caller_tid, Asked::Spawn { path, request, pid_out, opened: 0 })
    })();
    if begun.is_ok() {
        note_thread_at(pid, caller_tid, |_| crate::cpu_time::At::Waiting);
    }
    wait_or_errno(begun)
}

/// Handle SYS_EXECVE and SYS_EXECVEAT for `caller_tid` of `pid`: read and
/// check what they ask for (`exec_request`), and launch it in the place of the
/// caller's program. `path`, `argv` and `envp` are the addresses as the caller
/// passed them; `execve` passes `AT_FDCWD` and no flags.
///
/// Returns as `kernel_launch_spawn` does. The wait of a caller whose program
/// is replaced ends with that program.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_launch_exec(
    pid: u32,
    caller_tid: u32,
    dirfd: i32,
    path: u64,
    argv: u64,
    envp: u64,
    flags: u32,
) -> i64 {
    let begun = (|| {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let proc = table.get_mut(pid).ok_or(Errno::ESRCH)?;
        if !proc.is_live_explicit_tid(caller_tid) {
            return Err(Errno::ESRCH);
        }
        let address = |raw: u64| crate::guest_request::address(raw as i64, proc.pointer_width);
        let (path, argv, envp) = (address(path)?, address(argv)?, address(envp)?);
        let arguments = crate::exec_request::ExecArguments { dirfd, path, argv, envp, flags };
        let request = crate::exec_request::ExecRequest::read(proc, &mut WasmHostIO, caller_tid, arguments)?;
        let request = proc.exec_requests.insert(request);
        begin(Place::Caller, pid, caller_tid, Asked::Exec { request })
    })();
    if begun.is_ok() {
        note_thread_at(pid, caller_tid, |_| crate::cpu_time::At::Waiting);
    }
    wait_or_errno(begun)
}

/// Handle SYS_FORK and SYS_VFORK for `caller_tid` of `pid`, which has saved its
/// stack (`docs/fork-instrumentation.md`). `mode` is one of `fork_contract`. A
/// `vfork` child builds that stack again in a slot of its parent's memory and
/// needs `prefix_bytes` for its frame prefixes and `scratch_bytes` there.
///
/// Returns as `kernel_launch_spawn` does; the wait ends with the child's pid.
/// `vfork` ends once the child has execed or ended.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_launch_fork(
    pid: u32, caller_tid: u32, mode: u32, prefix_bytes: u64, scratch_bytes: u64,
) -> i64 {
    let begun = (|| {
        let mode = Mode::from_u32(mode).ok_or(Errno::EINVAL)?;
        if let Some(begun) = if mode == Mode::Fork { group_calls::fork(pid, caller_tid) } else { None } {
            return begun;
        }
        let (place, room) = match mode {
            Mode::Fork => (Place::Fork, [0, 0]),
            Mode::Vfork => {
                let within = |bytes: u64, most: u32| u32::try_from(bytes).ok().filter(|&bytes| bytes <= most);
                let prefix = within(prefix_bytes, FORK_SAVE_BUFFER_SIZE).filter(|&bytes| bytes != 0);
                let scratch = within(scratch_bytes, WASM_PAGE_SIZE);
                (Place::Vfork, [prefix.ok_or(Errno::EAGAIN)?, scratch.ok_or(Errno::EAGAIN)?])
            }
        };
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        if !table.get(pid).ok_or(Errno::ESRCH)?.is_live_explicit_tid(caller_tid) {
            return Err(Errno::ESRCH);
        }
        begin(place, pid, caller_tid, Asked::Fork { mode, room, launch: None })
    })();
    if begun.is_ok() {
        note_thread_at(pid, caller_tid, |_| crate::cpu_time::At::Waiting);
    }
    wait_or_errno(begun)
}

/// Launch the child that the memory group of `caller` made for its `fork`,
/// which is operation `token` (`runtime_core::group_operation`). Its wait goes
/// on as that of the launch.
pub(super) fn launch_group_fork(
    caller: wasm_posix_shared::memory_group::ReceiptRecord, token: u64, launch: ForkLaunch,
) -> Result<(), Errno> {
    let asked = Asked::Fork { mode: Mode::Fork, room: [0, 0], launch: Some(launch) };
    begin_with(Place::Fork, caller.pid, caller.tid, asked, |id| {
        crate::wait_park::with(|parks| parks.turn_into_launch(caller.group, token, id))
    })
}

/// Write what the host needs for the `FORK` of `program` to `out`
/// (`fork_launch_contract`). `-ESRCH` when that launch is over.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_launch(program: u64, out_ptr: *mut u8, out_len: u32) -> i32 {
    const BYTES: usize = wasm_posix_shared::fork_launch_contract::RECORD_BYTES as usize;
    if out_ptr.is_null() || (out_len as usize) < BYTES {
        return -(Errno::EFAULT as i32);
    }
    let Some(Asked::Fork { room, launch: Some(launch), .. }) = Launches.asked().get(&program) else {
        return -(Errno::ESRCH as i32);
    };
    let (function, argument) = launch.root.map_or((0, 0), |root| (root.function, root.argument));
    let (address, length) = launch.slot.map_or((0, 0), |slot| (slot.address, slot.length));
    let fields: [u64; BYTES / 8] = [
        launch.continuation, launch.root.is_some().into(), function.into(), argument.into(),
        address as u64, length as u64, room[0].into(), room[1].into(),
    ];
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, BYTES) };
    for (field, bytes) in fields.iter().zip(out.chunks_exact_mut(8)) {
        bytes.copy_from_slice(&field.to_le_bytes());
    }
    0
}

/// Give process `pid` the memory of the program it runs next, before anything
/// of that runs. The program's main thread has its channel at `channel`. The
/// memory is `place` in the process's memory group (the serial number of its
/// receipt), or its own if that is 0. A forked child, which `parent` is for (0
/// for others), then shares with it what the parent shares.
///
/// Returns `RUNS`, `ENDED` or `REAPED` of `program_start_contract` with a record
/// in `out`, or a negated errno; then the process has no other memory than before.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_program_take_memory(
    pid: u32, channel: u64, place: u64, parent: u32, out_ptr: *mut u8, out_len: u32,
) -> i32 {
    use runtime_core::program_start::{Taken, take_memory};
    use wasm_posix_shared::program_start_contract as contract;
    if out_ptr.is_null() || out_len < contract::RECORD_BYTES {
        return -(Errno::EFAULT as i32);
    }
    let _gkl = GklGuard::acquire();
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    let (answer, generation, secure, status) = match take_memory(table, pid, channel, place) {
        Ok(Taken::Runs(image)) => (contract::RUNS, image.generation, u32::from(image.secure), 0),
        Ok(Taken::Ended(status)) => (contract::ENDED, 0, 0, status),
        Ok(Taken::Reaped) => (contract::REAPED, 0, 0, 0),
        Err(error) => return -(error as i32),
    };
    // The kernel answers in the channels of a group by the group's own books.
    if answer == contract::RUNS && place != 0 {
        if let Err(error) = channel_request::attach(pid, pid, channel) {
            return -(error as i32);
        }
    }
    // A memory group has copied what the parent maps with its pages.
    if answer == contract::RUNS && parent != 0 && place == 0 {
        let shared = shared_memory::inherit(parent, pid);
        if shared < 0 {
            return shared;
        }
    }
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, contract::RECORD_BYTES as usize) };
    out[..8].copy_from_slice(&generation.to_le_bytes());
    out[8..12].copy_from_slice(&secure.to_le_bytes());
    out[12..].copy_from_slice(&status.to_le_bytes());
    answer
}

/// Launch `request` in process `pid`, which has no program yet, for request
/// `id` of the computer's owner.
pub(super) fn launch_for_owner(id: u32, pid: u32, request: u32) {
    with_program_control(|control, launches| {
        control.launch(launches, Place::Empty, pid, pid, |order| launches_ask(order, Asked::Owner { id, request }));
    });
    crate::wait_park::with(|parks| parks.tell_of_launch());
}

/// Park the caller and launch what it `asked` for. Returns the generation of
/// its wait.
fn begin(place: Place, pid: u32, tid: u32, asked: Asked) -> Result<u64, Errno> {
    begin_with(place, pid, tid, asked, |id| {
        crate::wait_park::with(|parks| {
            parks.park(
                pid,
                tid,
                crate::wait_queue::WaitKind::Launch,
                alloc::vec![crate::wait_queue::WakeSource::Launch(id)],
                None,
                crate::wait_park::Resume::Launch(id),
            )
        })
    })
}

/// Launch what `tid` of `pid` `asked` for. `park` lets it wait for the launch
/// with the number it is given.
fn begin_with<T>(
    place: Place, pid: u32, tid: u32, asked: Asked, park: impl FnOnce(u64) -> Result<T, Errno>,
) -> Result<T, Errno> {
    let mut parked = Err(Errno::EIO);
    with_program_control(|control, launches| {
        control.launch(launches, place, pid, tid, |id| {
            parked = park(id);
            // Without this the launch ends before it does anything.
            if parked.is_ok() {
                launches_ask(id, asked);
            }
        });
    });
    parked
}

fn wait_or_errno(begun: Result<u64, Errno>) -> i64 {
    begun.map_or_else(|error| -(error as i64), |generation| generation as i64)
}

fn launches_ask(id: u64, asked: Asked) {
    Launches.asked().insert(id, asked);
}

/// Launch the exchange agent, whose process and request exist.
pub(super) fn launch_exchange_agent(pid: u32, request: u32) {
    with_program_control(|control, launches| {
        control.launch(launches, Place::Child, SYNTHETIC_INIT_PID, 0, |id| launches_ask(id, Asked::Agent { pid, request }));
    });
}
