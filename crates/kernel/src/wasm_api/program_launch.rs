//! What a launch (`runtime_core::program_control`) does in the kernel, and the
//! calls that begin one.

use super::*;
use crate::exchange::activation;
use crate::process::ProcessState;
use crate::process_table::SYNTHETIC_INIT_PID;
use crate::program_control::{Backend, Found, LaunchKernel, Order, Place, ProgramControl};
use alloc::collections::BTreeMap;
use core::cell::UnsafeCell;
use runtime_core::memgroup::{Backend as GroupBackend, LaunchTarget};

/// What a program was asked for with. Its order names it.
enum Asked {
    Spawn {
        path: crate::IoBuffer<u8>,
        request: crate::spawn::ParsedBlob,
        /// Where the caller wants the pid, or 0.
        pid_out: u64,
    },
    /// By `execve` or `execveat`, for the caller's own process.
    Exec { request: u32 },
    /// By the embedder, for a process that it made. What becomes of that is
    /// for the host to say, which can still read the request.
    First { request: u32 },
    /// The exchange agent, which has its process and its request already.
    /// Nobody waits for it.
    Agent { pid: u32, request: u32 },
}

struct AskedFor(UnsafeCell<BTreeMap<u64, Asked>>);
// SAFETY: only the exports below reach it, and the host serializes them.
unsafe impl Sync for AskedFor {}
static ASKED: AskedFor = AskedFor(UnsafeCell::new(BTreeMap::new()));

/// Run `operation` on the machine's program control. It is out of the process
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
    fn spawn(&self, order: &Order, path: &[u8], request: &crate::spawn::ParsedBlob) -> Result<(u32, u32), Errno> {
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let mut host = WasmHostIO;
        let (caller, locks) = table.process_and_advisory_locks(order.caller_pid).ok_or(Errno::ESRCH)?;
        if !caller.is_live_explicit_tid(order.caller_tid) {
            return Err(Errno::ESRCH);
        }
        crate::exec_target::probe_spawn_target(caller, locks, &mut host, path)?;
        let argv: Vec<&[u8]> = request.argv.iter().map(|entry| entry.as_slice()).collect();
        let envp: Vec<&[u8]> = request.envp.iter().map(|entry| entry.as_slice()).collect();
        let (pid, tid) = (order.caller_pid, order.caller_tid);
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

/// Remove a process that its launch made. A reap can have been first.
fn take_back(pid: u32) {
    let removed = remove_process_and_cleanup(pid);
    if removed != 0 && removed != -(Errno::ESRCH as i32) {
        panic!("process {pid} could not be taken back: {removed}");
    }
}

impl LaunchKernel for Launches {
    fn open(&mut self, order: &Order) -> Result<(u32, u32), Errno> {
        // A program is read from its file as mappings last published it; see
        // `fence_channel_storage`.
        fence_all_mapped_files()?;
        match self.asked().get(&order.id) {
            Some(Asked::Spawn { path, request, .. }) => self.spawn(order, path, request),
            Some(Asked::Exec { request } | Asked::First { request }) => Ok((order.caller_pid, *request)),
            Some(Asked::Agent { pid, request }) => Ok((*pid, *request)),
            None => Err(Errno::ESRCH),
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
            _ => match table.exec_target_backend(order.pid, target)? {
                GroupBackend::Ordinary => Backend::Own,
                GroupBackend::Grouped(group) => Backend::Group(group.as_raw()),
            },
        };
        Ok(Found { target, backend })
    }

    fn ended(&mut self, pid: u32) -> bool {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        !matches!(table.get(pid).map(|proc| proc.state), Some(ProcessState::Running | ProcessState::Stopped))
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
                let request = LifecycleRequest::Exec { pid, tid: order.caller_tid, target };
                lifecycle::run(table, &mut WasmHostIO, request)?;
            }
            Place::Empty => table.commit_initial_target(&mut WasmHostIO, pid, target)?,
        }
        Ok(table.get(pid).is_some_and(|proc| proc.secure_exec))
    }

    fn answer(&mut self, order: &Order, result: Result<(), Errno>, runs: bool) -> bool {
        let Some(asked) = self.asked().remove(&order.id) else { return false };
        let waits = crate::wait_park::with(|parks| parks.launch_waiter(order.id)).is_some();
        let result = result.and_then(|()| match asked {
            Asked::Spawn { .. } if !waits => Err(Errno::ECHILD),
            Asked::Spawn { pid_out, .. } => self.publish(order, pid_out),
            Asked::Agent { .. } => self.publish(order, 0),
            Asked::Exec { .. } | Asked::First { .. } => Ok(()),
        });
        if let Err(error) = result {
            match asked {
                Asked::Exec { request } => {
                    // Its files go with it. The process may be gone already.
                    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
                    let _ = table.end_exec_request(&mut WasmHostIO, order.pid, request);
                }
                Asked::First { .. } => {}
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
            let value = result.map_or_else(|error| -(error as i32), |()| 0);
            crate::wait_park::with(|parks| parks.finish_launch(order.id, value));
        }
        runs || result.is_ok()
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

/// Handle SYS_SPAWN for `caller_tid` of `pid`: read the path and the request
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
        let length = |length| usize::try_from(length).unwrap_or(usize::MAX);
        let (path, request) = crate::spawn::read_request(
            &mut WasmHostIO, pid, caller.pointer_width, path, length(path_len), blob, length(blob_len),
        )?;
        begin(Place::Child, pid, caller_tid, Asked::Spawn { path, request, pid_out })
    })();
    wait_or_errno(begun)
}

/// Handle SYS_EXECVE and SYS_EXECVEAT for `caller_tid` of `pid`: read and
/// check what they ask for (`exec_request`), and launch it in the place of the
/// caller's program. `path`, `argv` and `envp` are addresses in the caller's
/// memory; `execve` passes `AT_FDCWD` and no flags.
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
        let arguments = crate::exec_request::ExecArguments { dirfd, path, argv, envp, flags };
        let request = crate::exec_request::ExecRequest::read(proc, &mut WasmHostIO, caller_tid, arguments)?;
        let request = proc.exec_requests.insert(request);
        begin(Place::Caller, pid, caller_tid, Asked::Exec { request })
    })();
    wait_or_errno(begun)
}

/// Launch the first program of process `pid`, which the host made. It gets the
/// arguments and environment the process has. Returns its exec request, or a
/// negated errno if no launch began. The host then makes a program report; the
/// launch ends with `START` or `DROP`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_launch_first(pid: u32, path_ptr: usize, path_len: usize) -> i32 {
    let begun: Result<u32, Errno> = (|| {
        let path = checked_exec_path(path_ptr, path_len)?;
        let table = unsafe { &mut *PROCESS_TABLE.0.get() };
        let proc = table.get_mut(pid).ok_or(Errno::ESRCH)?;
        let owner = crate::exec_request::process_owner(proc, pid);
        let request = crate::exec_request::ExecRequest::first_program(proc, owner, path)?;
        Ok(proc.exec_requests.insert(request))
    })();
    let request = match begun {
        Ok(request) => request,
        Err(error) => return -(error as i32),
    };
    with_program_control(|control, launches| {
        control.launch(launches, Place::Empty, pid, pid, |id| launches_ask(id, Asked::First { request }));
    });
    request as i32
}

/// Park the caller and launch what it `asked` for. Returns the generation of
/// its wait.
fn begin(place: Place, pid: u32, tid: u32, asked: Asked) -> Result<u64, Errno> {
    let mut parked = Err(Errno::EIO);
    with_program_control(|control, launches| {
        control.launch(launches, place, pid, tid, |id| {
            parked = crate::wait_park::with(|parks| {
                parks.park(
                    pid,
                    tid,
                    crate::wait_queue::WaitKind::Launch,
                    alloc::vec![crate::wait_queue::WakeSource::Launch(id)],
                    None,
                    crate::wait_park::Resume::Launch(id),
                )
            });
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
