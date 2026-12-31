//! Process table for the kernel.
//!
//! A single kernel instance manages all processes. The `ProcessTable` maps
//! PIDs to `Process` structs, allowing the kernel to service syscalls for
//! any process based on the PID passed via `kernel_handle_channel`.
//!
//! Operations:
//! - `create_process` — create a new empty process
//! - `fork_process_for_caller` — clone a parent after exact-task validation
//! - `remove_process` — remove a process from the table
//! - `bind_current_tid` — validate the exact task being serviced

extern crate alloc;

use crate::prepared_map::{PreparedMap, PreparedMapSlot};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::AtomicI32;

use wasm_posix_shared::Errno;
use wasm_posix_shared::flags::O_ACCMODE;

use crate::credentials::Credentials;
use crate::lock::AdvisoryLockManager;
use crate::ofd::FileType;
#[cfg(test)]
use crate::process::ThreadInfo;
use crate::process::{ChildWaitEvent, Process, ProcessState, StdioConfig};
use crate::socket::SocketState;

const INITIAL_FORK_STATE_BUFFER_LEN: usize = 64 * 1024;
const MAX_FORK_STATE_BUFFER_LEN: usize = 4 * 1024 * 1024;
pub const SYNTHETIC_INIT_PID: u32 = 1;
const FIRST_TASK_ID: u32 = 100;
const MAX_TASK_ID: u32 = i32::MAX as u32;

/// A fresh machine-wide task identity minted by [`ProcessTable`].
///
/// The private field and absence of `Copy`/`Clone` make this a linear safe-Rust
/// capability: production process/thread constructors must consume it, while
/// code outside this module cannot manufacture or duplicate one.
pub struct AllocatedTaskId(u32);

impl AllocatedTaskId {
    pub fn as_raw(&self) -> u32 {
        self.0
    }

    pub fn into_raw(self) -> u32 {
        self.0
    }
}

/// Owning pid of `/dev/fb0`, or `-1` if no process holds it.
///
/// `/dev/fb0` is single-open; the second `open` while another process
/// holds the device returns `EBUSY`. The owner is released when the
/// owning process closes its last `/dev/fb0` fd, calls `munmap` on its
/// framebuffer region, or exits.
pub static FB0_OWNER: AtomicI32 = AtomicI32::new(-1);

/// What a request a host observed on one image's channel means now. See
/// [`ProcessTable::image_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageRequest {
    /// The channel belongs to the process's current image.
    Current,
    /// Exec replaced the image. The host answers the request with the exec
    /// retirement marker, which ends the old thread without SYS_EXIT.
    ExecRetired,
}

/// Table of all processes managed by the kernel.
///
/// Each process is identified by its pid. The current pid/tid pair is a
/// short-lived, validated dispatch binding for one syscall channel; it is not
/// an alternate process selector or identity authority.
///
/// Production callers cannot create a second task-ID allocator:
///
/// ```compile_fail
/// use kandelo_kernel::process_table::ProcessTable;
/// let _ = ProcessTable::new();
/// ```
pub struct ProcessTable {
    #[cfg(not(test))]
    processes: PreparedMap<u32, Process>,
    // Cross-module unit tests build Process fixtures directly. Production
    // code cannot bypass the guarded accessors below.
    #[cfg(test)]
    pub processes: PreparedMap<u32, Process>,
    /// Sole machine-wide authority for POSIX, OFD, and flock advisory locks.
    advisory_locks: AdvisoryLockManager,
    /// Kernel authority for opt-in backing groups, separate from POSIX pgids.
    memory_groups: crate::memory_group::MemoryGroups,
    group_operations: crate::group_operation::Operations,
    group_completions: crate::group_completion::Completions,
    program_control: crate::program_control::ProgramControl,
    /// The kernel GPU device behind `kandelo.kgpu.v2` (`crate::dri::kgpu`).
    /// Held here because its submissions pin memory-group storage, which
    /// this table also owns.
    kgpu: crate::dri::kgpu::KgpuDevice,
    current_pid: u32,
    /// Next machine-wide process or thread identity to consider.
    ///
    /// This cursor is monotonic and remains ahead of every identity ever
    /// allocated by this kernel instance. `MAX_TASK_ID + 1` is the exhausted
    /// sentinel, so successful IDs always fit in the positive `i32` ABI.
    next_task_id: u32,
    /// The CPU time of processes that were removed.
    gone_cpu: crate::cpu_time::CpuTime,
    /// Kernel/libc thread id for the syscall currently being serviced.
    ///
    /// The host already selected a syscall channel by its `channelOffset`; this
    /// field supplies the POSIX thread identity that cannot be inferred from the
    /// `kernel_handle_channel(pid)` call. Production bindings always use an
    /// explicit positive task ID; `0` remains an internal unit-test sentinel.
    ///
    /// This is ambient dispatch context for the current serialized kernel call.
    /// If a single kernel instance ever services channels concurrently or
    /// reentrantly, the TID should move into the syscall header or be passed as
    /// an explicit `kernel_handle_channel` argument.
    current_tid: u32,
    /// Process that owns `current_tid` for the pending serialized dispatch.
    /// Keeping the pair prevents a stale or misrouted host dispatch from
    /// applying one process's valid TID to another process.
    current_tid_pid: u32,
    /// Round-robin cursor for host-bridged TCP listener target selection.
    tcp_listener_rr: PreparedMap<u16, usize>,
}

/// Native fixture recording of process-removal effects. Production streams
/// these effects through ProcessRemovalIo without collecting vectors.
#[cfg(test)]
pub struct RemoveProcessResult {
    /// Whether the removed process had a live framebuffer mapping that the
    /// host must unbind. The owned `Process` deliberately does not escape the
    /// table: otherwise it could replace a different table entry wholesale
    /// and smuggle its immutable PID under the wrong map key.
    pub had_framebuffer_binding: bool,
    /// Host file handles whose final-reference close was observed.
    pub host_closes: Vec<i64>,
    /// Per-process directory-iteration closes observed before file closes.
    pub host_dir_closes: Vec<i64>,
    /// DRI reference retirement effects, including final BO destruction.
    pub dri_effects: Vec<crate::syscalls::DriReleaseEffect>,
    /// Zombie children adopted by synthetic init during this removal whose
    /// exits the host has already published. Init reaps them, so the caller
    /// must reap each through the same cleanup path as this removal.
    pub adopted_zombies: Vec<u32>,
}

/// Effects of applying queued process exits to the rest of the process
/// table. See `ProcessTable::apply_pending_exits`.
pub struct ExitApplication {
    /// Adopted zombies that synthetic init reaped because the host had
    /// already published their exits. The caller must finish each removal
    /// exactly as it finishes a `reap_process` result.
    pub reaped: Vec<InitReap>,
    /// Members of newly orphaned process groups that received SIGHUP and
    /// SIGCONT. When nonempty, the host must apply the same follow-up as a
    /// group `kill()` before it next relies on those processes' state.
    pub signaled: Vec<u32>,
}

/// Result of the host acknowledging one exit. See
/// `ProcessTable::publish_process_exit`.
pub struct ProcessExitPublication {
    /// Present when synthetic init was the exiting process's parent and has
    /// now reaped it, so no parent remains to notify. The caller must finish
    /// the removal exactly as it finishes a `reap_process` result.
    pub reaped_by_init: Option<InitReap>,
}

/// One process synthetic init reaped. Init has no wait loop, so the kernel
/// acts as its `wait()`: the status is what a waiting parent would have
/// consumed, and kernel-started init children (the exchange agent) learn
/// how they ended from it.
pub struct InitReap {
    pub pid: u32,
    /// Low eight bits of a normal exit status; 0 for a signal death.
    pub exit_status: i32,
    /// Terminating signal, or 0 for a normal exit.
    pub exit_signal: u32,
    /// Cleanup the caller must finish exactly as for a `reap_process` result.
    pub removal: ProcessRemovalState,
}

/// Processes that reached the Exited state and whose consequences for the
/// rest of the table have not been applied yet.
///
/// WHY: a process exits wherever a syscall or a default signal action ends
/// it, and those paths hold only that one `Process`. They queue the PID
/// here; the kernel applies the queue through the whole table before the
/// kernel call returns (`ProcessTable::apply_pending_exits`).
struct PendingExits(core::cell::UnsafeCell<Vec<u32>>);

unsafe impl Sync for PendingExits {}

/// Leaders of sessions whose terminal is gone. They wait here for the same
/// reason: the last master side is closed while only one process is at hand.
#[cfg(not(test))]
static PENDING_HANGUPS: PendingExits = PendingExits(core::cell::UnsafeCell::new(Vec::new()));

#[cfg(not(test))]
static PENDING_EXITS: PendingExits = PendingExits(core::cell::UnsafeCell::new(Vec::new()));

#[cfg(test)]
std::thread_local! {
    static TEST_PENDING_EXITS: core::cell::RefCell<Vec<u32>> =
        const { core::cell::RefCell::new(Vec::new()) };
    static TEST_PENDING_HANGUPS: core::cell::RefCell<Vec<u32>> =
        const { core::cell::RefCell::new(Vec::new()) };
}

/// Queue the end of the terminal of the session that `leader` leads.
pub(crate) fn queue_terminal_hangup(leader: u32) {
    #[cfg(test)]
    TEST_PENDING_HANGUPS.with(|hangups| hangups.borrow_mut().push(leader));
    #[cfg(not(test))]
    unsafe {
        (*PENDING_HANGUPS.0.get()).push(leader);
    }
}

fn take_pending_hangups() -> Vec<u32> {
    #[cfg(test)]
    return TEST_PENDING_HANGUPS.with(|hangups| core::mem::take(&mut *hangups.borrow_mut()));
    #[cfg(not(test))]
    unsafe {
        core::mem::take(&mut *PENDING_HANGUPS.0.get())
    }
}

/// Queue one Exited transition. Called only by `Process`'s exit records.
pub(crate) fn queue_process_exit(pid: u32) {
    #[cfg(test)]
    TEST_PENDING_EXITS.with(|exits| exits.borrow_mut().push(pid));
    #[cfg(not(test))]
    unsafe {
        (*PENDING_EXITS.0.get()).push(pid);
    }
}

/// Whether any Exited transition or lost terminal still awaits
/// `apply_pending_exits`.
pub fn has_pending_exits() -> bool {
    #[cfg(test)]
    return TEST_PENDING_EXITS.with(|exits| !exits.borrow().is_empty())
        || TEST_PENDING_HANGUPS.with(|hangups| !hangups.borrow().is_empty());
    #[cfg(not(test))]
    unsafe {
        !(*PENDING_EXITS.0.get()).is_empty() || !(*PENDING_HANGUPS.0.get()).is_empty()
    }
}

fn take_pending_exits() -> Vec<u32> {
    #[cfg(test)]
    return TEST_PENDING_EXITS.with(|exits| core::mem::take(&mut *exits.borrow_mut()));
    #[cfg(not(test))]
    unsafe {
        core::mem::take(&mut *PENDING_EXITS.0.get())
    }
}

/// Children moved to synthetic init by one reparenting pass.
struct Reparenting {
    /// Adopted zombies whose exits the host has already published.
    published_zombies: Vec<u32>,
    /// `(pgid, sid)` of each adopted live or zombie child.
    child_groups: Vec<(u32, u32)>,
}

impl crate::prepared_map::MapMemory for Process {
    fn heap_bytes(&self) -> Result<usize, Errno> { Ok(0) }
}

pub struct ProcessRemovalState {
    pub had_framebuffer_binding: bool,
    pub adopted_zombies: Vec<u32>,
}

pub trait ProcessRemovalIo {
    fn close_directory(&mut self, handle: i64);
    fn close_file(&mut self, handle: i64);
    fn release_dri_effect(&mut self, effect: crate::syscalls::DriReleaseEffect);
    fn unbind_framebuffer(&mut self, pid: u32);
}

impl<Host: crate::process::HostIO + ?Sized> ProcessRemovalIo for Host {
    fn close_directory(&mut self, handle: i64) { let _ = self.host_close(handle); }
    fn close_file(&mut self, handle: i64) { let _ = self.host_close(handle); }
    fn release_dri_effect(&mut self, effect: crate::syscalls::DriReleaseEffect) {
        crate::syscalls::apply_dri_release_effect(effect);
    }
    fn unbind_framebuffer(&mut self, pid: u32) { crate::process::HostIO::unbind_framebuffer(self, pid as i32); }
}

struct ProcessRemovalResources {
    ofds: crate::ofd::OfdTable,
    directories: crate::IoBuffer<Option<crate::process::DirStream>>,
    sockets: crate::socket::SocketTable,
}

impl ProcessRemovalResources {
    fn finish(mut self, pid: u32, had_framebuffer_binding: bool, locks: &mut AdvisoryLockManager, io: &mut (impl ProcessRemovalIo + ?Sized)) {
        for (index, ofd) in self.ofds.iter_mut() {
            crate::syscalls::visit_dri_release_effects(pid as i32, index, ofd.dri_state.take(),
                |effect| io.release_dri_effect(effect));
        }
        for (_, ofd) in self.ofds.iter() {
            if ofd.dir_host_handle >= 0 { io.close_directory(ofd.dir_host_handle); }
        }
        for directory in self.directories.iter().flatten() { io.close_directory(directory.host_handle); }
        for (_, ofd) in self.ofds.iter() {
            if ofd.file_type == FileType::Regular && crate::executable_backing::is_executable_handle(ofd.host_handle) {
                let effects = crate::descriptor_backing::release_for_ofd_effects(ofd.file_type, ofd.host_handle);
                for handle in effects.into_host_closes().into_iter().flatten() { io.close_file(handle); }
            }
            if ofd.host_handle >= 0 && matches!(ofd.file_type,
                FileType::Regular | FileType::Directory | FileType::CharDevice | FileType::Pipe)
                && crate::ofd::host_handle_close_ref(ofd.host_handle) {
                io.close_file(ofd.host_handle);
            }
        }
        // Retire only slots authorized by a live socket OFD. Taking a slot
        // prevents two OFDs naming the same index from releasing it twice.
        for (_, ofd) in self.ofds.iter().filter(|(_, ofd)| ofd.file_type == FileType::Socket) {
            if let Ok(index) = crate::socket::SocketTable::index_from_ofd_handle(ofd.host_handle) {
                self.sockets.retire(index);
            }
        }
        // Any remaining scratch slots have no owning OFD. Discard their
        // datagrams before draining deferred rights without releasing a
        // transport reference those slots never acquired.
        drop(self.sockets);

        let mut lock_state_changed = false;
        while let Some(release) = crate::pipe::pop_deferred_in_flight_release() {
            let released = crate::pipe::release_deferred_in_flight_resource(release);
            if released.final_ofd_reference { lock_state_changed |= locks.remove_ofd(released.ofd_id).changed; }
            if let Some(handle) = released.host_close { io.close_file(handle); }
            if let Some(handle) = released.secondary_host_close { io.close_file(handle); }
            // The deferred receiver already owns ordered PRIME/DRI retirement;
            // a second numeric BO decref here would consume a successor hold.
            for effect in released.dri_effects { io.release_dri_effect(effect); }
        }
        if lock_state_changed { crate::wakeup::push_advisory_lock(); }
        if had_framebuffer_binding { io.unbind_framebuffer(pid); }
        crate::framebuffer::release_owner(pid);
        crate::syscalls::maybe_release_mice(pid);
        crate::clipboard::release(pid);
        crate::dri::master::process_ended(pid);
    }
}

#[cfg(test)]
#[derive(Default)]
struct CollectedRemovalIo {
    files: Vec<i64>,
    directories: Vec<i64>,
    dri_effects: Vec<crate::syscalls::DriReleaseEffect>,
}

#[cfg(test)]
impl ProcessRemovalIo for CollectedRemovalIo {
    fn close_directory(&mut self, handle: i64) { self.directories.push(handle); }
    fn close_file(&mut self, handle: i64) { self.files.push(handle); }
    fn release_dri_effect(&mut self, effect: crate::syscalls::DriReleaseEffect) { self.dri_effects.push(effect); }
    fn unbind_framebuffer(&mut self, _pid: u32) {}
}

/// Subset of parent state inherited by a `posix_spawn` child. Captured up
/// front under an immutable `&parent` borrow so the rest of `spawn_child`
/// can mutate `self.processes` freely.
struct SpawnInheritFromParent {
    credentials: Credentials,
    pgid: u32,
    sid: u32,
    umask: u32,
    nice: i32,
    rlimits: [[u64; 2]; 16],
    cwd: crate::ofd::OfdPath,
    blocked_signals: u64,
    /// Bitmask of signals (1..=64) where the parent's disposition is
    /// `SIG_IGN`. POSIX exec preserves SIG_IGN across the boundary while
    /// resetting custom handlers to SIG_DFL — spawn applies the same
    /// rule. SIGKILL and SIGSTOP can't be set to ignored, so they
    /// can't appear here.
    ignored_signals: u64,
    fd_table: crate::fd::FdTable,
    ofd_table: crate::ofd::OfdTable,
}

/// Return each socket-table slot owned by at least one live OFD, exactly once.
///
/// `peer_idx` is not authority to retain another slot. Only a socket OFD
/// inherited through the child's descriptor table is an owning root.
fn socket_indices_named_by_live_ofds(
    ofds: &crate::ofd::OfdTable,
    sockets: &crate::socket::SocketTable,
) -> Result<crate::io_buffer::IoBuffer<usize>, Errno> {
    let socket_ofd_count = ofds
        .iter()
        .filter(|(_, ofd)| ofd.file_type == FileType::Socket)
        .count();
    let mut indices = crate::io_buffer::IoBuffer::allocate(socket_ofd_count, false, |indices| {
        indices.try_reserve_exact(socket_ofd_count).map_err(|_| Errno::ENOMEM)
    })?;
    for (_, ofd) in ofds.iter() {
        if ofd.file_type != FileType::Socket {
            continue;
        }
        let index = crate::socket::SocketTable::index_from_ofd_handle(ofd.host_handle)?;
        if sockets.get(index).is_none() {
            return Err(Errno::EBADF);
        }
        if !indices.contains(&index) {
            indices.push(index);
        }
    }
    Ok(indices)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InheritedSockets {
    SharedEndpoint,
    #[cfg(test)]
    DetachedSnapshot,
}

/// Bump cross-process refcounts on resources the child inherited from the
/// parent (host file handles, global pipes, PTYs, and the global pipes
/// referenced by sockets with `global_pipes`).
///
/// Both fork and spawn need this — once a child holds a reference to any of
/// these shared resources, the parent closing or exiting must not free them
/// out from under the child.
///
/// The function operates only on global tables and the child's own state,
/// so it does not need access to `ProcessTable`. `parent_pid` identifies the
/// exact source owner when copying machine-wide INET binding ownership.
fn retain_inherited_resources(
    parent_pid: u32,
    child: &Process,
    sockets: InheritedSockets,
) -> Result<(), Errno> {
    // Resolve and deduplicate every fallible socket root before the first
    // machine-wide refcount mutation. An allocation or malformed handle must
    // fail without requiring rollback of unrelated inherited resources.
    let owned_socket_indices = socket_indices_named_by_live_ofds(&child.ofd_table, &child.sockets)?;
    let host_handle_refs = crate::ofd::PreparedHostHandleRefs::prepare(&child.ofd_table)?;
    let copy_socket_transports = sockets != InheritedSockets::SharedEndpoint;
    for &sock_idx in &owned_socket_indices {
        crate::socket::prepare_inet_binding_owners(parent_pid, child.pid, sock_idx)?;
    }

    // Backings for eventfd/timerfd/signalfd/memfd/epoll/procfs are indexed by the
    // inherited OFD's stable negative handle. Add these fallible references
    // first, rolling them back if a stale handle is encountered, before
    // touching the older infallible global-resource refcounts below.
    let inherited_ofd_count = child.ofd_table.iter().count();
    let mut shared_backings_bumped = crate::io_buffer::IoBuffer::allocate(inherited_ofd_count, false, |backings| {
        backings.try_reserve_exact(inherited_ofd_count).map_err(|_| Errno::ENOMEM)
    })?;
    for (_idx, ofd) in child.ofd_table.iter() {
        match crate::descriptor_backing::add_ref_for_ofd(ofd.file_type, ofd.host_handle) {
            Ok(true) => shared_backings_bumped.push((ofd.file_type, ofd.host_handle)),
            Ok(false) => {}
            Err(err) => {
                for (file_type, host_handle) in shared_backings_bumped.into_iter().rev() {
                    crate::descriptor_backing::release_added_ref_for_ofd(file_type, host_handle);
                }
                return Err(err);
            }
        }
    }

    let pipe_table = unsafe { crate::pipe::global_pipe_table() };

    // Pipe-OFDs (host_handle is the negative-encoded global pipe index).
    for (_idx, ofd) in child.ofd_table.iter() {
        if ofd.file_type == FileType::Pipe && ofd.host_handle < 0 {
            let pipe_idx = (-(ofd.host_handle + 1)) as usize;
            if let Some(pipe) = pipe_table.get_mut(pipe_idx) {
                if let Some(kind) = pipe.reference_kind(ofd.status_flags()) {
                    pipe.add_reference(kind);
                }
            }
        }
    }

    // Host file handles (regular files / dirs / chardevs / pipe-via-host).
    host_handle_refs.publish();

    // PTYs.
    for (_idx, ofd) in child.ofd_table.iter() {
        match ofd.file_type {
            FileType::PtyMaster => {
                let pty_idx = ofd.host_handle as usize;
                if let Some(pty) = crate::pty::get_pty(pty_idx) {
                    pty.master_refs += 1;
                }
            }
            FileType::PtySlave => {
                let pty_idx = ofd.host_handle as usize;
                if let Some(pty) = crate::pty::get_pty(pty_idx) {
                    pty.slave_refs += 1;
                }
            }
            _ => {}
        }
    }

    // Real fork/spawn descriptors are aliases of an existing endpoint.
    // Detached wire fixtures alone create a new transport reference.
    if copy_socket_transports {
        let backlogs = unsafe { crate::socket::shared_listener_backlog_table() };
        for &index in &owned_socket_indices {
            let socket = child.sockets.get(index).expect("validated inherited socket");
            if socket.global_pipes {
                if let Some(pipe) = socket.send_buf_idx.and_then(|idx| pipe_table.get_mut(idx)) {
                    pipe.add_writer();
                }
                if let Some(pipe) = socket.recv_buf_idx.and_then(|idx| pipe_table.get_mut(idx)) {
                    pipe.add_reader();
                }
            }
            if let Some(shared_idx) = socket.shared_backlog_idx {
                backlogs.add_ref(shared_idx);
            }
        }
    }
    for index in owned_socket_indices {
        crate::socket::publish_inet_binding_owners(parent_pid, child.pid, index);
    }

    bump_inherited_dri_bos(child);
    Ok(())
}

#[cfg(test)]
pub(crate) fn bump_inherited_resource_refcounts(parent_pid: u32, child: &Process) -> Result<(), Errno> {
    retain_inherited_resources(parent_pid, child, InheritedSockets::DetachedSnapshot)
}

/// Incref every DRI bo referenced by the child's inherited card0 / renderD128
/// / prime-fd OFDs — GEM-handle maps and prime-bo bindings. KMS framebuffers
/// are not per-copy: the clone shares the parent's `SharedKmsFbs`.
///
/// Spawn clones the live GEM and framebuffer namespaces; those table entries
/// already own their BO references. Only copied cursor and PRIME sidecars need
/// another reference. Fork obtains those references while deserializing, then
/// settles temporary GEM snapshot references when relinking the live namespace.
pub(crate) fn bump_inherited_dri_bos(child: &Process) {
    for (_idx, ofd) in child.ofd_table.iter() {
        let Some(dri_state) = ofd.dri_state.as_deref() else {
            continue;
        };
        crate::dri::with_registry(|reg| match dri_state {
            crate::ofd::DriOfdState::PrimeBo(p) => {
                reg.incref(p.bo_id);
            }
            crate::ofd::DriOfdState::RenderNode(_) => {}
            crate::ofd::DriOfdState::Card { .. } => {}
            // Shared kernel objects: the cloned sidecar is the reference.
            crate::ofd::DriOfdState::SyncFile(_)
            | crate::ofd::DriOfdState::Syncobj(_)
            | crate::ofd::DriOfdState::MemGroup(_) => {}
        });
    }
}

/// A fallible fork preparation owns CPU mapping references until the child
/// record adopts them. Parent mappings retain a reference during rollback,
/// so this guard never needs an external final-destruction notification.
struct DriMappingInheritance(crate::IoBuffer<crate::process::DriBoBinding>);
impl DriMappingInheritance {
    fn acquire(parent: &Process) -> Result<Self, Errno> {
        let bindings = crate::IoBuffer::copy_from(&parent.memory.dri_bindings)?;
        crate::dri::with_registry(|registry| {
            for (index, binding) in bindings.iter().enumerate() {
                if bindings[..index].iter().any(|old| old.bo_id == binding.bo_id) { continue; }
                let count = u32::try_from(bindings.iter().filter(|other| other.bo_id == binding.bo_id).count())
                    .map_err(|_| Errno::EOVERFLOW)?;
                registry.get(binding.bo_id).ok_or(Errno::EINVAL)?.refcount.checked_add(count).ok_or(Errno::EOVERFLOW)?;
            }
            for binding in &bindings {
                assert!(registry.incref(binding.bo_id).is_some(), "preflighted CPU mapping fork reference");
            }
            Ok(())
        })?;
        Ok(Self(bindings))
    }
    fn take(&mut self) -> crate::IoBuffer<crate::process::DriBoBinding> { core::mem::take(&mut self.0) }
}
impl Drop for DriMappingInheritance {
    fn drop(&mut self) {
        crate::dri::with_registry(|registry| for binding in &self.0 {
            let count = registry.decref(binding.bo_id).expect("prepared CPU mapping reference");
            assert!(count > 0, "live parent retains the mapping during fork rollback");
        });
    }
}

/// Build the fork-only `fork_pipe_replay` table: a list of (read_fd,
/// write_fd) pairs so that when the child resumes through fork rewind,
/// `sys_pipe` returns the same fd numbers the parent saw.
/// Spawn doesn't replay code, so this stays fork-local.
fn build_fork_pipe_replay(child: &Process) -> Result<crate::io_buffer::IoBuffer<(i32, i32)>, Errno> {
    let endpoints = || child.fd_table.iter().filter_map(|(fd, entry)| {
        let ofd = child.ofd_table.get(entry.ofd_ref.0)?;
        if ofd.file_type != FileType::Pipe || ofd.host_handle >= 0 { return None; }
        let pipe_idx = (-(ofd.host_handle + 1)) as usize;
        if unsafe { crate::pipe::global_pipe_table().get(pipe_idx) }
            .is_some_and(crate::pipe::PipeBuffer::is_fifo) { return None; }
        Some((pipe_idx, fd, ofd.status_flags() & O_ACCMODE == wasm_posix_shared::flags::O_RDONLY))
    });
    let count = endpoints().count();
    let mut plan = crate::io_buffer::IoBuffer::allocate(count, false, |entries| {
        #[cfg(test)]
        test_fork_replay_allocation()?;
        entries.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)
    })?;
    for endpoint in endpoints() { plan.push(endpoint); }
    plan.sort_unstable_by_key(|(pipe_idx, fd, _)| (*pipe_idx, *fd));
    let unique = plan.iter().enumerate().filter(|(index, endpoint)| {
        *index == 0 || plan[*index - 1].0 != endpoint.0
    }).count();
    let mut replay = crate::io_buffer::IoBuffer::allocate(unique, false, |pairs| {
        #[cfg(test)]
        test_fork_replay_allocation()?;
        pairs.try_reserve_exact(unique).map_err(|_| Errno::ENOMEM)
    })?;
    let mut previous = None;
    for &(pipe_idx, fd, read_end) in plan.iter() {
        if previous != Some(pipe_idx) {
            replay.push((-1, -1));
            previous = Some(pipe_idx);
        }
        let pair = replay.last_mut().unwrap();
        if read_end { pair.0 = fd; } else { pair.1 = fd; }
    }
    Ok(replay)
}

#[cfg(test)]
std::thread_local! {
    static FAIL_FORK_REPLAY_ALLOCATION: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
}

#[cfg(test)]
fn test_fork_replay_allocation() -> Result<(), Errno> {
    FAIL_FORK_REPLAY_ALLOCATION.with(|remaining| {
        if let Some(count) = remaining.get() {
            remaining.set(Some(count.saturating_sub(1)));
            if count == 1 { return Err(Errno::ENOMEM); }
        }
        Ok(())
    })
}

fn serialize_fork_state_with_growing_buffer(parent: &Process) -> Result<crate::io_buffer::IoBuffer<u8>, Errno> {
    serialize_fork_state_with_allocator(parent, |length| {
        crate::io_buffer::IoBuffer::allocate(length, false, |bytes| {
            bytes.try_reserve_exact(length).map_err(|_| Errno::ENOMEM)
        })
    })
}

fn serialize_fork_state_with_allocator(
    parent: &Process,
    mut allocate: impl FnMut(usize) -> Result<crate::io_buffer::IoBuffer<u8>, Errno>,
) -> Result<crate::io_buffer::IoBuffer<u8>, Errno> {
    let mut len = INITIAL_FORK_STATE_BUFFER_LEN;

    loop {
        let mut buf = allocate(len)?;
        buf.resize(len, 0u8);

        match crate::fork::serialize_fork_state_for_retry(parent, &mut buf) {
            Ok(written) => {
                buf.truncate(written);
                return Ok(buf);
            }
            Err(crate::fork::SerializationFailure::OutputFull) if len < MAX_FORK_STATE_BUFFER_LEN => {
                len = len.saturating_mul(2).min(MAX_FORK_STATE_BUFFER_LEN);
            }
            Err(error) => return Err(error.errno()),
        }
    }
}

impl ProcessTable {
    /// Commit exact thread exit in the actual table. A natural EXIT completion
    /// is retained before its transport can be detached; native stop remains a
    /// separate fact and is never inferred from removing this task.
    pub fn exit_thread_with_io(&mut self, pid: u32, tid: u32, clear_child_tid: bool,
        host: &mut dyn crate::process::HostIO,
    ) -> Result<usize, Errno> {
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        if proc.prepared_exec_targets.has_retiring() {
            return Err(Errno::EBUSY);
        }
        if proc.get_thread(tid).is_none() {
            return Err(Errno::ESRCH);
        }
        let generation = proc.exec_generation;
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        let space = proc.memory.address_space_id();
        let ctid = crate::syscalls::cleanup_exiting_thread_with_state(proc, locks, host, tid)?.ctid_ptr;
        if clear_child_tid
            && ctid != 0
            && matches!(proc.state, ProcessState::Running | ProcessState::Stopped)
            && host.proc_write_bytes(pid as i32, ctid as u64, &0u32.to_le_bytes()) == 0
        {
            crate::wait_park::with(|parks| parks.futex_wake(space, ctid as u64, 1, u32::MAX));
        }
        self
            .memory_groups()
            .note_thread_exit(crate::memory_group::GroupExecution {
                pid,
                tid,
                exec_generation: generation,
            })?;
        self.note_group_completion_thread_exit(pid, tid, generation, clear_child_tid);
        Ok(ctid)
    }

    /// Group configuration/lifecycle is host-driven; guest POSIX pgids do not
    /// grant admission. The ledger itself cannot mint a ProcessTable task.
    pub fn memory_groups(&mut self) -> &mut crate::memory_group::MemoryGroups {
        &mut self.memory_groups
    }
    /// The GPU device with the memory-group owner its pins live in, borrowed
    /// together so a submission can translate, pin and queue in one entry.
    pub fn kgpu_parts(
        &mut self,
    ) -> (&mut crate::dri::kgpu::KgpuDevice, &mut crate::memory_group::MemoryGroups) {
        (&mut self.kgpu, &mut self.memory_groups)
    }
    /// Visit every process: a kgpu vblank retires each one's flips, events
    /// and waits (`dri::retire_kgpu_vblank`), as `with_processes` does for
    /// the host's own vblank, from inside a table entry.
    pub(crate) fn for_each_process_mut(&mut self, visit: impl FnMut(&mut Process)) {
        self.processes.for_each_mut(visit);
    }
    /// `kgpu_parts`, with process `pid` to resolve the descriptors a
    /// submission names its BOs by.
    pub(crate) fn kgpu_parts_for(
        &mut self,
        pid: u32,
    ) -> (&mut crate::dri::kgpu::KgpuDevice, &mut crate::memory_group::MemoryGroups, Option<&Process>) {
        (&mut self.kgpu, &mut self.memory_groups, self.processes.get(&pid))
    }

    /// Test support: let `pid`'s current image be admitted to `group`, as a
    /// program started in a group is.
    #[cfg(test)]
    pub(crate) fn join_memory_group_for_test(&mut self, group: crate::memory_group::MemoryGroupId, pid: u32) {
        let hold = self.memory_groups.hold(group).expect("the test's group exists");
        self.get_mut(pid).expect("the test's process exists").exec_memory_group = Some(hold);
    }

    pub(crate) fn memory_groups_ref(&self) -> &crate::memory_group::MemoryGroups {
        &self.memory_groups
    }
    /// Let no program into any memory group there is, and end those in one
    /// ([`Self::stop_memory_group`]).
    pub fn stop_memory_groups(&mut self, host: &mut dyn crate::process::HostIO) -> Result<(), Errno> {
        let mut after = 0;
        while let Some(group) = self.memory_groups.next_group(after) {
            self.stop_memory_group(group, host)?;
            after = group.as_raw();
        }
        Ok(())
    }

    /// Let no program into `group` any more, and end those in it. Their places
    /// stay theirs until their Workers are gone.
    pub(crate) fn stop_memory_group(
        &mut self,
        group: crate::memory_group::MemoryGroupId,
        host: &mut dyn crate::process::HostIO,
    ) -> Result<(), Errno> {
        self.memory_groups.seal(group)?;
        let runs = |process: &Process| matches!(process.state, ProcessState::Running | ProcessState::Stopped);
        let members: Vec<u32> = self.processes.values()
            .filter(|process| runs(process)
                && self.memory_groups.image_group(process.pid, process.exec_generation) == Some(group))
            .map(|process| process.pid)
            .collect();
        for pid in members {
            // The end of one can end another.
            let Some((process, locks)) = self.process_and_advisory_locks(pid) else { continue };
            if !runs(process) { continue }
            let uid = process.real_uid();
            process.raise_signal_with_metadata(wasm_posix_shared::signal::SIGKILL, 0, 0, pid, uid);
            crate::signal::deliver_pending_signals_for_tid_with_locks(process, locks, host, pid)?;
        }
        Ok(())
    }

    pub fn program_control(&mut self) -> &mut crate::program_control::ProgramControl {
        &mut self.program_control
    }
    pub(crate) fn group_completions(&mut self) -> &mut crate::group_completion::Completions { &mut self.group_completions }
    pub(crate) fn group_completions_ref(&self) -> &crate::group_completion::Completions { &self.group_completions }
    pub(crate) fn group_operations(&mut self) -> &mut crate::group_operation::Operations {
        &mut self.group_operations
    }

    /// Take back what thread `thread` of a memory group's program had there.
    /// The kernel has no such thread any more, and no Worker runs it. `EAGAIN`
    /// when something still refers to its pages: ask again.
    pub(crate) fn release_group_thread(&mut self, thread: wasm_posix_shared::memory_group::ReceiptRecord,
        host: &mut dyn crate::process::HostIO,
    ) -> Result<(), Errno> {
        if self.validate_task(thread.pid, thread.tid).is_ok() { return Err(Errno::EBUSY); }
        // The whole group may have ended since.
        let Ok(group) = self.memory_groups.resolve_group(thread.group) else { return Ok(()) };
        // After an exec or the end, its slot goes with the rest of the program.
        let mut program = self.processes.get_mut(&thread.pid)
            .filter(|process| process.exec_generation == thread.generation);
        let slot = match program.as_ref().map(|process| process.memory.group_thread_control_interval(thread)) {
            Some(Ok((address, length))) => Some((
                u32::try_from(address).map_err(|_| Errno::EIO)?, u32::try_from(length).map_err(|_| Errno::EIO)?,
            )),
            // Another thread changes the program's memory just now.
            Some(Err(Errno::EBUSY)) => return Err(Errno::EAGAIN),
            _ => None,
        };
        let free_slot = || match (&mut program, slot) {
            (Some(process), Some(_)) => process.memory.release_group_thread_control(thread),
            _ => Ok(()),
        };
        if let Ok(store) = self.memory_groups.storage_mut(group) {
            let mut memory = crate::memory_group::physical::HostMemory { resource: store.resource(), host };
            match (store.resolve(thread), slot) {
                (Ok(admission), _) => store.release_thread(&mut memory, admission, slot, free_slot)?,
                (Err(_), Some((address, length))) => {
                    if let Ok(root) = store.root_for_image(thread) {
                        store.release_unconstructed_control(&mut memory, root, address, length, free_slot)?;
                    }
                }
                (Err(_), None) => {}
            }
        }
        if let Ok(admission) = self.memory_groups.resolve_receipt(thread) {
            self.memory_groups.begin_retirement(admission)?;
            self.memory_groups.retire_quiescent(admission)?;
        }
        self.forget_released_group_completions(thread, false);
        Ok(())
    }

    pub fn prepare_process_memory_group(
        &mut self,
        group: crate::memory_group::MemoryGroupId,
        pid: u32,
    ) -> Result<crate::memory_group::GroupAdmission, Errno> {
        self.validate_task(pid, pid)?;
        let process = self.processes.get(&pid).ok_or(Errno::ESRCH)?;
        if process.pointer_width != 4 || process.vfork_child {
            return Err(Errno::EOPNOTSUPP);
        }
        if !process.threads.is_empty() {
            return Err(Errno::EBUSY);
        }
        // The committed image names its own group. A host cannot admit it
        // to another one.
        self.validate_memory_group_admission(group, pid)?;
        let generation = process.exec_generation;
        let admission = self.memory_groups.prepare_image(group, pid, generation)?;
        // The image is a member now; membership keeps the group alive.
        self.processes.get_mut(&pid).expect("validated process vanished").exec_memory_group = None;
        Ok(admission)
    }

    /// Current image membership; old-generation receipts remain independently
    /// owned by the group ledger after an exec advances this generation.
    pub fn process_memory_group(
        &self,
        pid: u32,
    ) -> Result<Option<crate::memory_group::MemoryGroupId>, Errno> {
        let process = self.processes.get(&pid).ok_or(Errno::ESRCH)?;
        Ok(self.memory_groups.image_group(pid, process.exec_generation))
    }

    /// Thread creation reserves membership itself; host registration only
    /// reads the receipt for the already validated exact task.
    pub fn memory_group_task(
        &self,
        pid: u32,
        tid: u32,
    ) -> Result<Option<crate::memory_group::GroupAdmission>, Errno> {
        self.validate_task(pid, tid)?;
        let generation = self
            .processes
            .get(&pid)
            .ok_or(Errno::ESRCH)?
            .exec_generation;
        Ok(self
            .memory_groups
            .image_task(crate::memory_group::GroupExecution {
                pid,
                tid,
                exec_generation: generation,
            }))
    }

    pub(crate) fn memory_group_running_admission(
        &self,
        admission: crate::memory_group::GroupAdmission,
    ) -> Result<(), Errno> {
        let current = self.memory_groups.running_image_task(admission.execution())?;
        if current != admission { return Err(Errno::ESRCH); }
        Ok(())
    }

    pub(crate) fn memory_group_prepared_admission(&self, execution: crate::memory_group::GroupExecution)
        -> Result<crate::memory_group::GroupAdmission, Errno> {
        self.memory_groups.prepared_image_task(execution)
    }

    /// Starting a Worker needs the current live task. Retirement intentionally
    /// resolves older receipts without consulting the replacement image.
    pub fn memory_group_task_action(
        &mut self,
        record: wasm_posix_shared::memory_group::ReceiptRecord,
        action: wasm_posix_shared::memory_group::TaskAction,
    ) -> Result<(), Errno> {
        let receipt = self.memory_groups.resolve_receipt(record)?;
        if action == wasm_posix_shared::memory_group::TaskAction::Start {
            self.validate_task(record.pid, record.tid)?;
            if self
                .processes
                .get(&record.pid)
                .ok_or(Errno::ESRCH)?
                .exec_generation
                != record.generation
            {
                return Err(Errno::EAGAIN);
            }
        }
        self.memory_groups.apply_task_action(receipt, action)?;
        Ok(())
    }

    const fn new_inner() -> Self {
        ProcessTable {
            processes: PreparedMap::new(),
            advisory_locks: AdvisoryLockManager::new(),
            memory_groups: crate::memory_group::MemoryGroups::new(),
            group_operations: crate::group_operation::Operations::new(),
            group_completions: crate::group_completion::Completions::new(),
            program_control: crate::program_control::ProgramControl::new(),
            kgpu: crate::dri::kgpu::KgpuDevice::new(),
            current_pid: 0,
            next_task_id: FIRST_TASK_ID,
            gone_cpu: crate::cpu_time::CpuTime::new(0, 0),
            current_tid: 0,
            current_tid_pid: 0,
            tcp_listener_rr: PreparedMap::new(),
        }
    }

    /// Construct the one production process table owned by the kernel.
    #[cfg(not(test))]
    const fn new() -> Self {
        Self::new_inner()
    }

    /// Construct an isolated process-table fixture.
    #[cfg(test)]
    pub const fn new() -> Self {
        Self::new_inner()
    }

    /// Create a new process with captured, pipe-backed stdio and add it to
    /// the table.
    ///
    /// Also lazily registers a virtual init process (pid 1) if absent. Init has
    /// no worker — it exists so that `kill(1, ...)` and `sched_*(1, ...)` from
    /// user processes resolve to a real target owned by root, enabling EPERM
    /// checks to fire instead of ESRCH.
    pub fn create_process(&mut self) -> Result<u32, Errno> {
        self.create_process_with_stdio(StdioConfig::captured())
    }

    /// Make fd 0 of `pid` the read end of a new kernel pipe whose write end
    /// the host holds, and return the pipe index.
    ///
    /// WHY: host-supplied stdin used to live in host buffers keyed by pid and
    /// was read through host handle 0, so a child that inherited fd 0 read
    /// nothing and blocked forever. As an ordinary pipe read end, fd 0 is one
    /// open file description shared across fork, dup, and exec, with one read
    /// position, end-of-file, and poll readiness from the pipe. The pipe
    /// starts with one writer reference, which is that of [`crate::host_input`].
    /// Readers see end-of-file after it is released.
    /// The pipe is bounded (`DEFAULT_PIPE_CAPACITY`) so kernel memory stays
    /// bounded however much the host supplies.
    pub fn install_host_stdin_pipe(
        &mut self,
        pid: u32,
        host: &mut dyn crate::process::HostIO,
    ) -> Result<usize, Errno> {
        use wasm_posix_shared::flags::O_RDONLY;
        let proc = self.get_mut(pid).ok_or(Errno::ESRCH)?;
        if proc.fd_table.max_fds() == 0 { return Err(Errno::EMFILE); }
        let prepared = proc.ofd_table.prepare(FileType::Pipe, O_RDONLY, b"/dev/stdin")?;
        let resources = crate::pipe::PipeBuffer::try_new(crate::pipe::DEFAULT_PIPE_CAPACITY)
            .and_then(|pipe| unsafe { crate::pipe::global_pipe_table() }.prepare_slot().map(|index| (pipe, index)));
        let (pipe, pipe_idx) = match resources {
            Ok(resources) => resources,
            Err(error) => { proc.ofd_table.cancel(prepared); return Err(error); }
        };
        match crate::syscalls::sys_close(proc, host, 0) {
            Ok(()) | Err(Errno::EBADF) => {}
            Err(error) => { proc.ofd_table.cancel(prepared); return Err(error); }
        }
        unsafe { crate::pipe::global_pipe_table() }.publish_prepared(pipe_idx, pipe);
        let ofd_idx = proc.ofd_table.publish(prepared, -((pipe_idx as i64) + 1));
        match proc.fd_table.alloc(crate::fd::OpenFileDescRef(ofd_idx), 0) {
            Ok(0) => Ok(pipe_idx),
            Ok(fd) => {
                // fd 0 was just closed, so the lowest free descriptor must be
                // 0; anything else means the table is inconsistent.
                let _ = proc.fd_table.free(fd);
                proc.ofd_table.dec_ref(ofd_idx);
                unsafe { crate::pipe::global_pipe_table() }.discard_unclaimed(pipe_idx);
                Err(Errno::EIO)
            }
            Err(error) => {
                proc.ofd_table.dec_ref(ofd_idx);
                unsafe { crate::pipe::global_pipe_table() }.discard_unclaimed(pipe_idx);
                Err(error)
            }
        }
    }

    /// Start `pid` on a new terminal whose master side the host has:
    /// descriptors 0 to 2 are its slave side, and the process leads a session
    /// that it controls, as after `setsid` and `TIOCSCTTY`. A child inherits
    /// the descriptors but does not lead the session. Returns the terminal's
    /// number.
    pub fn start_on_terminal(&mut self, pid: u32, host: &mut dyn crate::process::HostIO) -> Result<usize, Errno> {
        use crate::fd::OpenFileDescRef;
        use crate::pty::{alloc_pty, free_pty, get_pty};
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        let number = alloc_pty(proc.effective_uid(), proc.effective_gid()).ok_or(Errno::ENOSPC)?;
        let pty = get_pty(number).ok_or(Errno::EIO)?;
        pty.locked = false;
        pty.slave_refs = 1;
        pty.master_refs = 1;
        pty.terminal.session_id = pid as i32;
        pty.terminal.foreground_pgid = pid as i32;
        pty.started_with = pid;
        let path = alloc::format!("/dev/pts/{number}").into_bytes();
        let prepared = proc
            .ofd_table
            .prepare(FileType::PtySlave, wasm_posix_shared::flags::O_RDWR, &path)
            .inspect_err(|_| free_pty(number))?;
        let slave = proc.ofd_table.publish(prepared, number as i64);
        for fd in 0..3 {
            if proc.fd_table.get(fd).is_err() {
                continue;
            }
            // As `close` does it, which lets go of locks and of what the host has.
            if let Err(error) = crate::syscalls::sys_close_with_locks(proc, locks, host, fd) {
                proc.ofd_table.dec_ref(slave);
                free_pty(number);
                return Err(error);
            }
        }
        // One description, which `publish` counted once.
        proc.ofd_table.inc_ref(slave);
        proc.ofd_table.inc_ref(slave);
        for fd in 0..3 {
            let _ = proc.fd_table.set_at(fd, OpenFileDescRef(slave), 0);
        }
        proc.sid = pid;
        proc.is_session_leader = true;
        Ok(number)
    }

    /// Create a new process with explicit stdio wiring and add it to the table.
    pub fn create_process_with_stdio(&mut self, stdio: StdioConfig) -> Result<u32, Errno> {
        self.ensure_init()?;
        let slot = PreparedMapSlot::new_in(&crate::io_buffer::IO_MEMORY, 0)?;
        let task_id = self.allocate_task_id()?;
        let pid = task_id.as_raw();
        let entry = slot.finish(pid, Process::new_allocated_with_stdio(task_id, stdio)?)?;
        crate::image_build_determinism::process_created(pid);
        self.processes.publish_io(entry);
        Ok(pid)
    }

    /// Ensure the virtual init process (pid 1) is present. Idempotent.
    pub fn ensure_init(&mut self) -> Result<(), Errno> {
        if !self.processes.contains_key(&SYNTHETIC_INIT_PID) {
            let slot = PreparedMapSlot::new_in(&crate::io_buffer::IO_MEMORY, 0)?;
            // PID 1 is a reserved kernel identity rather than an allocation
            // from the user task sequence, so mint its capability here at the
            // sole identity-authority boundary.
            let mut init = Process::new_allocated_empty(AllocatedTaskId(SYNTHETIC_INIT_PID));
            init.ppid = 0;
            init.argv.try_push(b"init")?;
            // PID 1 is an addressable kernel identity, not a schedulable
            // process. It must not own normal-process descriptors or terminal
            // state that could later be mutated or cleaned up by a host path.
            init.fd_table = crate::fd::FdTable::new();
            init.ofd_table = crate::ofd::OfdTable::new();
            init.terminal.foreground_pgid = 0;
            // Init reaps its children: with SIGCHLD ignored (POSIX: as
            // SA_NOCLDWAIT), a child of pid 1 never lingers as a zombie,
            // since init never waits.
            let _ = init.signals.set_action(
                wasm_posix_shared::signal::SIGCHLD,
                crate::signal::SignalAction {
                    handler: crate::signal::SignalHandler::Ignore,
                    ..crate::signal::SignalAction::default()
                },
            );
            self.processes.publish_io(slot.finish(SYNTHETIC_INIT_PID, init)?);
        }
        Ok(())
    }

    /// Create a process the kernel starts itself, as a child of the synthetic
    /// init (Linux's `call_usermodehelper` shape): root credentials with no
    /// supplementary groups, working directory `/`, its own session and
    /// process group, and no descriptors (the caller opens its stdio). It is
    /// hidden as a pending spawn child until the host publishes its launch.
    pub fn create_init_child(&mut self, argv: alloc::vec::Vec<alloc::vec::Vec<u8>>) -> Result<u32, Errno> {
        self.ensure_init()?;
        let slot = PreparedMapSlot::new_in(&crate::io_buffer::IO_MEMORY, 0)?;
        let task_id = self.allocate_task_id()?;
        let pid = task_id.as_raw();
        crate::image_build_determinism::process_created(pid);
        let mut child = Process::new_allocated_empty(task_id);
        child.ppid = SYNTHETIC_INIT_PID;
        for argument in argv {
            child.argv.try_push(&argument)?;
        }
        child.pgid = pid;
        child.sid = pid;
        child.is_session_leader = true;
        child.spawn_publication_pending = true;
        self.processes.publish_io(slot.finish(pid, child)?);
        Ok(pid)
    }

    /// Remove a process from the table.
    /// Cleans up all cross-process resources: pipe ref counts, socket pipes,
    /// and listening socket backlogs in the global pipe table.
    pub fn remove_process_with_io(&mut self, pid: u32, io: &mut (impl ProcessRemovalIo + ?Sized)) -> Option<ProcessRemovalState> {
        self.remove_process_inner(pid, false, io)
    }

    pub fn reap_process_with_io(&mut self, pid: u32, io: &mut (impl ProcessRemovalIo + ?Sized)) -> Option<ProcessRemovalState> {
        self.remove_process_inner(pid, true, io)
    }

    /// Make the next allocation hand out `pid` again, so a test can observe
    /// what a process that reuses a departed pid does.
    ///
    /// WHY: `allocate_task_id` only ever moves `next_task_id` forward, so a
    /// pid is reused in practice after the sequence wraps at `MAX_TASK_ID` --
    /// reachable on a long-lived machine, but not constructible in a test.
    /// Nothing outside tests may rewind identity allocation.
    #[cfg(test)]
    pub fn force_next_task_id(&mut self, pid: u32) {
        self.next_task_id = pid;
    }

    #[cfg(test)]
    pub fn remove_process(&mut self, pid: u32) -> Option<RemoveProcessResult> {
        let mut io = CollectedRemovalIo::default();
        let state = self.remove_process_with_io(pid, &mut io)?;
        Some(RemoveProcessResult { had_framebuffer_binding: state.had_framebuffer_binding,
            host_closes: io.files, host_dir_closes: io.directories, dri_effects: io.dri_effects, adopted_zombies: state.adopted_zombies })
    }

    #[cfg(test)]
    pub fn reap_process(&mut self, pid: u32) -> Option<RemoveProcessResult> {
        let mut io = CollectedRemovalIo::default();
        let state = self.reap_process_with_io(pid, &mut io)?;
        Some(RemoveProcessResult { had_framebuffer_binding: state.had_framebuffer_binding,
            host_closes: io.files, host_dir_closes: io.directories, dri_effects: io.dri_effects, adopted_zombies: state.adopted_zombies })
    }

    fn remove_process_inner(
        &mut self,
        pid: u32,
        retain_limbo_leader: bool,
        io: &mut (impl ProcessRemovalIo + ?Sized),
    ) -> Option<ProcessRemovalState> {
        // PID 1 is the kernel-reserved synthetic init identity. It is outside
        // the allocatable task sequence and must remain present for the entire
        // kernel instance rather than being removed and lazily recreated.
        if pid == SYNTHETIC_INIT_PID {
            return None;
        }
        if self.processes.get(&pid)?.prepared_exec_targets.has_retiring() {
            // No HostIO exists here. Keep the actual process/OFD owner until
            // the uncertain executable close resolves; IDs are not custody.
            return None;
        }
        self.memory_groups.rollback_removed_process(pid);
        let mut removed = self.processes.remove_entry(&pid)?;
        let mut proc = removed.value_mut();
        self.gone_cpu = self.gone_cpu.saturating_add(proc.cpu.at_removal());
        crate::wait_park::retire_process(pid);
        crate::psync::retire_process(proc, i64::MIN);
        // A waiter on this child may now have no matching child (ECHILD).
        crate::wait_park::note_children_changed();
        // Whole-process teardown consumes the OFD table itself, but retry
        // bindings can also own machine-global MQ/IPC pins and SCM_RIGHTS
        // references. Drop those before the ordinary backing walk and its
        // deferred ancillary cleanup boundary.
        crate::syscalls::discard_blocking_retry_bindings_for_process_removal(&mut proc);
        unsafe { crate::pipe::global_pipe_table() }.cancel_fifo_opens_for_process(pid, |_| {});
        // A trapped process or failed launch may never execute close().
        // Retire the same kernel references as close, before discarding OFDs.
        let prepared_effect = crate::syscalls::rollback_owned_mapping_plans(&mut proc);
        proc.leave_shared_memory();
        let mut dri_effects = crate::syscalls::collect_dri_mapping_releases(core::mem::take(&mut proc.memory.dri_bindings));
        dri_effects.extend(prepared_effect);
        dri_effects.extend(crate::syscalls::collect_owned_resource_removal_effects(&mut proc));
        let dri_ofds: Vec<_> = proc.ofd_table.iter()
            .filter_map(|(idx, ofd)| ofd.dri_state.as_ref().map(|_| idx)).collect();
        for idx in dri_ofds {
            let state = proc.ofd_table.get_mut(idx).unwrap().dri_state.take();
            dri_effects.extend(crate::syscalls::collect_dri_release_effects(pid as i32, idx, state));
        }

        for effect in dri_effects { io.release_dri_effect(effect); }

        // Keep the global pipe-table borrow in a strict lexical scope. Closing
        // a final read end can drop queued SCM_RIGHTS entries, whose Drop impl
        // only appends fixed deferred metadata. The real cleanup below runs
        // after this scope ends and may safely re-enter the pipe table.
        {
            let pipe_table = unsafe { crate::pipe::global_pipe_table() };

            // Clean up pipe OFDs: decrement ref counts in the global pipe table.
            // Each OFD represents one pipe endpoint (one reader or one writer),
            // regardless of how many FDs point to it (ofd.ref_count).
            for (_ofd_idx, ofd) in proc.ofd_table.iter() {
                if ofd.file_type == FileType::Pipe && ofd.host_handle < 0 {
                    let pipe_idx = (-(ofd.host_handle + 1)) as usize;
                    if let Some(pipe) = pipe_table.get_mut(pipe_idx) {
                        if let Some(kind) = pipe.reference_kind(ofd.status_flags()) {
                            pipe.close_reference(kind);
                        }
                    }
                    pipe_table.free_if_closed(pipe_idx);
                }
            }
        }

        // Clean up PTY OFDs: decrement master/slave refcounts on PTY pairs.
        for (_ofd_idx, ofd) in proc.ofd_table.iter() {
            match ofd.file_type {
                FileType::PtyMaster => {
                    let pty_idx = ofd.host_handle as usize;
                    if let Some(pty) = crate::pty::get_pty(pty_idx) {
                        pty.close_master();
                        if !pty.is_alive() {
                            crate::pty::free_pty(pty_idx);
                        }
                    }
                }
                FileType::PtySlave => {
                    let pty_idx = ofd.host_handle as usize;
                    if let Some(pty) = crate::pty::get_pty(pty_idx) {
                        if pty.slave_refs > 0 {
                            pty.slave_refs -= 1;
                            if pty.slave_refs == 0 {
                                crate::epoll::notify(
                                    crate::epoll::Source::Pty(pty.index, true),
                                    0x10,
                                );
                            }
                        }
                        if !pty.is_alive() {
                            crate::pty::free_pty(pty_idx);
                        }
                    }
                }
                _ => {}
            }
        }

        // Drop kernel-global eventfd/timerfd/signalfd/memfd/epoll/procfs
        // backing references for every OFD the process still owns. A shared
        // epoll instance therefore outlives a process that exits while a fork
        // peer still holds a descriptor for the same open file description.
        // Normal exit closes
        // fds first; this also covers crash removal and spawn rollback.
        for (_ofd_idx, ofd) in proc.ofd_table.iter() {
            if ofd.file_type != FileType::Regular || !crate::executable_backing::is_executable_handle(ofd.host_handle) {
                crate::descriptor_backing::release_for_ofd(ofd.file_type, ofd.host_handle);
            }
        }

        // Clean up mqueue notifications for this process
        let mq_table = unsafe { crate::mqueue::global_mqueue_table() };
        mq_table.cleanup_process(pid);

        // Clean up Unix socket registry entries for this process

        // Clean up AF_INET bind table entries for sockets the process held.
        crate::socket::udp_cleanup_process(pid);
        crate::socket::udp6_cleanup_process(pid);
        crate::socket::tcp_cleanup_process(pid);
        crate::socket::tcp6_cleanup_process(pid);

        // Drop this process's PTHREAD_PROCESS_SHARED condition and barrier
        // waits. Mutexes its threads hold stay held, as POSIX's default
        // PTHREAD_MUTEX_STALLED requires (crate::pshared).
        let pshared = unsafe { crate::pshared::global_pshared_table() };
        pshared.cleanup_process(pid);

        // POSIX locks are process-owned and disappear on every exit/removal.
        // OFD/flock locks disappear only when no other machine process still
        // references that stable open-file-description identity, including a
        // descriptor currently queued in SCM_RIGHTS ancillary data.
        let mut lock_state_changed =
            self.advisory_locks.remove_process(pid).changed;
        for (_, ofd) in proc.ofd_table.iter() {
            let still_referenced = self.processes.values().any(|other| {
                other
                    .ofd_table
                    .iter()
                    .any(|(_, candidate)| candidate.ofd_id == ofd.ofd_id)
            }) || crate::ofd::has_in_flight_ofd(ofd.ofd_id);
            if !still_referenced {
                lock_state_changed |= self.advisory_locks.remove_ofd(ofd.ofd_id).changed;
            }
        }
        if lock_state_changed {
            crate::wakeup::push_advisory_lock();
        }

        // Drop SysV shared-memory attachments that were still live when the
        // process exited or was reaped.
        let ipc = unsafe { crate::ipc::global_ipc_table() };
        for mapping in &proc.memory.shm_mappings {
            let _ = ipc.shmdt(mapping.shmid, pid);
        }

        let had_framebuffer_binding = proc.fb_binding.is_some();
        let resources = ProcessRemovalResources {
            ofds: core::mem::replace(&mut proc.ofd_table, crate::ofd::OfdTable::new()),
            directories: core::mem::take(&mut proc.dir_streams),
            sockets: core::mem::replace(&mut proc.sockets, crate::socket::SocketTable::new()),
        };
        if retain_limbo_leader && proc.pgid == pid && self.group_has_member(pid) {
            *proc = Self::limbo_process_from(&mut proc);
            self.processes.publish_io(removed);
        } else {
            drop(removed);
        }
        self.prune_empty_limbo_groups();
        resources.finish(pid, had_framebuffer_binding, &mut self.advisory_locks, io);
        self.release_orphaned_ofd_locks();
        let adopted_zombies = self.reparent_children_to_init(pid).published_zombies;
        Some(ProcessRemovalState { had_framebuffer_binding, adopted_zombies })
    }

    /// Whether process group `pgid` exists in session `sid`: some live or
    /// zombie process belongs to it. A Limbo record is a reaped leader's
    /// identity, not a member, so it alone does not keep the group alive.
    pub fn process_group_in_session(&self, pgid: u32, sid: u32) -> bool {
        self.processes.values().any(|proc| {
            proc.pgid == pgid && proc.sid == sid && proc.state != ProcessState::Limbo
        })
    }

    fn group_has_member(&self, pgid: u32) -> bool {
        self.processes.iter().any(|(&pid, proc)| {
            pid != pgid && proc.pgid == pgid && proc.state != ProcessState::Limbo
        })
    }

    fn limbo_process_from(proc: &mut Process) -> Process {
        let mut limbo = Process::new_allocated_empty(AllocatedTaskId(proc.pid));
        limbo.ppid = proc.ppid;
        limbo.install_credentials(proc.credentials().clone());
        limbo.secure_exec = proc.secure_exec;
        limbo.exec_generation = proc.exec_generation;
        limbo.pgid = proc.pgid;
        limbo.sid = proc.sid;
        limbo.is_session_leader = proc.is_session_leader;
        limbo.state = ProcessState::Limbo;
        limbo.exit_status = proc.exit_status;
        limbo.exit_signal = proc.exit_signal;
        limbo.cwd = proc.cwd.clone();
        limbo.environ = core::mem::take(&mut proc.environ);
        limbo.argv = core::mem::take(&mut proc.argv);
        limbo.umask = proc.umask;
        limbo.nice = proc.nice;
        limbo.rlimits = proc.rlimits;
        limbo.thread_name = proc.thread_name;
        limbo.has_exec = proc.has_exec;

        // Limbo records must not own any resources because teardown already
        // ran for the real process.
        limbo.fd_table = crate::fd::FdTable::new();
        limbo.ofd_table = crate::ofd::OfdTable::new();
        limbo
    }

    pub fn prune_empty_limbo_groups(&mut self) {
        while let Some(pid) = self
            .processes
            .iter()
            .filter(|(pid, proc)| {
                let pid = **pid;
                proc.state == ProcessState::Limbo && proc.pgid == pid && !self.group_has_member(pid)
            })
            .map(|(pid, _)| *pid)
            .next() {
            self.processes.remove(&pid);
        }
    }

    /// Get the current pid.
    pub fn current_pid(&self) -> u32 {
        if self.has_current_tid_binding(self.current_pid) {
            self.current_pid
        } else {
            0
        }
    }

    /// Bind the current kernel/libc thread id for the next serialized dispatch.
    ///
    /// The host transports the channel-to-TID association, but it cannot mint
    /// that identity: a non-main TID must already belong to the addressed live
    /// Process. The process PID explicitly names the main thread; zero is not
    /// accepted at this host-callable boundary.
    pub fn bind_current_tid(&mut self, pid: u32, tid: u32) -> Result<(), Errno> {
        // Every bind attempt supersedes any earlier ambient authority, even
        // when validation fails. Otherwise a stale same-PID binding could
        // authorize the next mailbox after a rejected replacement attempt.
        self.clear_current_tid_binding();
        self.validate_task(pid, tid)?;
        self.current_pid = pid;
        self.current_tid = tid;
        self.current_tid_pid = pid;
        self.processes
            .get_mut(&pid)
            .expect("validated process disappeared during serialized bind")
            .blocked_retries
            .bind_task(tid);
        Ok(())
    }

    /// Validate an exact live task without installing ambient dispatch state.
    ///
    /// Host registration uses this read-only query before attaching transport
    /// metadata. Only `bind_current_tid` may create the one-shot authority used
    /// by `kernel_handle_channel`.
    pub fn validate_task(&self, pid: u32, tid: u32) -> Result<(), Errno> {
        if pid == SYNTHETIC_INIT_PID {
            return Err(Errno::ESRCH);
        }
        let process = self.processes.get(&pid).ok_or(Errno::ESRCH)?;
        if !matches!(process.state, ProcessState::Running | ProcessState::Stopped)
            || !process.is_live_explicit_tid(tid)
        {
            return Err(Errno::ESRCH);
        }
        Ok(())
    }

    /// Whether the next channel dispatch has an explicit, live task binding
    /// for exactly `pid`.
    pub fn has_current_tid_binding(&self, pid: u32) -> bool {
        if self.current_tid_pid != pid || self.current_tid == 0 {
            return false;
        }
        self.processes.get(&pid).is_some_and(|process| {
            matches!(process.state, ProcessState::Running | ProcessState::Stopped)
                && process.is_live_explicit_tid(self.current_tid)
        })
    }

    /// Consume the ambient task binding after one serialized channel call.
    /// A stale binding must never authorize a later mailbox dispatch.
    pub fn clear_current_tid_binding(&mut self) {
        if self.current_tid_pid != 0 {
            if let Some(process) = self.processes.get_mut(&self.current_tid_pid) {
                process
                    .blocked_retries
                    .clear_bound_task(self.current_tid);
            }
        }
        self.current_pid = 0;
        self.current_tid = 0;
        self.current_tid_pid = 0;
    }

    /// Set synthetic dispatch state in unit tests that exercise a standalone
    /// `Process` without installing it in the global ProcessTable.
    #[cfg(test)]
    pub fn set_current_tid_for_test(&mut self, tid: u32) {
        self.current_tid = tid;
        self.current_tid_pid = 0;
    }

    /// Get the current kernel/libc thread id (0 for main thread).
    pub fn current_tid(&self) -> u32 {
        // `current_tid_pid == 0` is reserved for isolated unit-test dispatch
        // state installed by `set_current_tid_for_test`.
        if self.current_tid_pid == 0 {
            return self.current_tid;
        }
        if self.current_tid_pid != self.current_pid {
            return 0;
        }
        let Some(process) = self.processes.get(&self.current_pid) else {
            return 0;
        };
        if matches!(process.state, ProcessState::Exited | ProcessState::Limbo) {
            return 0;
        }
        if process.is_main_thread(self.current_tid)
            || process.get_thread(self.current_tid).is_some()
        {
            self.current_tid
        } else {
            0
        }
    }

    /// Get a mutable reference to the current process.
    pub fn current_process(&mut self) -> Option<&mut Process> {
        let pid = self.current_pid;
        if !self.has_current_tid_binding(pid) {
            return None;
        }
        self.processes.get_mut(&pid)
    }

    /// Apply an ioctl for the bound task. All cross-process effects are
    /// consumed under table ownership after the caller borrow has ended.
    pub fn ioctl(
        &mut self,
        host: &mut dyn crate::process::HostIO,
        fd: i32,
        request: u32,
        buf: &mut [u8],
    ) -> Result<(), Errno> {
        let mut effects = crate::syscalls::IoctlEffects::default();
        let result = {
            let (proc, locks) = self
                .current_process_and_advisory_locks()
                .ok_or(Errno::ESRCH)?;
            if request==wasm_posix_shared::dri_owned::REQUEST {
                crate::owned_resource::request(proc, locks, host, fd, buf)
            } else {crate::syscalls::sys_ioctl_local(proc, host, fd, request, buf, &mut effects)}
        };
        if let Some(resize) = effects.terminal_resize {
            self.apply_terminal_resize(resize, host);
        }
        let (proc, locks) = self
            .current_process_and_advisory_locks()
            .ok_or(Errno::ESRCH)?;
        crate::signal::deliver_pending_signals_with_locks(proc, locks, host);
        result
    }

    /// Complete only the exact mapping that a live task reserved.
    pub fn finish_owned_mapping(&mut self,host:&mut dyn crate::process::HostIO,pid:u32,tid:u32,
        token:u32,transaction:u64,errno:u32)->Result<(),Errno> {
        self.validate_task(pid,tid)?;
        let (proc,locks)=self.task_and_advisory_locks(pid,tid).ok_or(Errno::ESRCH)?;
        crate::owned_resource::finish_mapping(proc,locks,host,tid,token,transaction,errno)
    }

    /// Route a PTY input signal to the terminal's foreground process group.
    pub fn signal_pty_foreground_group(&mut self, pgid: u32, signum: u32) {
        let mut previous = 0;
        while let Some(pid) = self.next_pid_in_group(pgid, previous) {
            previous = pid;
            let Some(proc) = self.get_mut(pid) else { continue };
            proc.raise_signal(signum);
            // A reader may be waiting on a host retry. Record a deliverable
            // default stop before the PTY ingress drains wake events, so the
            // parent's wait can finish even if the retry stays blocked.
            if let Some(tid) = proc.pick_thread_for_shared_signal(signum) {
                if proc.next_deliverable_signal(tid) == Some(signum) {
                    crate::signal::deliver_default_stop(proc, tid, signum);
                }
            }
        }
    }

    /// Put what the user typed into a terminal, through its line discipline.
    /// A character such as Ctrl-C signals the foreground process group.
    pub fn write_pty_input(&mut self, pty_idx: usize, bytes: &[u8]) -> Result<(), Errno> {
        let pty = crate::pty::get_pty(pty_idx).ok_or(Errno::ENOENT)?;
        for &byte in bytes {
            let Some(signum) = pty.process_master_input(byte) else { continue };
            if let Ok(group @ 1..) = u32::try_from(pty.terminal.foreground_pgid) {
                self.signal_pty_foreground_group(group, signum);
            }
        }
        Ok(())
    }

    /// Host terminal resize uses the same storage and group routing as ioctl.
    /// The host's rows/cols-only interface historically clears pixel sizes but
    /// signals only when the cell dimensions change; retain that contract.
    pub fn set_pty_winsize(
        &mut self,
        pty_idx: usize,
        rows: u16,
        cols: u16,
        host: &mut dyn crate::process::HostIO,
    ) -> Result<(), Errno> {
        let pty = crate::pty::get_pty(pty_idx).ok_or(Errno::ENOENT)?;
        let effect = pty.terminal.replace_winsize(crate::terminal::WinSize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        });
        if let Some(effect) = effect.filter(|effect| effect.cell_dimensions_changed) {
            self.apply_terminal_resize(effect, host);
        }
        Ok(())
    }

    fn apply_terminal_resize(
        &mut self,
        effect: crate::terminal::TerminalResizeEffect,
        host: &mut dyn crate::process::HostIO,
    ) {
        // An unclaimed terminal has no authoritative controlling session.
        // In particular, never substitute the outside ioctl setter's session.
        if effect.foreground_pgid <= 0 || effect.session_id <= 0 {
            return;
        }
        let mut generated = false;
        let mut previous = 0;
        while let Some(pid) = self.next_pid_in_group(effect.foreground_pgid as u32, previous) {
            previous = pid;
            let Some((proc, locks)) = self.process_and_advisory_locks(pid) else {
                continue;
            };
            if !proc.is_live_explicit_tid(proc.pid) || proc.sid != effect.session_id as u32 {
                continue;
            }
            let signum = wasm_posix_shared::signal::SIGWINCH;
            proc.raise_signal(signum);
            generated = true;
            if let Some(tid) = proc.pick_thread_for_shared_signal(signum) {
                let _ = crate::signal::deliver_pending_signals_for_tid_with_locks(
                    proc, locks, host, tid,
                );
            }
        }
        if generated {
            // A caught resize can interrupt a host-owned PTY read/poll even
            // without any new input bytes. Reuse the retained terminal
            // readiness notification; hosts recheck actual kernel signals.
            crate::wakeup::push_pty_readiness();
        }
    }

    /// Borrow the current process and machine-wide lock manager together.
    /// These references are safe and disjoint because they originate from
    /// separate `ProcessTable` fields.
    pub fn current_process_and_advisory_locks(
        &mut self,
    ) -> Option<(&mut Process, &mut AdvisoryLockManager)> {
        let pid = self.current_pid;
        if !self.has_current_tid_binding(pid) {
            return None;
        }
        let processes = &mut self.processes;
        let advisory_locks = &mut self.advisory_locks;
        processes
            .get_mut(&pid)
            .map(|process| (process, advisory_locks))
    }

    /// Split the live records before borrowing the caller. epoll registrations
    /// belong to OFDs and can outlive every descriptor in the waiting process.
    pub fn current_process_peers_and_locks(
        &mut self,
    ) -> Option<(&mut Process, Vec<&mut Process>, &mut AdvisoryLockManager)> {
        let pid = self.current_pid;
        if !self.has_current_tid_binding(pid) {
            return None;
        }
        let mut caller = None;
        let mut peers = Vec::new();
        self.processes.for_each_mut(|proc| {
            if proc.pid == pid {
                caller = Some(proc);
            } else {
                peers.push(proc);
            }
        });
        Some((caller?, peers, &mut self.advisory_locks))
    }

    /// Split the live records into one addressed process and its peers.
    ///
    /// Same disjointness as `current_process_peers_and_locks`, addressed by
    /// pid rather than by the channel dispatch binding. Production readiness
    /// checks reach `peers` through that channel-bound accessor; this one
    /// exists so a test can drive the same `sys_poll_with_peers` entry point
    /// without installing a dispatch binding.
    #[cfg(test)]
    pub fn process_and_peers(
        &mut self,
        pid: u32,
    ) -> Option<(&mut Process, Vec<&mut Process>)> {
        if pid == SYNTHETIC_INIT_PID {
            return None;
        }
        let mut addressed = None;
        let mut peers = Vec::new();
        self.processes.for_each_mut(|proc| {
            if proc.pid == pid {
                addressed = Some(proc);
            } else {
                peers.push(proc);
            }
        });
        Some((addressed?, peers))
    }

    /// Borrow an addressed process and the lock manager as disjoint fields.
    pub fn process_and_advisory_locks(
        &mut self,
        pid: u32,
    ) -> Option<(&mut Process, &mut AdvisoryLockManager)> {
        if pid == SYNTHETIC_INIT_PID {
            return None;
        }
        let processes = &mut self.processes;
        let advisory_locks = &mut self.advisory_locks;
        processes
            .get_mut(&pid)
            .map(|process| (process, advisory_locks))
    }

    /// Borrow an ordinary process only when `tid` names one of its exact live
    /// kernel-owned tasks. This is the mutation boundary for host operations
    /// that carry explicit `(pid, tid)` transport metadata instead of using a
    /// channel dispatch binding.
    pub fn task_and_advisory_locks(
        &mut self,
        pid: u32,
        tid: u32,
    ) -> Option<(&mut Process, &mut AdvisoryLockManager)> {
        if pid == SYNTHETIC_INIT_PID {
            return None;
        }
        let processes = &mut self.processes;
        let advisory_locks = &mut self.advisory_locks;
        let process = processes.get_mut(&pid)?;
        if !process.is_live_explicit_tid(tid) {
            return None;
        }
        Some((process, advisory_locks))
    }

    /// Release the OFD and flock locks of every open file description no
    /// process references any more, when a close asked for the check
    /// (`crate::ofd::note_possibly_orphaned_ofd_locks`). A description lives
    /// while any process's table holds it or a descriptor carrying it is
    /// queued in SCM_RIGHTS ancillary data, exactly the rule process removal
    /// applies. Publishes the advisory-lock wake if anything was released.
    pub fn release_orphaned_ofd_locks(&mut self) {
        if !crate::ofd::take_orphaned_ofd_lock_check() {
            return;
        }
        let mut live: Vec<crate::lock::OfdId> = self
            .processes
            .values()
            .flat_map(|proc| proc.ofd_table.iter().map(|(_, ofd)| ofd.ofd_id))
            .collect();
        live.sort_unstable();
        let mutation = self.advisory_locks.remove_dead_ofd_owners(|id| {
            live.binary_search(&id).is_ok() || crate::ofd::has_in_flight_ofd(id)
        });
        if mutation.may_unblock {
            crate::wakeup::push_advisory_lock();
        }
    }

    /// Read the machine lock manager: the in-thread kernel asks whether a
    /// lock request would wait before running it (`direct.rs`).
    #[cfg(any(test, feature = "direct-entry"))]
    pub fn advisory_locks(&self) -> &AdvisoryLockManager {
        &self.advisory_locks
    }

    /// Borrow the machine lock manager for resource cleanup that has no live
    /// process owner, such as a direct host-pipe operation dropping queued
    /// SCM_RIGHTS. This is crate-private so callers cannot bypass the
    /// process-and-lock paired access used by ordinary syscalls.
    pub fn advisory_locks_mut(&mut self) -> &mut AdvisoryLockManager {
        &mut self.advisory_locks
    }

    /// Get a mutable reference to a process by pid.
    pub fn get_mut(&mut self, pid: u32) -> Option<&mut Process> {
        if pid == SYNTHETIC_INIT_PID {
            return None;
        }
        self.processes.get_mut(&pid)
    }

    /// Fork a process on behalf of a kernel-validated task in that process.
    pub fn fork_process_for_caller(
        &mut self,
        parent_pid: u32,
        caller_tid: u32,
    ) -> Result<u32, Errno> {
        self.fork_process_for_caller_with_mode(
            parent_pid,
            caller_tid,
            wasm_posix_shared::fork_contract::Mode::Fork,
        )
    }

    /// Fork a process with an explicit host address-space lifetime mode.
    ///
    /// Both modes inherit identical POSIX process state. The vfork marker is
    /// kernel-internal authority that rejects creation of another process or
    /// pthread owner while the child still borrows its parent's Memory.
    pub fn fork_process_for_caller_with_mode(
        &mut self,
        parent_pid: u32,
        caller_tid: u32,
        mode: wasm_posix_shared::fork_contract::Mode,
    ) -> Result<u32, Errno> {
        let (serialized_parent, caller_blocked, caller_alt_stack, caller_handler_depth, caller_handler_frames, mut dri_mappings, memory_group) = {
            let parent = self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?;
            if parent.prepared_exec_targets.has_retiring() {
                return Err(Errno::EBUSY);
            }
            if crate::owned_resource::has_pending_mapping(parent) {return Err(Errno::EBUSY);}
            if matches!(
                parent.state,
                crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo
            ) {
                return Err(Errno::ESRCH);
            }
            if !parent.is_live_explicit_tid(caller_tid) {
                return Err(Errno::ESRCH);
            }
            let memory_group = self
                .memory_groups
                .image_group(parent_pid, parent.exec_generation);
            if memory_group.is_some() {
                if mode == wasm_posix_shared::fork_contract::Mode::Vfork {
                    return Err(Errno::EOPNOTSUPP);
                }
                self.memory_groups
                    .running_image_task(crate::memory_group::GroupExecution {
                        pid: parent_pid,
                        tid: caller_tid,
                        exec_generation: parent.exec_generation,
                    })?;
            }
            // WHY only vfork: a vfork child borrows its parked parent's
            // address space, and a second borrower of the same memory would
            // need the host to stack lifetimes it does not support. An
            // ordinary fork copies the memory into a new process, as Linux
            // does when a vfork child forks (Qt's startDetached does exactly
            // this), so it needs no borrowing.
            if parent.vfork_child && mode == wasm_posix_shared::fork_contract::Mode::Vfork {
                return Err(Errno::EAGAIN);
            }
            // A vfork child has them with its parent's memory.
            let mappings = if mode == wasm_posix_shared::fork_contract::Mode::Vfork {
                DriMappingInheritance(crate::IoBuffer::new())
            } else {
                DriMappingInheritance::acquire(parent)?
            };
            (
                serialize_fork_state_with_growing_buffer(parent)?,
                parent.blocked_for(caller_tid),
                parent.thread_signals(caller_tid).ok_or(Errno::ESRCH)?.alt_stack.clone(),
                parent.caught_handler_depth_for(caller_tid),
                parent.thread_signals(caller_tid).ok_or(Errno::ESRCH)?.handler_frames.clone(),
                mappings,
                memory_group,
            )
        };

        let slot = PreparedMapSlot::new_in(&crate::io_buffer::IO_MEMORY, 0)?;
        let child_task_id = self.allocate_task_id()?;
        let child_pid = child_task_id.as_raw();

        // Install fork state into a record whose identity capability was
        // already allocated here; the deserializer cannot select a PID.
        let mut child = Process::new_allocated_empty(child_task_id);
        crate::fork::deserialize_allocated_fork_state(&serialized_parent, &mut child)?;
        child.sockets.relink_fork_endpoints(
            &self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.sockets,
        )?;
        // The exec memory group is an attribute of the process, so a fork
        // child has the same one.
        child.exec_memory_group = self
            .processes
            .get(&parent_pid)
            .ok_or(Errno::ESRCH)?
            .exec_memory_group
            .clone();
        // WHY: bytes preserve an OfdId and scalar snapshot, not object
        // identity. Relink before publication so fork and vfork inherit the
        // parent's exact open file description instead of a matching copy.
        child.ofd_table.link_shared_states_from(
            &self
                .processes
                .get(&parent_pid)
                .ok_or(Errno::ESRCH)?
                .ofd_table,
            |bo| crate::dri::with_registry(|registry| {
                // The matching live parent handle still owns a reference.
                let before = registry.get(bo).expect("live parent GEM BO").refcount;
                assert!(before >= 2, "fork snapshot must own a duplicate GEM reference");
                assert_eq!(registry.decref(bo), Some(before - 1));
            }),
        )?;
        // Fork state carries the address layout only; each mapping's backing
        // object (what /proc/<pid>/maps names) is shared with the parent.
        child.memory.inherit_mapping_backings(
            self.processes
                .get(&parent_pid)
                .ok_or(Errno::ESRCH)?
                .memory
                .mappings(),
        );
        // Mapping authority is Rust-owned metadata, not a new fork wire field.
        // Copy its full allocator state even when every old mapping has retired.
        child.memory.inherit_exact_mapping_ids(
            &self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.memory,
        );
        child.memory.inherit_group_linear_memory(
            &self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.memory,
        )?;
        child.libraries = self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.libraries.of_child();
        // POSIX fork leaves one thread in the child, and that thread inherits
        // the mask of the task that called fork rather than the process
        // leader's mask.
        child.signals.blocked = caller_blocked;
        child.main_thread_signals.alt_stack = caller_alt_stack;
        child.caught_handler_depth = caller_handler_depth;
        // A child forked inside a handler returns from it too, and its
        // rt_sigreturn restores the mask the parent's delivery recorded.
        child.main_thread_signals.handler_frames = caller_handler_frames;
        child.vfork_child = mode == wasm_posix_shared::fork_contract::Mode::Vfork;
        child.thread_slots =
            self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.thread_slots.for_child();
        if self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.psync_admitted {
            child.admit_psync()?;
        }
        if child.vfork_child {
            self.processes.get_mut(&parent_pid).ok_or(Errno::ESRCH)?.memory.prepare_loan(parent_pid)?;
        }

        // Prepare exact B1 resources before fallible publication. Keep both
        // guards armed until the admitted process entry owns every reference.
        let owned = crate::owned_resource::prepare_fork(
            self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?, &mut child)?;
        child.fork_pipe_replay = build_fork_pipe_replay(&child)?;
        let mut entry = slot.finish(child_pid, child)?;
        let generation = entry.value().exec_generation;
        if let Some(group) = memory_group {
            self.memory_groups
                .prepare_image(group, child_pid, generation)?;
        }
        if let Err(error) = retain_inherited_resources(parent_pid, entry.value(), InheritedSockets::SharedEndpoint) {
            if memory_group.is_some() {
                self.memory_groups.rollback_removed_process(child_pid);
            }
            return Err(error);
        }
        entry.value_mut().owned_resources = owned.commit();
        if mode == wasm_posix_shared::fork_contract::Mode::Fork {
            entry.value_mut().memory.dri_bindings = dri_mappings.take();
        }

        self.processes.publish_io(entry);
        if mode == wasm_posix_shared::fork_contract::Mode::Vfork {
            // Last, because a loan to a child that was never made would not end.
            let borrowed = self.processes.get(&parent_pid).expect("the caller waits").memory.lend(child_pid);
            self.processes.get_mut(&child_pid).expect("made just now").memory = borrowed;
        }

        // Parent's fork-counter regression guardrail. The non-forking spawn
        // tests assert this stays put across a SYS_SPAWN, proving the new
        // path doesn't fall back to fork.
        if let Some(parent) = self.processes.get_mut(&parent_pid) {
            parent.increment_fork_count();
        }

        Ok(child_pid)
    }

    /// Non-forking spawn on behalf of a kernel-validated task in the parent.
    pub fn spawn_child_for_caller(
        &mut self,
        parent_pid: u32,
        caller_tid: u32,
        argv: &[&[u8]],
        envp: &[&[u8]],
        file_actions: &[crate::spawn::FileAction],
        attrs: &crate::spawn::SpawnAttrs,
        host: &mut dyn crate::process::HostIO,
    ) -> Result<u32, Errno> {
        // Snapshot inheritable parent state under an immutable borrow.
        let inherit = {
            let parent = self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?;
            if parent.prepared_exec_targets.has_retiring() {
                return Err(Errno::EBUSY);
            }
            if matches!(
                parent.state,
                crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo
            ) {
                return Err(Errno::ESRCH);
            }
            if !parent.is_live_explicit_tid(caller_tid) {
                return Err(Errno::ESRCH);
            }
            // A vfork child may spawn: spawn builds the child from a path and
            // copied arguments and never touches the caller's memory.
            // Compute the SIG_IGN-disposition bitmask for signals 1..=64.
            let mut ignored_signals: u64 = 0;
            for sig in 1u32..=64 {
                if parent.signals.get_handler(sig) == crate::signal::SignalHandler::Ignore {
                    ignored_signals |= 1u64 << (sig - 1);
                }
            }
            SpawnInheritFromParent {
                credentials: parent.credentials().clone(),
                pgid: parent.pgid,
                sid: parent.sid,
                umask: parent.umask,
                nice: parent.nice,
                rlimits: parent.rlimits,
                cwd: parent.cwd.clone(),
                blocked_signals: parent.blocked_for(caller_tid),
                ignored_signals,
                fd_table: parent.fd_table.try_clone()?,
                ofd_table: parent.ofd_table.try_clone()?,
            }
        };

        let child_argv = crate::process::ProcessStrings::copy_from(argv)?;
        let child_environment = crate::process::ProcessStrings::copy_from(envp)?;
        let slot = PreparedMapSlot::new_in(&crate::io_buffer::IO_MEMORY, 0)?;
        let child_task_id = self.allocate_task_id()?;
        let child_pid = child_task_id.as_raw();
        crate::image_build_determinism::process_created(child_pid);
        let mut child = Process::new_allocated_empty(child_task_id);

        // ── POSIX-required inheritance ─────────────────────────────────
        child.ppid = parent_pid;
        child.install_credentials(inherit.credentials);
        child.pgid = inherit.pgid; // POSIX_SPAWN_SETPGROUP may override (Task 9).
        child.sid = inherit.sid; // POSIX_SPAWN_SETSID may override (Task 9).
        child.umask = inherit.umask;
        child.nice = inherit.nice;
        child.rlimits = inherit.rlimits;
        child.cwd = inherit.cwd;

        // The new program's argv/envp come from the spawn caller.
        child.argv = child_argv;
        child.environ = child_environment;

        // Parent's fd state replaces the fresh process fd table; spawn
        // inherits the parent's open fds instead of creating new stdio.
        // The constructor-created OFDs at indices 0/1/2 are dropped here
        // without decrementing any global refcount because they never
        // bumped one.
        child.fd_table = inherit.fd_table;
        child.ofd_table = inherit.ofd_table;
        // No executable yet: a spawn child does not run its parent's image,
        // and its commit installs the target it resolved. Inheriting the
        // parent's `exe` would name a slot of the parent's description table
        // that `retain_fd_references` below drops (no descriptor names it).
        child.exe = None;
        // An inherited epoll fd keeps naming the parent's live instance: the
        // instance belongs to the epoll open file description
        // (`descriptor_backing::with_epolls`), and the inherited-resource
        // refcount pass below takes the child's reference.

        // Retry pins are kernel capabilities owned by the parent task, not
        // descriptors inherited by a new process. Rebuild local OFD counts
        // from the child's actual fd aliases before acquiring any shared
        // backing references, then keep only the socket graph those OFDs own.
        child.ofd_table.retain_fd_references(&child.fd_table)?;
        let parent_sockets = &self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.sockets;
        let socket_roots = socket_indices_named_by_live_ofds(&child.ofd_table, parent_sockets)?;
        child.sockets = parent_sockets.share_roots(&socket_roots)?;

        // A host directory iterator is process-local mutable state, not part
        // of the positive backing-handle ownership that fork/spawn refcount.
        // Cloning it here would give parent and child one host handle with
        // independent pending-record/cookie metadata, and either process
        // could close the iterator out from under the other. Preserve the
        // snapshot cookie instead; the child lazily reopens and replays to it
        // on its first getdents64 call.
        for (_, ofd) in child.ofd_table.iter_mut() {
            ofd.reset_directory_iterator_for_reopen();
        }

        // Signal state inheritance:
        //   * Blocked mask: inherited from parent unless SETSIGMASK overrides.
        //   * Handlers: parent's custom handlers reset to SIG_DFL (POSIX exec
        //     semantics); SIG_IGN dispositions are preserved across the
        //     implicit exec; SETSIGDEF (below) can force named signals back
        //     to SIG_DFL.
        child.signals.blocked = inherit.blocked_signals;
        for sig in 1u32..=64 {
            if (inherit.ignored_signals & (1u64 << (sig - 1))) != 0 {
                // SIGKILL/SIGSTOP can never be ignored, so they can't appear
                // in this mask; set_handler still rejects them — ignore Err.
                let _ = child
                    .signals
                    .set_handler(sig, crate::signal::SignalHandler::Ignore);
            }
        }

        // Apply spawn attrs in POSIX order (RESETIDS → SETSID → SETPGROUP
        // → SETSIGMASK → SETSIGDEF). All operate on local Process state
        // and are infallible; happens before file actions, before insertion.
        {
            use crate::spawn::attr_flags;
            if attrs.flags & attr_flags::RESETIDS != 0 {
                child.reset_effective_ids_to_real();
            }
            if attrs.flags & attr_flags::SETSID != 0 {
                child.sid = child.pid;
                child.pgid = child.pid;
                child.is_session_leader = true;
                // POSIX also releases the controlling tty here. The spawn
                // child starts from fresh terminal state, so there's no ctty
                // to release.
            }
            if attrs.flags & attr_flags::SETPGROUP != 0 {
                child.pgid = if attrs.pgrp == 0 {
                    child.pid
                } else {
                    attrs.pgrp as u32
                };
            }
            if attrs.flags & attr_flags::SETSIGMASK != 0 {
                child.signals.blocked = attrs.sigmask;
            }
            if attrs.flags & attr_flags::SETSIGDEF != 0 {
                for sig in 1u32..=64 {
                    if (attrs.sigdef & (1u64 << (sig - 1))) != 0 {
                        // SIGKILL/SIGSTOP set_handler rejects — ignore Err
                        // (those signals are always SIG_DFL anyway).
                        let _ = child
                            .signals
                            .set_handler(sig, crate::signal::SignalHandler::Default);
                    }
                }
            }
        }

        // Bump cross-process refcounts on the inherited fd state. The same
        // helper fork uses — this is the genuinely-shared concern.
        // The child is a real kernel process and signal target, but the
        // parent has not received a successful posix_spawn result yet. Wait
        // selection must not consume it until the host completes the exact
        // target launch transaction and publishes that result.
        child.spawn_publication_pending = true;
        // posix_spawn is fork then exec: the child is created with the
        // parent's exec memory group, and its own exec applies it.
        child.exec_memory_group = self
            .processes
            .get(&parent_pid)
            .ok_or(Errno::ESRCH)?
            .exec_memory_group
            .clone();
        let entry = slot.finish(child_pid, child)?;
        retain_inherited_resources(parent_pid, entry.value(), InheritedSockets::SharedEndpoint)?;
        self.processes.publish_io(entry);

        // Apply file actions in forward order against the child. Any failure
        // rolls back the partial child via remove_process — which runs the
        // proper exit cleanup (decrements every refcount we bumped, drops
        // any newly-opened fds, queues last-ref host net handles for close).
        if let Err(e) = self.apply_spawn_file_actions(child_pid, file_actions, host) {
            self.remove_process_with_io(child_pid, host);
            return Err(e);
        }

        Ok(child_pid)
    }

    /// Apply a list of `posix_spawn` file actions to the child process,
    /// in the order given. Each action is dispatched to the existing
    /// `sys_*` helper that takes `&mut Process`. On error, returns the
    /// errno; the caller (`spawn_child`) is responsible for cleanup.
    fn apply_spawn_file_actions(
        &mut self,
        child_pid: u32,
        file_actions: &[crate::spawn::FileAction],
        host: &mut dyn crate::process::HostIO,
    ) -> Result<(), Errno> {
        use crate::spawn::FileAction;
        for action in file_actions {
            let (child, advisory_locks) = self
                .process_and_advisory_locks(child_pid)
                .ok_or(Errno::ESRCH)?;
            match action {
                FileAction::Close { fd } => {
                    // POSIX: close errors are silently ignored for spawn.
                    let _ = crate::syscalls::sys_close_with_locks(child, advisory_locks, host, *fd);
                }
                FileAction::Dup2 { srcfd, fd } => {
                    if srcfd == fd {
                        // POSIX dup2(N,N) clears FD_CLOEXEC if N is open;
                        // EBADF otherwise.
                        let entry = child.fd_table.get_mut(*fd)?;
                        entry.fd_flags &= !wasm_posix_shared::fd_flags::FD_CLOEXEC;
                    } else {
                        let _ = crate::syscalls::sys_dup2_with_locks(
                            child,
                            advisory_locks,
                            host,
                            *srcfd,
                            *fd,
                        )?;
                    }
                }
                FileAction::Open {
                    fd,
                    path,
                    oflag,
                    mode,
                } => {
                    let opened =
                        crate::syscalls::sys_open(child, host, path, *oflag as u32, *mode)?;
                    if opened != *fd {
                        // Move opened fd to the requested target slot.
                        let r = crate::syscalls::sys_dup2_with_locks(
                            child,
                            advisory_locks,
                            host,
                            opened,
                            *fd,
                        );
                        // Always close the temporary fd, even if dup2 failed —
                        // we don't want to leak it on the error path.
                        let _ = crate::syscalls::sys_close_with_locks(
                            child,
                            advisory_locks,
                            host,
                            opened,
                        );
                        let _ = r?;
                    }
                }
                FileAction::Chdir { path } => {
                    crate::syscalls::sys_chdir(child, host, path)?;
                }
                FileAction::Fchdir { fd } => {
                    crate::syscalls::sys_fchdir(child, *fd)?;
                }
            }
        }

        // FD_CLOEXEC closure is part of the exact prepared-target commit, not
        // child construction. Keeping it there lets final-target preparation
        // observe the descriptor state produced by the one file-action pass.
        Ok(())
    }

    /// Allocate the sole machine-wide POSIX task identity.
    ///
    /// Process IDs and pthread thread IDs share this monotonically increasing
    /// namespace. IDs are never reused within a kernel instance, including
    /// after process reaping or thread exit. Exhaustion is reported instead of
    /// wrapping into reserved IDs or the negative half of the `i32` ABI.
    fn allocate_task_id(&mut self) -> Result<AllocatedTaskId, Errno> {
        let mut candidate = self.next_task_id;
        while candidate <= MAX_TASK_ID {
            let in_use = self.processes.contains_key(&candidate)
                || self
                    .processes
                    .values()
                    .any(|process| process.get_thread(candidate).is_some());
            if !in_use {
                self.next_task_id = candidate + 1;
                return Ok(AllocatedTaskId(candidate));
            }
            candidate += 1;
        }
        self.next_task_id = MAX_TASK_ID + 1;
        Err(Errno::EAGAIN)
    }

    /// Create a pthread task in an existing live process.
    pub fn create_thread(
        &mut self,
        pid: u32,
        caller_tid: u32,
        stack_ptr: usize,
        tls_ptr: usize,
        ctid_ptr: usize,
    ) -> Result<u32, Errno> {
        let (inherited_blocked, group_parent, psync_head, inherited_name) = {
            let process = self.processes.get(&pid).ok_or(Errno::ESRCH)?;
            if matches!(process.state, ProcessState::Exited | ProcessState::Limbo) {
                return Err(Errno::ESRCH);
            }
            if !process.is_live_explicit_tid(caller_tid) {
                return Err(Errno::ESRCH);
            }
            let group_parent = if self
                .memory_groups
                .image_group(pid, process.exec_generation)
                .is_some()
            {
                Some(self.memory_groups.running_image_task(
                    crate::memory_group::GroupExecution {
                        pid,
                        tid: caller_tid,
                        exec_generation: process.exec_generation,
                    },
                )?)
            } else {
                None
            };
            let psync_head = process.psync_admitted.then(crate::psync::HeldHead::try_new).transpose()?;
            // Linux's clone copies the creating task's comm.
            let name = *process.task_name(caller_tid).ok_or(Errno::ESRCH)?;
            (process.blocked_for(caller_tid), group_parent, psync_head, name)
        };
        self.processes.get_mut(&pid).ok_or(Errno::ESRCH)?.prepare_thread()?;
        let task_id = self.allocate_task_id()?;
        let tid = task_id.as_raw();
        if let Some(parent) = group_parent {
            self.memory_groups.prepare_thread(parent, tid)?;
        }
        crate::image_build_determinism::thread_created(pid, tid);
        let process = self.processes.get_mut(&pid).ok_or(Errno::ESRCH)?;
        let thread_info = process.add_allocated_thread(task_id, ctid_ptr, stack_ptr, tls_ptr, psync_head);
        thread_info.signals.blocked = inherited_blocked;
        thread_info.name = inherited_name;
        Ok(tid)
    }

    /// Get a reference to a process by pid.
    pub fn get(&self, pid: u32) -> Option<&Process> {
        self.processes.get(&pid)
    }

    /// Identify the exact image a host registration is about to publish.
    /// Pending spawn children must register before publication, while a limbo
    /// group identity no longer owns any executable image or host registration.
    pub fn exec_generation(&self, pid: u32) -> Result<u64, Errno> {
        self.processes
            .get(&pid)
            .filter(|process| process.state != ProcessState::Limbo)
            .map(|process| process.exec_generation)
            .ok_or(Errno::ESRCH)
    }

    /// Decide what a request published on a channel of image `generation`
    /// of `pid` means now.
    ///
    /// Exec keeps the pid and starts a new image generation. The old
    /// image's threads keep running until each next enters the kernel, so
    /// a request can arrive from the old image after the commit, not only
    /// from threads already blocked at it. No such request may run against
    /// the new image. Every one gets the answer a Linux thread gets when
    /// another thread of its process execs: the thread ends.
    pub fn image_request(&self, pid: u32, generation: u64) -> Result<ImageRequest, Errno> {
        let current = self.exec_generation(pid)?;
        match generation.cmp(&current) {
            core::cmp::Ordering::Equal => Ok(ImageRequest::Current),
            core::cmp::Ordering::Less => Ok(ImageRequest::ExecRetired),
            core::cmp::Ordering::Greater => Err(Errno::ESRCH),
        }
    }

    /// Iterate live, ordinary processes from newest to oldest identity.
    ///
    /// Keeping lifecycle filtering here prevents kernel subsystems from
    /// treating the immutable synthetic init record or retained exited records
    /// as runnable processes while scanning machine-wide state.
    pub fn live_processes_descending(&self) -> impl Iterator<Item = (u32, &Process)> {
        let mut upper: Option<u32> = None;
        core::iter::from_fn(move || {
            let (pid, process) = match upper {
                Some(bound) => self.processes.at_or_before(&bound.checked_sub(1)?),
                None => self.processes.last_key_value(),
            }?;
            upper = Some(*pid);
            Some((*pid, process))
        }).filter_map(|(pid, process)| {
            if pid == SYNTHETIC_INIT_PID
                || matches!(process.state, ProcessState::Exited | ProcessState::Limbo)
            {
                None
            } else {
                Some((pid, process))
            }
        })
    }

    /// Find the process record that owns a retained Linux-style task ID.
    ///
    /// A process leader's TID is its PID; pthread TIDs live in the owning
    /// Process record. Exited leaders remain addressable until reaped, while a
    /// Limbo record is only an internal process-group/session placeholder.
    pub fn get_process_containing_task(&self, tid: u32) -> Option<&Process> {
        if tid == SYNTHETIC_INIT_PID {
            return None;
        }
        if let Some(leader) = self
            .processes
            .get(&tid)
            .filter(|process| process.state != ProcessState::Limbo)
        {
            return Some(leader);
        }

        self.processes.values().find(|process| {
            matches!(process.state, ProcessState::Running | ProcessState::Stopped)
                && process.get_thread(tid).is_some()
        })
    }

    /// Whether this kernel has ever allocated a user task identity (process or
    /// thread), whether or not it still exists. Used to refuse boot-time-only
    /// configuration once any guest has run.
    pub fn has_allocated_user_tasks(&self) -> bool {
        self.next_task_id != FIRST_TASK_ID
    }

    /// Collect every retained PID, including internal limbo identities.
    #[cfg(test)]
    pub fn all_pids(&self) -> Vec<u32> {
        self.processes.keys().copied().collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Process> {
        self.processes.values()
    }

    pub(crate) fn gone_cpu(&self) -> crate::cpu_time::CpuTime {
        self.gone_cpu
    }

    pub(crate) fn program_memory_pages(&self) -> Option<(u64, u64)> {
        self.program_control.memory_pages()
    }

    /// The newest process or thread ID.
    pub(crate) fn last_task_id(&self) -> u32 {
        self.next_task_id - 1
    }

    /// How many processes and threads there have been.
    pub(crate) fn tasks_started(&self) -> u32 {
        self.next_task_id - FIRST_TASK_ID
    }

    /// Collect PIDs that should be visible through procfs.
    ///
    /// Exited processes remain visible as zombies until their parent reaps
    /// them. Limbo entries are already reaped and retained only as internal
    /// process-group/session identities, so exposing them as `/proc/<pid>`
    /// would resurrect a process that no longer exists.
    pub fn procfs_pids(&self) -> Result<crate::IoBuffer<u32>, Errno> {
        let count = self.processes.values().filter(|proc| proc.state != ProcessState::Limbo).count();
        let mut pids = crate::IoBuffer::try_with_capacity(count)?;
        for (&pid, proc) in &self.processes {
            if proc.state != ProcessState::Limbo { pids.push(pid); }
        }
        Ok(pids)
    }

    pub fn next_pid_in_group(&self, pgid: u32, after: u32) -> Option<u32> {
        let mut cursor = after;
        loop {
            let (&pid, process) = self.processes.next_after(&cursor)?;
            cursor = pid;
            if process.pgid == pgid && process.state != ProcessState::Limbo { return Some(pid); }
        }
    }

    /// Return the host-visible parent pid for a process. An unpublished spawn
    /// child is hidden so an early signal-exit finalizer cannot emit SIGCHLD
    /// before the parent receives the successful spawn result. A Limbo
    /// record is an already-reaped group identity, not a process, so it has
    /// no parent to notify.
    pub fn parent_pid(&self, pid: u32) -> Option<u32> {
        self.processes
            .get(&pid)
            .filter(|proc| !proc.spawn_publication_pending && proc.state != ProcessState::Limbo)
            .map(|proc| proc.ppid)
    }

    /// Whether the host has already acknowledged this process's exit.
    /// Keep this authority with the zombie rather than accumulating host PID
    /// tombstones after the last execution image and transport have retired.
    pub fn process_exit_published(&self, pid: u32) -> Result<bool, Errno> {
        let process = self.processes.get(&pid).ok_or(Errno::ESRCH)?;
        if process.state == ProcessState::Limbo {
            return Err(Errno::ESRCH);
        }
        Ok(process.exit_published)
    }

    /// Publish one pending spawn child to its exact parent.
    ///
    /// The result deliberately mirrors `kernel_get_process_exit_signal`: `-1`
    /// means the child is live, `0` is a normal zombie, and a positive value
    /// is the terminating signal. The caller can therefore publish the spawn
    /// result before waking waiters without conflating a live child with the
    /// `-ESRCH` absence error.
    pub fn publish_spawn_child(
        &mut self,
        parent_pid: u32,
        child_pid: u32,
    ) -> Result<i32, Errno> {
        let parent_accepts_publication = self
            .processes
            .get(&parent_pid)
            .is_some_and(|parent| {
                matches!(parent.state, ProcessState::Running | ProcessState::Stopped)
            });
        let child = self.processes.get_mut(&child_pid).ok_or(Errno::ESRCH)?;
        if child.ppid != parent_pid {
            return Err(Errno::ESRCH);
        }
        if !child.spawn_publication_pending {
            return Err(Errno::EINVAL);
        }
        if child.state == ProcessState::Limbo {
            return Err(Errno::ESRCH);
        }
        if !parent_accepts_publication {
            // The exact unpublished child still exists and must be removed by
            // the host's ordinary rollback seam. Distinguish that ownership
            // from ESRCH, which means there is no exact child left to remove.
            return Err(Errno::ECHILD);
        }
        child.spawn_publication_pending = false;
        // Its status (it may already have exited) is now waitable.
        crate::wait_park::note_children_changed();
        Ok(if child.state == ProcessState::Exited {
            child.exit_signal as i32
        } else {
            -1
        })
    }

    /// Pick the process/fd that should receive the next host-bridged TCP
    /// connection for `port`.
    ///
    /// JS still owns the actual `net.Server`/service-worker bridge, but the
    /// process table owns which live process currently has an inherited
    /// listening socket. When children inherited a listener through fork,
    /// prefer them over the original parent just as the previous host-side
    /// policy did.
    pub fn pick_tcp_listener_target(
        &mut self,
        port: u16,
        exclude_pid: u32,
    ) -> Result<Option<(u32, i32)>, Errno> {
        let mut all_count = 0;
        let mut child_count = 0;
        for (pid, _) in self.tcp_listener_targets(port, exclude_pid) {
            all_count += 1;
            if self.processes.get(&pid).is_some_and(|process| process.ppid > 0) {
                child_count += 1;
            }
        }
        let count = if child_count != 0 { child_count } else { all_count };
        if count == 0 {
            self.tcp_listener_rr.remove(&port);
            return Ok(None);
        }
        let index = self.tcp_listener_rr.get(&port).copied().unwrap_or(0) % count;
        let target = self.tcp_listener_targets(port, exclude_pid)
            .filter(|(pid, _)| child_count == 0 || self.processes.get(pid).is_some_and(|process| process.ppid > 0))
            .nth(index).expect("counted listener target disappeared");
        if let Some(cursor) = self.tcp_listener_rr.get_mut(&port) {
            *cursor = index + 1;
        } else {
            self.tcp_listener_rr.try_insert_io(port, index + 1)?;
        }
        Ok(Some(target))
    }

    /// Put a connection from outside in the accept queue of the listening
    /// socket at `fd`. Any process that shares the listener may accept it.
    ///
    /// Returns the pipe that carries what the outside sends; the next index is
    /// the pipe that carries the answers.
    pub fn inject_connection(
        &mut self,
        pid: u32,
        fd: i32,
        (peer_addr, peer_port): ([u8; 4], u16),
        local_addr: [u8; 4],
    ) -> Result<usize, Errno> {
        let process = self.processes.get(&pid).ok_or(Errno::ESRCH)?;
        let ofd = process.fd_table.get(fd)?.ofd_ref.0;
        let ofd = process.ofd_table.get(ofd).ok_or(Errno::EBADF)?;
        if ofd.file_type != FileType::Socket {
            return Err(Errno::ENOTSOCK);
        }
        let listener = process.sockets.get((-(ofd.host_handle + 1)) as usize).ok_or(Errno::EBADF)?;
        if listener.state != SocketState::Listening {
            return Err(Errno::EINVAL);
        }
        // The accepted socket inherits the listener's linger, and its close can't
        // wait for the host's queue yet. Leave the accept queue untouched.
        if listener.linger_onoff != 0 && listener.linger_seconds != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let backlog = listener.shared_backlog_idx.ok_or(Errno::EINVAL)?;
        let accept_wake = listener.accept_wake_idx;

        // SAFETY: the kernel is entered by one caller at a time.
        let backlogs = unsafe { crate::socket::shared_listener_backlog_table() };
        backlogs.prepare_push(backlog)?;
        // SAFETY: as above.
        let pipes = unsafe { crate::pipe::global_pipe_table() };
        let (recv_pipe_idx, send_pipe_idx) = pipes.alloc_tcp_pair(crate::pipe::DEFAULT_PIPE_CAPACITY)?;
        let connection = crate::socket::PendingConnection {
            local_addr,
            peer_addr,
            peer_addr6: [0; 16],
            peer_is_ipv6: false,
            peer_port,
            peer_cred: None,
            recv_pipe_idx,
            send_pipe_idx,
            host_connection_id: pipes.get(recv_pipe_idx).unwrap().tcp_connection_id(),
        };
        if !backlogs.publish_prepared(backlog, connection) {
            pipes.discard_unclaimed(recv_pipe_idx);
            pipes.discard_unclaimed(send_pipe_idx);
            return Err(Errno::EBADF);
        }
        if let Some(idx) = accept_wake {
            crate::wakeup::push_accept(idx);
        }
        Ok(recv_pipe_idx)
    }

    /// Where servers listen for IPv4 clients, each with one process that does. One that listens on every IPv6
    /// address takes them, too, unless it asked not to.
    pub fn tcp_listening(&self) -> Vec<(u32, crate::session::wire::Endpoint)> {
        use crate::socket::SocketDomain;
        let mut found = Vec::new();
        for (&pid, process) in self.processes.iter().filter(|(_, process)| process.state == ProcessState::Running) {
            for index in 0..process.sockets.len() {
                let Some(socket) = process.sockets.get(index) else { continue };
                if socket.state != SocketState::Listening {
                    continue;
                }
                let address = match socket.domain {
                    SocketDomain::Inet => socket.bind_addr,
                    SocketDomain::Inet6 if crate::syscalls::takes_ipv4(&socket) => [0; 4],
                    _ => continue,
                };
                let endpoint = crate::session::wire::Endpoint { address, port: socket.bind_port };
                if !found.iter().any(|(_, known)| *known == endpoint) {
                    found.push((pid, endpoint));
                }
            }
        }
        found
    }

    fn tcp_listener_targets(&self, port: u16, exclude_pid: u32) -> impl Iterator<Item = (u32, i32)> + '_ {
        self.processes.iter().filter_map(move |(&pid, process)| {
            (pid != exclude_pid && process.state == ProcessState::Running).then_some((pid, process))
        }).flat_map(move |(pid, process)| {
            process.fd_table.iter().filter_map(move |(fd, entry)| {
                let ofd = process.ofd_table.get(entry.ofd_ref.0)?;
                if ofd.file_type != FileType::Socket || ofd.host_handle >= 0 { return None; }
                let socket_index = (-(ofd.host_handle + 1)) as usize;
                let socket = process.sockets.get(socket_index)?;
                (socket.state == SocketState::Listening && socket.bind_port == port).then_some((pid, fd))
            })
        })
    }

    /// Select the latest status-information record for a direct child.
    /// Nonmatching masks and WNOWAIT leave that single record untouched.
    pub fn poll_wait_event(
        &mut self,
        parent_pid: u32,
        target_pid: i32,
        event_mask: u32,
        flags: u32,
    ) -> Result<Option<(u32, ChildWaitEvent)>, Errno> {
        use wasm_posix_shared::wait::{EVENT_CONTINUED, EVENT_EXITED, EVENT_STOPPED, WNOWAIT};

        let valid_events = EVENT_EXITED | EVENT_STOPPED | EVENT_CONTINUED;
        if event_mask == 0 || event_mask & !valid_events != 0 || flags & !WNOWAIT != 0 {
            return Err(Errno::EINVAL);
        }

        let parent_pgid = self.processes.get(&parent_pid).ok_or(Errno::ESRCH)?.pgid;
        let mut saw_matching_child = false;
        let mut selected = None;

        for (&child_pid, child) in &self.processes {
            if child_pid == SYNTHETIC_INIT_PID
                || child.ppid != parent_pid
                || child.state == ProcessState::Limbo
            {
                continue;
            }
            if !Self::child_matches_wait_target(child_pid, child, target_pid, parent_pgid) {
                continue;
            }
            saw_matching_child = true;

            // The pending child is real enough to keep a blocking waiter
            // parked, but neither WNOHANG nor a queued waiter may observe or
            // consume its status before posix_spawn publishes the PID/result.
            if child.spawn_publication_pending {
                continue;
            }

            let Some(event) = child.wait_event else {
                continue;
            };
            if event.event_mask & event_mask == 0 {
                continue;
            }
            selected = Some((child_pid, event));
            break;
        }
        if let Some((child_pid, event)) = selected {
            if flags & WNOWAIT == 0 {
                self.processes.get_mut(&child_pid).expect("selected wait child disappeared").wait_event = None;
                // Reaping a child adds its CPU time to the parent's
                // RUSAGE_CHILDREN and tms_c*, as on Linux.
                if event.event_mask == EVENT_EXITED {
                    if let Some(parent) = self.processes.get_mut(&parent_pid) {
                        let child = crate::cpu_time::CpuTime::from_rusage(&event.rusage);
                        parent.cpu.children = parent.cpu.children.saturating_add(child);
                    }
                }
            }
            return Ok(Some((child_pid, event)));
        }

        if saw_matching_child {
            Ok(None)
        } else {
            Err(Errno::ECHILD)
        }
    }

    /// True when `child_pid` is an exited direct child of `parent_pid`.
    pub fn is_exited_child_of(&self, parent_pid: u32, child_pid: u32) -> bool {
        self.processes
            .get(&child_pid)
            .map(|child| {
                child.ppid == parent_pid
                    && !child.spawn_publication_pending
                    && child.state == ProcessState::Exited
            })
            .unwrap_or(false)
    }

    /// The processes of `family` that are left, in an order in which they can be
    /// reaped: children before their parents. `EBUSY` if one has not ended, and
    /// `ECHILD` if one has a parent outside the family, who may still wait for it.
    pub fn reapable_family(&self, family: &[u32]) -> Result<Vec<u32>, Errno> {
        let mut left = Vec::new();
        for &pid in family {
            let Some(process) = self.processes.get(&pid).filter(|process| process.state != ProcessState::Limbo) else {
                continue;
            };
            if process.state != ProcessState::Exited {
                return Err(Errno::EBUSY);
            }
            if process.ppid != 0 && !family.contains(&process.ppid) {
                return Err(Errno::ECHILD);
            }
            left.push(pid);
        }
        // A child is made after its parent, so it has a higher number.
        left.sort_unstable_by(|a, b| b.cmp(a));
        Ok(left)
    }

    /// Apply every queued exit, and every lost terminal, to the rest of the
    /// process table.
    ///
    /// POSIX gives every child of a terminated process a new parent, the
    /// implementation-defined system process. Kandelo uses synthetic init
    /// (PID 1), so this happens at the Exited transition, not when the host
    /// later notices the exit. Init runs no wait loop, so the kernel reaps
    /// on its behalf. An adopted zombie whose exit the host has already
    /// published is reaped here. Any other adopted child is reaped when its
    /// own exit is published (`publish_process_exit`).
    ///
    /// When an exit leaves a process group newly orphaned and that group has
    /// a stopped member, every member receives SIGHUP and then SIGCONT. This
    /// follows Linux's `exit_notify()` order: each reparented child's group
    /// is checked first, then the exiting process's own group. A member that
    /// the default SIGHUP action terminates queues its own exit, which this
    /// same call applies.
    ///
    /// When the leader of a session ends, the session loses its terminal, and
    /// the terminal's foreground process group receives SIGHUP. When the
    /// terminal goes first, the leader receives SIGHUP, and SIGCONT so that a
    /// stopped one hears it.
    pub fn apply_pending_exits(
        &mut self,
        host: &mut dyn crate::process::HostIO,
    ) -> ExitApplication {
        let mut application = ExitApplication {
            reaped: Vec::new(),
            signaled: Vec::new(),
        };
        loop {
            let (exits, hangups) = (take_pending_exits(), take_pending_hangups());
            if exits.is_empty() && hangups.is_empty() {
                return application;
            }
            for leader in hangups {
                if self.get(leader).is_some_and(|process| process.sid == leader) {
                    self.send_from_kernel(leader, wasm_posix_shared::signal::SIGHUP, host);
                    self.send_from_kernel(leader, wasm_posix_shared::signal::SIGCONT, host);
                }
            }
            for pid in exits {
                self.apply_exit(pid, host, &mut application);
            }
        }
    }

    fn apply_exit(
        &mut self,
        pid: u32,
        host: &mut dyn crate::process::HostIO,
        application: &mut ExitApplication,
    ) {
        // A record removed before its exit was applied already gave its
        // children to init in `remove_process_inner`.
        let Some(process) = self.processes.get(&pid) else {
            return;
        };
        if pid == SYNTHETIC_INIT_PID || process.state != ProcessState::Exited {
            return;
        }
        let (pgid, sid, ppid) = (process.pgid, process.sid, process.ppid);
        let generation = process.exec_generation;
        self.note_group_completion_process_exit(pid, generation);

        let adoption = self.reparent_children_to_init(pid);

        let mut orphaned_groups: Vec<u32> = Vec::new();
        // A reparented child's group loses its link if this process was its
        // only member's parent outside the group within the same session.
        for &(child_pgid, child_sid) in &adoption.child_groups {
            if child_pgid != pgid
                && child_sid == sid
                && !orphaned_groups.contains(&child_pgid)
                && self.is_orphaned_group_with_stopped_member(child_pgid)
            {
                orphaned_groups.push(child_pgid);
            }
        }
        // This process's own group loses its link if this process was it.
        let parent_was_link = self
            .live_parent(ppid)
            .is_some_and(|parent| parent.pgid != pgid && parent.sid == sid);
        if parent_was_link
            && !orphaned_groups.contains(&pgid)
            && self.is_orphaned_group_with_stopped_member(pgid)
        {
            orphaned_groups.push(pgid);
        }
        if sid == pid {
            let mut foreground = Vec::new();
            crate::pty::session_ended(pid, |group| foreground.push(group));
            for group in foreground {
                let mut previous = 0;
                while let Some(member) = self.next_pid_in_group(group, previous) {
                    previous = member;
                    if self.get(member).is_some_and(|process| process.sid == sid) {
                        self.send_from_kernel(member, wasm_posix_shared::signal::SIGHUP, host);
                    }
                }
            }
        }
        for &group in &orphaned_groups {
            application
                .signaled
                .extend(self.signal_orphaned_group(group, host));
        }

        for zombie in adoption.published_zombies {
            if let Some(reap) = self.reap_for_init_with_io(zombie, host) {
                application.reaped.push(reap);
            }
        }
    }

    /// Record that the host has observed `pid`'s exit and begun retiring its
    /// workers.
    ///
    /// Until then the host still needs the zombie record to discover the
    /// death, so synthetic init reaps a child only after this point. If init
    /// is already `pid`'s parent, it reaps `pid` now. Only the first
    /// publication has effects. A live process has no exit to publish, so
    /// it fails with `EINVAL`; an absent or reaped one fails with `ESRCH`.
    #[cfg(test)]
    pub fn publish_process_exit(&mut self, pid: u32) -> Result<ProcessExitPublication, Errno> {
        self.publish_process_exit_with_io(pid, &mut crate::process::test_host::NoopHost)
    }

    pub fn publish_process_exit_with_io(&mut self, pid: u32, io: &mut (impl ProcessRemovalIo + ?Sized)) -> Result<ProcessExitPublication, Errno> {
        if pid == SYNTHETIC_INIT_PID {
            return Err(Errno::EINVAL);
        }
        let process = self.processes.get_mut(&pid).ok_or(Errno::ESRCH)?;
        match process.state {
            ProcessState::Exited => {}
            ProcessState::Limbo => return Err(Errno::ESRCH),
            ProcessState::Running | ProcessState::Stopped => return Err(Errno::EINVAL),
        }
        if process.exit_published {
            return Ok(ProcessExitPublication { reaped_by_init: None });
        }
        process.exit_published = true;
        let reaped_by_init = if process.ppid == SYNTHETIC_INIT_PID {
            self.reap_for_init_with_io(pid, io)
        } else {
            None
        };
        Ok(ProcessExitPublication { reaped_by_init })
    }

    /// Reap an exited child of synthetic init, keeping how it ended.
    pub fn reap_for_init_with_io(&mut self, pid: u32, io: &mut (impl ProcessRemovalIo + ?Sized)) -> Option<InitReap> {
        let process = self.processes.get(&pid)?;
        if process.ppid != SYNTHETIC_INIT_PID || process.state != ProcessState::Exited {
            return None;
        }
        let (exit_status, exit_signal) = (process.exit_status, process.exit_signal);
        let removal = self.reap_process_with_io(pid, io)?;
        Some(InitReap {
            pid,
            exit_status,
            exit_signal,
            removal,
        })
    }

    /// Give every child of `parent_pid` to synthetic init.
    ///
    /// A `posix_spawn` child whose publication is still pending is skipped:
    /// it is not yet part of any waitable child set, and the host's spawn
    /// rollback must still find it under its exact parent.
    fn reparent_children_to_init(&mut self, parent_pid: u32) -> Reparenting {
        let mut reparenting = Reparenting {
            published_zombies: Vec::new(),
            child_groups: Vec::new(),
        };
        if parent_pid == SYNTHETIC_INIT_PID {
            return reparenting;
        }
        self.processes.for_each_mut(|child| {
            let child_pid = child.pid;
            if child_pid == SYNTHETIC_INIT_PID
                || child.ppid != parent_pid
                || child.spawn_publication_pending
            {
                return;
            }
            child.ppid = SYNTHETIC_INIT_PID;
            match child.state {
                ProcessState::Running | ProcessState::Stopped => {
                    reparenting.child_groups.push((child.pgid, child.sid));
                }
                ProcessState::Exited => {
                    reparenting.child_groups.push((child.pgid, child.sid));
                    if child.exit_published {
                        reparenting.published_zombies.push(child_pid);
                    }
                }
                ProcessState::Limbo => {}
            }
        });
        reparenting
    }

    /// The parent process that can link a group to its session: a live
    /// ordinary process. Synthetic init and the host-parent sentinel
    /// (`ppid == 0`) never count, matching Linux's exclusion of init.
    fn live_parent(&self, ppid: u32) -> Option<&Process> {
        if ppid == 0 || ppid == SYNTHETIC_INIT_PID {
            return None;
        }
        self.processes
            .get(&ppid)
            .filter(|parent| matches!(parent.state, ProcessState::Running | ProcessState::Stopped))
    }

    /// POSIX orphaned process group: no live member has a parent in a
    /// different group of the same session. Only such a group with a stopped
    /// member must be sent SIGHUP and SIGCONT.
    fn is_orphaned_group_with_stopped_member(&self, pgid: u32) -> bool {
        let mut has_stopped_member = false;
        for (&pid, member) in &self.processes {
            if pid == SYNTHETIC_INIT_PID
                || member.pgid != pgid
                || !matches!(member.state, ProcessState::Running | ProcessState::Stopped)
            {
                continue;
            }
            has_stopped_member |= member.state == ProcessState::Stopped;
            let linked = self
                .live_parent(member.ppid)
                .is_some_and(|parent| parent.pgid != pgid && parent.sid == member.sid);
            if linked {
                return false;
            }
        }
        has_stopped_member
    }

    /// Send SIGHUP and then SIGCONT to every live member of `pgid`, as a
    /// kernel-originated group signal. SIGCONT resumes stopped members at
    /// generation; a member whose SIGHUP disposition is the default then
    /// terminates. Returns the members that received SIGHUP.
    fn signal_orphaned_group(
        &mut self,
        pgid: u32,
        host: &mut dyn crate::process::HostIO,
    ) -> Vec<u32> {
        use wasm_posix_shared::signal::{SIGCONT, SIGHUP};

        let mut signaled = Vec::new();
        for signum in [SIGHUP, SIGCONT] {
            let mut previous = 0;
            while let Some(member) = self.next_pid_in_group(pgid, previous) {
                previous = member;
                if self.send_from_kernel(member, signum, host) && signum == SIGHUP {
                    signaled.push(member);
                }
            }
        }
        signaled
    }

    /// Send `signum` to process `pid` as the kernel itself. Returns whether the
    /// process is one that can get signals.
    fn send_from_kernel(&mut self, pid: u32, signum: u32, host: &mut dyn crate::process::HostIO) -> bool {
        if pid == SYNTHETIC_INIT_PID {
            return false;
        }
        let Some((process, locks)) = self.process_and_advisory_locks(pid) else {
            return false;
        };
        if !process.is_live_explicit_tid(process.pid) {
            return false;
        }
        process.raise_signal(signum);
        if let Some(tid) = process.pick_thread_for_shared_signal(signum) {
            let _ = crate::signal::deliver_pending_signals_for_tid_with_locks(process, locks, host, tid);
        }
        true
    }

    fn child_matches_wait_target(
        child_pid: u32,
        child: &Process,
        target_pid: i32,
        parent_pgid: u32,
    ) -> bool {
        if target_pid > 0 {
            return child_pid == target_pid as u32;
        }
        if target_pid == -1 {
            return true;
        }
        if target_pid == 0 {
            return child.pgid == parent_pgid;
        }
        let Some(target_pgid) = target_pid.checked_neg().map(|pid| pid as u32) else {
            return false;
        };
        child.pgid == target_pgid
    }
}

/// Run `f` over every live process. The audio period tick and the evdev
/// fan-out both need to reach each process's OFD table from outside a
/// syscall, where no `&mut Process` is in scope.
pub fn with_processes<F>(f: F)
where
    F: FnMut(&mut Process),
{
    let table = unsafe { &mut *GLOBAL_PROCESS_TABLE.0.get() };
    table.processes.for_each_mut(f);
}

#[cfg(test)]
mod wait_tests {
    use super::*;

    #[test]
    fn spawn_inherits_credentials_as_one_complete_process_record() {
        use crate::credentials::Credentials;
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let credentials = Credentials {
            ruid: 1000,
            euid: 2000,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[7000, 8000]).unwrap(),
        };
        table
            .get_mut(parent_pid)
            .unwrap()
            .install_credentials(credentials.clone());

        let mut host = NoopHost;
        let spawn_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        assert_eq!(table.get(spawn_pid).unwrap().credentials(), &credentials);
    }

    /// A posix_spawn child does not run its parent's image, so it must not
    /// keep the parent's executable (`Process::exe`). The child's copy of the
    /// parent's description table keeps only what its descriptors name, so an
    /// inherited `exe` would name a slot that no longer holds that
    /// description; the spawn commit's release of it then hit whatever
    /// description reused the slot, and a later `fork` of the child failed
    /// `EBADF` (a shell started by PHP's `system()` could not fork).
    #[test]
    fn spawn_child_does_not_inherit_the_parents_executable() {
        use crate::ofd::FileType;
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        {
            let parent = table.get_mut(parent_pid).unwrap();
            let idx = parent.ofd_table.create(
                FileType::Regular,
                wasm_posix_shared::flags::O_RDONLY,
                -20,
                b"/usr/bin/php".to_vec(),
            );
            parent.exe = Some(crate::fd::OpenFileDescRef(idx));
        }
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/sh".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        let child = table.get(child_pid).unwrap();
        if let Some(exe) = child.exe {
            assert!(
                child.ofd_table.get(exe.0).is_some(),
                "the child's executable names a description it does not hold"
            );
        }
        assert!(child.exe.is_none(), "the spawn commit installs the child's own executable");
    }

    /// posix_spawn inherits open fds, epoll fds included: the child's
    /// inherited epoll fd must name a live instance with the parent's
    /// registrations, not an instance that no longer exists (EBADF).
    #[test]
    fn spawn_inherits_epoll_instances() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let (rfd, epfd) = {
            let parent = table.get_mut(parent_pid).unwrap();
            let (rfd, _wfd) = crate::syscalls::sys_pipe2(parent, 0).unwrap();
            let epfd = crate::syscalls::sys_epoll_create1(parent, 0).unwrap();
            crate::syscalls::sys_epoll_ctl(parent, epfd, 1, rfd, 0x001, 9).unwrap();
            (rfd, epfd)
        };

        let mut host = NoopHost;
        let spawn_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        let child = table.get_mut(spawn_pid).unwrap();
        assert_eq!(crate::syscalls::epoll_watched_fd(child, 0), Some(rfd));
        // The inherited instance is manageable in the child.
        crate::syscalls::sys_epoll_ctl(child, epfd, 2, rfd, 0, 0).unwrap();
        assert_eq!(crate::syscalls::epoll_watched_fd(child, 0), None);
    }

    #[test]
    fn spawn_resetids_changes_only_effective_ids_before_child_publication() {
        use crate::credentials::Credentials;
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let parent_credentials = Credentials {
            ruid: 1000,
            euid: 2000,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[7000, 8000]).unwrap(),
        };
        table
            .get_mut(parent_pid)
            .unwrap()
            .install_credentials(parent_credentials.clone());

        let attrs = SpawnAttrs {
            flags: wasm_posix_shared::spawn_contract::ATTR_RESETIDS,
            pgrp: 0,
            sigdef: 0,
            sigmask: 0,
        };
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &attrs,
                &mut host,
            )
            .unwrap();

        let child = table.get(child_pid).unwrap();
        assert_eq!(
            (
                child.real_uid(),
                child.effective_uid(),
                child.saved_uid(),
                child.real_gid(),
                child.effective_gid(),
                child.saved_gid(),
            ),
            (1000, 1000, 3000, 4000, 4000, 6000),
        );
        assert_eq!(child.supplementary_groups(), &[7000, 8000]);
        assert_eq!(
            table.get(parent_pid).unwrap().credentials(),
            &parent_credentials,
            "spawn attributes must never mutate the parent credential record",
        );
    }

    #[test]
    fn task_ids_are_shared_by_create_clone_fork_and_spawn() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let tid = table
            .create_thread(parent_pid, parent_pid, 0x1000, 0, 0)
            .unwrap();
        let fork_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();
        let mut host = NoopHost;
        let spawn_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        let top_level_pid = table.create_process().unwrap();

        assert_eq!(
            [parent_pid, tid, fork_pid, spawn_pid, top_level_pid],
            [100, 101, 102, 103, 104]
        );
        for pid in [parent_pid, fork_pid, spawn_pid, top_level_pid] {
            assert_eq!(
                table.get(pid).unwrap().pid,
                pid,
                "ProcessTable key and immutable process identity diverged"
            );
        }
        assert_eq!(
            table.get(parent_pid).unwrap().get_thread(tid).unwrap().tid,
            tid
        );
        assert_eq!(table.get(fork_pid).unwrap().ppid, parent_pid);
        assert_eq!(table.get(spawn_pid).unwrap().ppid, parent_pid);
    }

    fn host_stdin_pipe_fixture() -> (ProcessTable, u32, usize) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let mut host = crate::process::test_host::NoopHost;
        let pipe_idx = table.install_host_stdin_pipe(pid, &mut host).unwrap();
        (table, pid, pipe_idx)
    }

    fn host_stdin_write(pipe_idx: usize, bytes: &[u8]) {
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(pipe_idx).unwrap();
        assert_eq!(pipe.write(bytes), bytes.len());
    }

    #[test]
    fn host_stdin_refusal_preserves_old_fd_and_reclaims_unclaimed_pipe_payloads() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let mut host = crate::process::test_host::NoopHost;
        let old_ofd = table.get(pid).unwrap().fd_table.get(0).unwrap().ofd_ref.0;
        let old_id = table.get(pid).unwrap().ofd_table.get(old_ofd).unwrap().ofd_id;
        let active = unsafe { crate::pipe::global_pipe_table() }.count_active();
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        table.get_mut(pid).unwrap().fd_table.set_max_fds(0);
        for _ in 0..4 {
            assert_eq!(table.install_host_stdin_pipe(pid, &mut host), Err(Errno::EMFILE));
            assert_eq!(unsafe { crate::pipe::global_pipe_table() }.count_active(), active);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        table.get_mut(pid).unwrap().fd_table.set_max_fds(1024);
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert_eq!(table.install_host_stdin_pipe(pid, &mut host), Err(Errno::ENOMEM));
        }
        assert_eq!(table.get(pid).unwrap().ofd_table.get(old_ofd).unwrap().ofd_id, old_id);
        assert_eq!(table.get(pid).unwrap().fd_table.get(0).unwrap().ofd_ref.0, old_ofd);
        crate::syscalls::sys_close(table.get_mut(pid).unwrap(), &mut host, 0).unwrap();
        assert_eq!(table.get_mut(pid).unwrap().fd_table.reserve(), Ok(0));
        unsafe { crate::pipe::global_pipe_table() }.prepare_slot().unwrap();
        let retained = crate::io_buffer::IO_MEMORY.usage().0;
        for _ in 0..4 {
            assert_eq!(table.install_host_stdin_pipe(pid, &mut host), Err(Errno::EIO));
            assert_eq!(unsafe { crate::pipe::global_pipe_table() }.count_active(), active);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, retained);
        }
        assert!(table.get_mut(pid).unwrap().fd_table.release_reserved(0));
        let index = table.install_host_stdin_pipe(pid, &mut host).unwrap();
        crate::syscalls::sys_close(table.get_mut(pid).unwrap(), &mut host, 0).unwrap();
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(index).unwrap();
        pipe.close_write_end();
        unsafe { crate::pipe::global_pipe_table() }.free_if_closed(index);
        assert_eq!(unsafe { crate::pipe::global_pipe_table() }.count_active(), active);
    }

    #[test]
    fn host_stdin_pipe_replaces_fd0_with_fifo_read_end() {
        use crate::ofd::FileType;
        let (mut table, pid, pipe_idx) = host_stdin_pipe_fixture();
        let proc = table.get_mut(pid).unwrap();
        let ofd_idx = proc.fd_table.get(0).unwrap().ofd_ref.0;
        let ofd = proc.ofd_table.get(ofd_idx).unwrap();
        assert_eq!(ofd.file_type, FileType::Pipe);
        assert_eq!(
            ofd.status_flags() & wasm_posix_shared::flags::O_ACCMODE,
            wasm_posix_shared::flags::O_RDONLY
        );
        assert_eq!(ofd.host_handle, -((pipe_idx as i64) + 1));
        let mut host = crate::process::test_host::NoopHost;
        let st = crate::syscalls::sys_fstat(proc, &mut host, 0).unwrap();
        assert_eq!(st.st_mode & wasm_posix_shared::mode::S_IFMT, wasm_posix_shared::mode::S_IFIFO);
    }

    #[test]
    fn host_stdin_pipe_is_shared_across_fork() {
        let (mut table, pid, pipe_idx) = host_stdin_pipe_fixture();
        host_stdin_write(pipe_idx, b"abcdef");
        let child = table.fork_process_for_caller(pid, pid).unwrap();
        let mut host = crate::process::test_host::NoopHost;
        let mut buf = [0u8; 3];
        let n = crate::syscalls::sys_read(table.get_mut(child).unwrap(), &mut host, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"abc");
        let n = crate::syscalls::sys_read(table.get_mut(pid).unwrap(), &mut host, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"def");
    }

    #[test]
    fn host_stdin_pipe_eof_after_close_write() {
        let (mut table, pid, pipe_idx) = host_stdin_pipe_fixture();
        host_stdin_write(pipe_idx, b"x");
        unsafe { crate::pipe::global_pipe_table() }.get_mut(pipe_idx).unwrap().close_write_end();
        let mut host = crate::process::test_host::NoopHost;
        let mut buf = [0u8; 8];
        let proc = table.get_mut(pid).unwrap();
        assert_eq!(crate::syscalls::sys_read(proc, &mut host, 0, &mut buf).unwrap(), 1);
        assert_eq!(buf[0], b'x');
        assert_eq!(crate::syscalls::sys_read(proc, &mut host, 0, &mut buf).unwrap(), 0);
    }

    #[test]
    fn host_stdin_pipe_read_would_block_while_open_and_empty() {
        let (mut table, pid, _pipe_idx) = host_stdin_pipe_fixture();
        let mut host = crate::process::test_host::NoopHost;
        let mut buf = [0u8; 8];
        let r = crate::syscalls::sys_read(table.get_mut(pid).unwrap(), &mut host, 0, &mut buf);
        assert_eq!(r, Err(wasm_posix_shared::Errno::EAGAIN));
    }

    #[test]
    fn host_stdin_pipe_rejects_unknown_pid() {
        let mut table = ProcessTable::new();
        let mut host = crate::process::test_host::NoopHost;
        assert_eq!(
            table.install_host_stdin_pipe(4242, &mut host),
            Err(wasm_posix_shared::Errno::ESRCH)
        );
    }

    #[test]
    fn fork_shares_one_evdev_ring_with_parent() {
        // POSIX/Linux: a forked `struct file` carries one shared
        // `struct evdev_client`, so parent and child observe a single
        // ring. Fork here serializes a point-in-time snapshot;
        // link_shared_states_from must re-share the parent's live ring
        // rather than leave the child with an independent copy.
        use crate::ofd::{FileType, InputFdState, SharedInputRing};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();

        let ofd_idx = {
            let parent = table.get_mut(parent_pid).unwrap();
            let idx = parent.ofd_table.create(
                FileType::CharDevice,
                wasm_posix_shared::flags::O_RDWR,
                -10,
                b"/dev/input/event0".to_vec(),
            );
            parent.ofd_table.get_mut(idx).unwrap().input_state =
                Some(crate::IoBox::new(InputFdState {
                    device: 0,
                    ring: SharedInputRing::default(),
                }));
            // Fork inherits open descriptions through the fd table, so the
            // OFD needs a referencing fd to cross the fork boundary.
            parent
                .fd_table
                .alloc(crate::fd::OpenFileDescRef(idx), 0)
                .unwrap();
            idx
        };

        let fork_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();

        let parent_id = table
            .get(parent_pid)
            .unwrap()
            .ofd_table
            .get(ofd_idx)
            .unwrap()
            .input()
            .unwrap()
            .ring
            .identity();
        let child_id = table
            .get(fork_pid)
            .unwrap()
            .ofd_table
            .get(ofd_idx)
            .unwrap()
            .input()
            .unwrap()
            .ring
            .identity();
        assert_eq!(
            parent_id, child_id,
            "fork must re-share the parent's evdev ring, not copy it"
        );

        // A post-fork write into the parent's ring is visible through the
        // child, proving one shared buffer rather than two.
        table
            .get(parent_pid)
            .unwrap()
            .ofd_table
            .get(ofd_idx)
            .unwrap()
            .input()
            .unwrap()
            .ring
            .borrow_mut()
            .event_ring
            .push_back(0xab);
        assert_eq!(
            table
                .get(fork_pid)
                .unwrap()
                .ofd_table
                .get(ofd_idx)
                .unwrap()
                .input()
                .unwrap()
                .ring
                .borrow()
                .event_ring
                .len(),
            1,
            "a record pushed on the parent must be observable in the child"
        );
    }

    #[test]
    fn fork_and_spawn_inherit_the_kernel_validated_callers_signal_mask() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let caller_tid = table
            .create_thread(parent_pid, parent_pid, 0x1000, 0, 0)
            .unwrap();
        let parent = table.get_mut(parent_pid).unwrap();
        parent.signals.blocked = 0x11;
        parent.get_thread_mut(caller_tid).unwrap().signals.blocked = 0x22;

        let fork_pid = table
            .fork_process_for_caller(parent_pid, caller_tid)
            .unwrap();
        assert_eq!(table.get(fork_pid).unwrap().signals.blocked, 0x22);

        let mut host = NoopHost;
        let spawn_pid = table
            .spawn_child_for_caller(
                parent_pid,
                caller_tid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        assert_eq!(table.get(spawn_pid).unwrap().signals.blocked, 0x22);
    }

    #[test]
    fn a_fork_child_keeps_the_layout_and_thread_limits_and_starts_without_slots() {
        use crate::thread_slots::SlotUse::Thread;
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let proc = table.get_mut(pid).unwrap();
        proc.memory.set_max_addr(3000 * 65536);
        proc.thread_slots.configure(1, 100, 16).unwrap();
        proc.thread_slots.take(&mut proc.memory, Thread, 1).unwrap();
        let child = table.fork_process_for_caller(pid, pid).unwrap();
        let child = table.get_mut(child).unwrap();
        assert_eq!(child.memory.layout_metadata().max_addr, 3000 * 65536);
        assert!(child.thread_slots.take(&mut child.memory, Thread, 1).is_ok());
        assert_eq!(child.thread_slots.take(&mut child.memory, Thread, 2), Err(Errno::EAGAIN));
    }

    #[test]
    fn a_child_has_the_libraries_of_its_parent_and_a_spawned_program_none() {
        use crate::libraries::tests::{library, read, tell};
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::fork_contract::Mode;
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let list = |table: &ProcessTable, pid| read(&table.get(pid).unwrap().libraries, 0, 512);
        tell(&mut table.get_mut(parent).unwrap().libraries, &[library("a.so", 1), library("b.so", 2)]);
        let before = list(&table, parent);
        for mode in [Mode::Fork, Mode::Vfork] {
            let child = table.fork_process_for_caller_with_mode(parent, parent, mode).unwrap();
            assert_eq!(list(&table, child), before);
            // The child closes one, and ends.
            tell(&mut table.get_mut(child).unwrap().libraries, &[library("a.so", 1)]);
            assert_eq!(list(&table, parent), before);
            assert!(table.get_mut(child).unwrap().record_normal_exit(0));
            assert_eq!(table.get(child).unwrap().libraries.generation(), 0);
        }
        let child = table
            .spawn_child_for_caller(parent, parent, &[b"program"], &[], &[], &SpawnAttrs::empty(), &mut NoopHost)
            .unwrap();
        assert_eq!(table.get(child).unwrap().libraries.generation(), 0);
    }

    #[test]
    fn fork_and_vfork_children_inherit_the_parent_pointer_width() {
        use wasm_posix_shared::fork_contract::Mode;

        // A child inherits its parent's address space, so it inherits the data
        // model of that address space. Nothing re-registers the width for a
        // forked child -- if it did not ride the fork state record, a wasm64
        // parent would produce a child the kernel read as wasm32, and every
        // caller-native structure that child passed would be mis-parsed.
        for mode in [Mode::Fork, Mode::Vfork] {
            let mut table = ProcessTable::new();
            let parent_pid = table.create_process().unwrap();
            table.get_mut(parent_pid).unwrap().pointer_width = 8;

            let child_pid = table
                .fork_process_for_caller_with_mode(parent_pid, parent_pid, mode)
                .unwrap();

            assert_eq!(table.get(child_pid).unwrap().pointer_width, 8);
            // The parent keeps its own width across the transition.
            assert_eq!(table.get(parent_pid).unwrap().pointer_width, 8);
        }

        // A wasm32 parent is inherited just as exactly, rather than landing on
        // the same answer by way of the struct default.
        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        assert_eq!(table.get(parent_pid).unwrap().pointer_width, 4);
        let child_pid = table.fork_process_for_caller(parent_pid, parent_pid).unwrap();
        assert_eq!(table.get(child_pid).unwrap().pointer_width, 4);
    }

    #[test]
    fn psync_fork_inherits_shared_keys_and_only_vfork_borrows_private_keys() {
        use wasm_posix_shared::{fork_contract::Mode, mmap::*};

        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        table.get_mut(pid).unwrap().psync_admitted = true;
        let memory = &mut table.get_mut(pid).unwrap().memory;
        let shared = memory.mmap_anonymous(0, 0x20000, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS);
        let private = memory.mmap_anonymous(0, 0x10000, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
        let shared_key = memory.psync_mapping_key(shared + 0x10008);
        let private_key = memory.psync_mapping_key(private);

        for mode in [Mode::Fork, Mode::Vfork] {
            let child = table.fork_process_for_caller_with_mode(pid, pid, mode).unwrap();
            assert!(table.get(child).unwrap().psync_admitted);
            let memory = &table.get(child).unwrap().memory;
            assert_eq!(memory.psync_mapping_key(shared + 0x10008), shared_key);
            assert_eq!(memory.psync_mapping_key(private) == private_key, mode == Mode::Vfork);
        }
        table.remove_process(pid).unwrap();
        assert!(table.processes.values().any(|proc| proc.memory.psync_mapping_key(shared + 0x10008) == shared_key));
    }

    /// The child is dropped then, so nobody could end the loan.
    #[test]
    fn a_vfork_that_fails_late_lends_nothing() {
        use wasm_posix_shared::fork_contract::Mode;

        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        for allocation in [1, 2] {
            FAIL_FORK_REPLAY_ALLOCATION.with(|remaining| remaining.set(Some(allocation)));
            let failed = table.fork_process_for_caller_with_mode(pid, pid, Mode::Vfork);
            FAIL_FORK_REPLAY_ALLOCATION.with(|remaining| remaining.set(None));
            assert_eq!(failed, Err(Errno::ENOMEM));
            assert_eq!(table.get(pid).unwrap().memory.borrower(), None);
        }
        let child = table.fork_process_for_caller_with_mode(pid, pid, Mode::Vfork).unwrap();
        assert_eq!(table.get(pid).unwrap().memory.borrower(), Some(child));
    }

    /// A lock that one of them holds must wake the other
    /// (`syscalls::sys_futex`).
    #[test]
    fn only_a_vfork_child_waits_on_the_futexes_of_its_parent() {
        use wasm_posix_shared::fork_contract::Mode;

        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        for mode in [Mode::Fork, Mode::Vfork] {
            let child = table.fork_process_for_caller_with_mode(pid, pid, mode).unwrap();
            let space = |pid| table.get(pid).unwrap().memory.address_space_id();
            assert_eq!(space(child) == space(pid), mode == Mode::Vfork);
        }
    }

    #[test]
    fn fork_inherits_cpu_mapping_ownership_without_any_open_descriptor() {
        use wasm_posix_shared::fork_contract::Mode;
        let _guard = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for mode in [Mode::Fork, Mode::Vfork] {
            crate::dri::bo::reset_registry();
            let mut table = ProcessTable::new();
            let parent_pid = table.create_process().unwrap();
            let bo = crate::dri::with_registry(|registry| registry.try_alloc(4,4,32).unwrap().id);
            // Publication into an owned IoBuffer requires admitted capacity,
            // even in a fixture whose BO has no descriptor owner.
            table.get_mut(parent_pid).unwrap().memory.dri_bindings.try_push(crate::process::DriBoBinding {addr:65536,len:65536,bo_id:bo,bo_offset:0}).unwrap();
            let child_pid = table.fork_process_for_caller_with_mode(parent_pid,parent_pid,mode).unwrap();
            let bindings = &table.get(child_pid).unwrap().memory.dri_bindings;
            assert_eq!(bindings.len(),1); assert_eq!((bindings[0].addr,bindings[0].len,bindings[0].bo_id),(65536,65536,bo));
            // A vfork child has no mapping of its own.
            let mappings = if mode == Mode::Vfork { 1 } else { 2 };
            assert_eq!(crate::dri::with_registry(|registry| registry.get(bo).unwrap().refcount),mappings);
            let parent = table.remove_process(parent_pid).unwrap();
            assert!(!parent.dri_effects.contains(&crate::syscalls::DriReleaseEffect::DestroyBo(bo)));
            assert_eq!(crate::dri::with_registry(|registry| registry.get(bo).unwrap().refcount),1);
            let child = table.remove_process(child_pid).unwrap();
            assert!(child.dri_effects.contains(&crate::syscalls::DriReleaseEffect::DestroyBo(bo)));
            assert!(crate::dri::with_registry(|registry| registry.get(bo).is_none()));
        }
    }

    #[test]
    fn vfork_child_may_fork_and_spawn_but_not_vfork() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::fork_contract::Mode;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let ordinary_child_pid = table
            .fork_process_for_caller_with_mode(parent_pid, parent_pid, Mode::Fork)
            .unwrap();
        assert!(!table.get(ordinary_child_pid).unwrap().vfork_child);

        let child_pid = table
            .fork_process_for_caller_with_mode(parent_pid, parent_pid, Mode::Vfork)
            .unwrap();
        assert!(table.get(child_pid).unwrap().vfork_child);

        // A second borrower of the parked parent's memory stays refused.
        assert_eq!(
            table.fork_process_for_caller_with_mode(child_pid, child_pid, Mode::Vfork),
            Err(Errno::EAGAIN),
        );
        // An ordinary fork copies; the grandchild owns its own memory.
        let grandchild_pid = table.fork_process_for_caller(child_pid, child_pid).unwrap();
        let grandchild = table.get(grandchild_pid).unwrap();
        assert!(!grandchild.vfork_child);
        assert_eq!(grandchild.ppid, child_pid);

        let mut host = NoopHost;
        assert!(table
            .spawn_child_for_caller(
                child_pid,
                child_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .is_ok());
    }

    #[test]
    fn fork_and_spawn_reject_unallocated_caller_task_ids() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let unknown_tid = parent_pid + 1;

        assert_eq!(
            table.fork_process_for_caller(parent_pid, 0),
            Err(Errno::ESRCH)
        );
        assert_eq!(
            table.fork_process_for_caller(parent_pid, unknown_tid),
            Err(Errno::ESRCH)
        );
        let mut host = NoopHost;
        assert_eq!(
            table.spawn_child_for_caller(
                parent_pid,
                unknown_tid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            ),
            Err(Errno::ESRCH)
        );
        assert_eq!(
            table.create_process(),
            Ok(unknown_tid),
            "rejected identities must not consume a kernel task ID"
        );
    }

    #[test]
    fn task_id_allocation_skips_retained_processes_and_threads() {
        let mut table = ProcessTable::new();
        let mut zombie = Process::new(100);
        zombie.state = ProcessState::Exited;
        zombie.add_thread(ThreadInfo::new(101, 0, 0, 0));
        table.processes.insert(100, zombie);

        assert_eq!(table.allocate_task_id().map(|id| id.into_raw()), Ok(102));
    }

    #[test]
    fn task_ids_are_not_reused_and_exhaustion_is_reported() {
        let mut table = ProcessTable::new();
        let first_pid = table.create_process().unwrap();
        table.remove_process(first_pid).unwrap();
        assert_eq!(table.create_process(), Ok(first_pid + 1));

        table.next_task_id = MAX_TASK_ID;
        assert_eq!(table.create_process(), Ok(MAX_TASK_ID));
        assert_eq!(table.create_process(), Err(Errno::EAGAIN));
        table.remove_process(MAX_TASK_ID).unwrap();
        assert_eq!(table.create_process(), Err(Errno::EAGAIN));
    }

    #[test]
    fn repeated_spawn_and_reap_preserves_only_live_processes() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let baseline_pids = table.all_pids();
        let mut host = NoopHost;

        for iteration in 0..4_096 {
            let child_pid = table
                .spawn_child_for_caller(
                    parent_pid,
                    parent_pid,
                    &[b"/bin/child".as_slice()],
                    &[],
                    &[],
                    &SpawnAttrs::empty(),
                    &mut host,
                )
                .unwrap_or_else(|error| panic!("spawn {iteration} failed: {error:?}"));
            table.get_mut(child_pid).unwrap().state = ProcessState::Exited;
            table
                .reap_process(child_pid)
                .unwrap_or_else(|| panic!("reap {iteration} lost child {child_pid}"));

            // WHY: task IDs are monotonic identities, not table slots. A
            // completed wait must remove every child-owned process record even
            // after the numeric PID grows into the thousands.
            assert_eq!(table.all_pids(), baseline_pids, "iteration {iteration}");
        }

        assert_eq!(table.get(parent_pid).unwrap().state, ProcessState::Running);
    }

    #[test]
    fn synthetic_init_reservation_cannot_be_removed_or_reaped() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let first_pid = table.create_process().unwrap();
        assert!(table.get(1).is_some());
        assert!(table.get_process_containing_task(1).is_none());
        assert!(table.get_mut(1).is_none());
        assert!(table.process_and_advisory_locks(1).is_none());
        assert!(table.task_and_advisory_locks(1, 1).is_none());
        assert!(table.current_process().is_none());
        assert!(table.current_process_and_advisory_locks().is_none());

        assert_eq!(table.bind_current_tid(1, 1), Err(Errno::ESRCH));
        assert_eq!(table.create_thread(1, 1, 0, 0, 0), Err(Errno::ESRCH));
        assert_eq!(table.fork_process_for_caller(1, 1), Err(Errno::ESRCH));
        let mut host = NoopHost;
        assert_eq!(
            table.spawn_child_for_caller(
                1,
                1,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            ),
            Err(Errno::ESRCH),
        );
        assert!(table.remove_process(1).is_none());
        assert!(table.reap_process(1).is_none());
        assert!(table.get(1).is_some());
        assert_eq!(table.create_process(), Ok(first_pid + 1));
    }

    // Linux's clone copies the creating task's comm: a thread starts with
    // the name of the thread that created it, not always the leader's.
    #[test]
    fn a_new_thread_starts_with_its_creators_name() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let named = |name: &[u8]| {
            let mut buf = [0u8; wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize];
            buf[..name.len()].copy_from_slice(name);
            buf
        };
        table.get_mut(pid).unwrap().thread_name = named(b"node");
        let worker = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        assert_eq!(table.get(pid).unwrap().task_name(worker), Some(&named(b"node")));
        *table.get_mut(pid).unwrap().task_name_mut(worker).unwrap() = named(b"pool");
        let grandchild = table.create_thread(pid, worker, 0, 0, 0).unwrap();
        let process = table.get(pid).unwrap();
        assert_eq!(process.task_name(grandchild), Some(&named(b"pool")));
        assert_eq!(process.task_name(pid), Some(&named(b"node")));
    }

    #[test]
    fn dispatch_tid_binding_accepts_only_kernel_owned_tasks() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let tid = table.create_thread(pid, pid, 0, 0, 0).unwrap();

        assert_eq!(table.bind_current_tid(pid, 0), Err(Errno::ESRCH));
        assert_eq!(table.bind_current_tid(pid, pid), Ok(()));
        assert_eq!(table.bind_current_tid(pid, tid), Ok(()));
        assert_eq!(table.current_tid(), tid);
        assert!(table.has_current_tid_binding(pid));
        assert_eq!(table.get(pid).unwrap().blocked_retries.bound_tid(), Some(tid));

        assert_eq!(table.bind_current_tid(pid, tid + 1), Err(Errno::ESRCH));
        assert!(!table.has_current_tid_binding(pid));
        assert_eq!(table.current_tid(), 0);
        assert_eq!(table.get(pid).unwrap().blocked_retries.bound_tid(), None);

        assert_eq!(table.bind_current_tid(pid, tid), Ok(()));
        table.clear_current_tid_binding();
        assert!(!table.has_current_tid_binding(pid));
        assert_eq!(table.current_pid(), 0);
        assert_eq!(table.current_tid(), 0);
        assert_eq!(table.get(pid).unwrap().blocked_retries.bound_tid(), None);
        assert!(table.current_process().is_none());
        assert!(table.current_process_and_advisory_locks().is_none());

        assert_eq!(table.bind_current_tid(pid + 99, 0), Err(Errno::ESRCH));
        assert_eq!(table.current_pid(), 0);

        assert!(table.task_and_advisory_locks(pid, 0).is_none());
        assert!(table.task_and_advisory_locks(pid, pid + 99).is_none());
        assert!(table.task_and_advisory_locks(pid + 99, pid).is_none());
        assert!(table.task_and_advisory_locks(pid, pid).is_some());
        assert!(table.task_and_advisory_locks(pid, tid).is_some());

        let other_pid = table.create_process().unwrap();
        table.bind_current_tid(other_pid, other_pid).unwrap();
        assert_eq!(table.current_tid(), other_pid);
        table.clear_current_tid_binding();
        assert_eq!(table.current_tid(), 0);

        table.bind_current_tid(pid, tid).unwrap();
        table.get_mut(pid).unwrap().state = ProcessState::Exited;
        assert_eq!(table.current_pid(), 0);
        assert!(table.current_process().is_none());
        assert!(table.current_process_and_advisory_locks().is_none());
        assert!(table.task_and_advisory_locks(pid, pid).is_none());
        assert!(table.task_and_advisory_locks(pid, tid).is_none());
        assert_eq!(table.bind_current_tid(pid, 0), Err(Errno::ESRCH));
        assert_eq!(table.bind_current_tid(pid, tid), Err(Errno::ESRCH));
        assert_eq!(table.current_tid(), 0);
    }

    #[test]
    fn reserved_stdio_fork_ownership_survives_independent_root_removal() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let child = table.fork_process_for_caller(parent, parent).unwrap();
        let descriptions = |table: &ProcessTable, pid| {
            let process = table.get(pid).unwrap();
            [0, 1, 2].map(|fd| {
                let index = process.fd_table.get(fd).unwrap().ofd_ref.0;
                let ofd = process.ofd_table.get(index).unwrap();
                (index, ofd.ofd_id, ofd.host_handle, ofd.file_type)
            })
        };
        let parent_descriptions = descriptions(&table, parent);
        let child_descriptions = descriptions(&table, child);
        let held = [0, 1, 2].map(crate::ofd::host_handle_ref_count);
        let fresh = table.create_process().unwrap();
        table.remove_process(fresh).unwrap();
        // WHY: fresh roots reuse permanently preopened stdio numbers, not a
        // native-file lease owned by this existing fork family. Its removal
        // must not consume their lifetime accounting or descriptor identities.
        assert_eq!([0, 1, 2].map(crate::ofd::host_handle_ref_count), held);
        assert_eq!(descriptions(&table, parent), parent_descriptions);
        assert_eq!(descriptions(&table, child), child_descriptions);
        table.remove_process(child).unwrap();
        table.remove_process(parent).unwrap();
        drop(table);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn process_node_refusal_precedes_identity_and_publishes_only_after_preparation() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut table = ProcessTable::new();
        table.ensure_init().unwrap();
        let next = table.next_task_id;
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(held);
            assert_eq!(table.create_process(), Err(Errno::ENOMEM));
            assert_eq!(table.next_task_id, next);
            assert_eq!(table.processes.len(), 1);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        crate::prepared_map::fail_after_allocations(0);
        assert_eq!(table.create_process(), Err(Errno::ENOMEM));
        assert_eq!(table.next_task_id, next);
        assert_eq!(table.processes.len(), 1);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        let pid = table.create_process().unwrap();
        assert_eq!(pid, next);
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            table.remove_process_with_io(pid, &mut crate::process::test_host::NoopHost).unwrap();
        }
        drop(table);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn init_metadata_refusal_does_not_publish_reserved_or_user_identity() {
        let mut table = ProcessTable::new();
        let next = table.next_task_id;
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(table.ensure_init(), Err(Errno::ENOMEM));
            assert!(table.processes.is_empty());
            assert_eq!(table.create_process(), Err(Errno::ENOMEM));
            assert!(table.processes.is_empty());
            assert_eq!(table.next_task_id, next);
        }
        table.ensure_init().unwrap();
        assert_eq!(table.get(SYNTHETIC_INIT_PID).unwrap().argv[0], b"init");
        assert_eq!(table.create_process().unwrap(), next);
    }

    #[test]
    fn spawn_metadata_refusal_precedes_identity_and_file_actions() {
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let process = table.get_mut(parent).unwrap();
        process.fd_table = crate::fd::FdTable::new();
        process.ofd_table = crate::ofd::OfdTable::new();
        let next = table.next_task_id;
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        let slots = 2 * core::mem::size_of::<crate::IoBuffer<u8>>();
        let mut host = crate::process::test_host::NoopHost;
        let attrs = crate::spawn::SpawnAttrs::empty();
        for extra in [0, slots, slots + 6] {
            let _limit = crate::io_buffer::test_budget(held + extra);
            assert_eq!(table.spawn_child_for_caller(parent, parent, &[b"new"], &[b"KEY=value"],
                &[crate::spawn::FileAction::Close { fd: 7 }], &attrs, &mut host), Err(Errno::ENOMEM));
            assert_eq!(table.next_task_id, next);
            assert_eq!(table.processes.len(), 2);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        let child = table.spawn_child_for_caller(parent, parent, &[b"new"], &[b"KEY=value"], &[], &attrs, &mut host).unwrap();
        assert_eq!(child, next);
        assert_eq!(table.get(child).unwrap().argv[0], b"new");
        assert_eq!(table.get(child).unwrap().environ[0], b"KEY=value");
        table.remove_process(child).unwrap();
    }

    #[test]
    fn thread_admission_precedes_task_id_allocation_and_preserves_retry() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let next = table.next_task_id;
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(table.create_thread(pid, pid, 0, 0, 0), Err(Errno::ENOMEM));
            assert_eq!(table.next_task_id, next);
            assert!(table.get(pid).unwrap().threads.is_empty());
            assert_eq!(table.create_thread(pid, pid + 100, 0, 0, 0), Err(Errno::ESRCH));
        }
        let tid = table.create_thread(pid, pid, 0x10000, 0x20000, 0x30000).unwrap();
        assert_eq!(tid, next);
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            let thread = table.get_mut(pid).unwrap().remove_thread(tid).unwrap();
            assert_eq!(thread.stack_ptr, 0x10000);
            assert_eq!(thread.tls_ptr, 0x20000);
            assert_eq!(thread.ctid_ptr, 0x30000);
        }
        drop(table);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn thread_creation_accepts_only_a_live_caller_owned_by_the_process() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let other_pid = table.create_process().unwrap();

        assert_eq!(table.create_thread(pid, 9_999, 0, 0, 0), Err(Errno::ESRCH));
        assert_eq!(
            table.create_thread(pid, other_pid, 0, 0, 0),
            Err(Errno::ESRCH)
        );

        assert_eq!(table.create_thread(pid, 0, 0, 0, 0), Err(Errno::ESRCH));
        let creator_tid = table.create_thread(pid, pid, 0, 0, 0).unwrap();
        assert_eq!(creator_tid, other_pid + 1);
        let child_tid = table.create_thread(pid, creator_tid, 0, 0, 0).unwrap();
        assert_eq!(child_tid, creator_tid + 1);

        table.get_mut(pid).unwrap().remove_thread(creator_tid);
        assert_eq!(
            table.create_thread(pid, creator_tid, 0, 0, 0),
            Err(Errno::ESRCH),
        );
        assert_eq!(
            table.create_thread(pid, pid, 0, 0, 0).unwrap(),
            child_tid + 1,
            "rejected caller identities must not consume a task ID",
        );
    }

    #[test]
    fn limbo_retains_admitted_metadata_without_copying_after_teardown() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut table = ProcessTable::new();
        let leader = table.create_process().unwrap();
        let member = table.create_process().unwrap();
        table.get_mut(member).unwrap().pgid = leader;
        let process = table.get_mut(leader).unwrap();
        process.argv = crate::process::ProcessStrings::copy_from(&[b"leader".as_slice()]).unwrap();
        process.environ = crate::process::ProcessStrings::copy_from(&[b"KEY=value".as_slice()]).unwrap();
        process.cwd = crate::ofd::OfdPath::copy_from(b"/tmp").unwrap();
        let argv_pointer = process.argv[0].as_ptr();
        let environment_pointer = process.environ[0].as_ptr();
        let cwd_pointer = process.cwd.as_ptr();
        let node_pointer = process as *const Process;
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            crate::prepared_map::fail_after_allocations(0);
            table.reap_process(leader).unwrap();
            crate::prepared_map::fail_after_allocations(usize::MAX);
            let limbo = table.get(leader).unwrap();
            assert_eq!(limbo as *const Process, node_pointer);
            assert_eq!(limbo.state, ProcessState::Limbo);
            assert_eq!(limbo.argv[0].as_ptr(), argv_pointer);
            assert_eq!(limbo.environ[0].as_ptr(), environment_pointer);
            assert_eq!(limbo.cwd.as_ptr(), cwd_pointer);
            assert_eq!(limbo.argv[0], b"leader");
            assert_eq!(limbo.environ[0], b"KEY=value");
            table.remove_process(member).unwrap();
            table.prune_empty_limbo_groups();
            assert!(table.get(leader).is_none());
        }
        drop(table);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn reap_retains_group_leader_as_limbo_until_group_empties() {
        let mut table = ProcessTable::new();
        assert_eq!(table.create_process().unwrap(), 100);
        assert_eq!(table.fork_process_for_caller(100, 100).unwrap(), 101);
        assert_eq!(table.fork_process_for_caller(100, 100).unwrap(), 102);
        table.processes.get_mut(&101).unwrap().pgid = 101;
        table.processes.get_mut(&102).unwrap().pgid = 101;
        table.processes.get_mut(&101).unwrap().state = ProcessState::Exited;

        assert!(
            table.procfs_pids().unwrap().contains(&101),
            "an unreaped zombie remains visible through procfs"
        );

        table.reap_process(101).expect("reap group leader");

        let limbo = table.get(101).expect("limbo leader retained");
        assert_eq!(limbo.state, ProcessState::Limbo);
        assert_eq!(limbo.pgid, 101);
        assert_eq!(limbo.ppid, 100);
        assert!(table.all_pids().contains(&101));
        assert!(
            !table.procfs_pids().unwrap().contains(&101),
            "a reaped limbo identity must not remain visible through procfs"
        );

        table.processes.get_mut(&102).unwrap().state = ProcessState::Exited;
        table.reap_process(102).expect("reap final member");
        assert!(table.get(101).is_none(), "empty limbo group is pruned");
    }

    #[test]
    fn a_process_group_exists_while_a_live_or_zombie_member_remains() {
        let mut table = ProcessTable::new();
        assert_eq!(table.create_process().unwrap(), 100);
        assert_eq!(table.fork_process_for_caller(100, 100).unwrap(), 101);
        assert_eq!(table.fork_process_for_caller(100, 100).unwrap(), 102);
        let sid = table.get(100).unwrap().sid;

        // 101 is still in 100's group, so no group 101 exists yet.
        assert!(table.process_group_in_session(100, sid));
        assert!(!table.process_group_in_session(101, sid));
        assert!(!table.process_group_in_session(100, sid + 1), "another session's group");

        table.processes.get_mut(&101).unwrap().pgid = 101;
        table.processes.get_mut(&102).unwrap().pgid = 101;
        assert!(table.process_group_in_session(101, sid));

        // A zombie leader still makes the group exist; after its reap the
        // Limbo identity does not, only the remaining member does.
        table.processes.get_mut(&101).unwrap().state = ProcessState::Exited;
        assert!(table.process_group_in_session(101, sid));
        table.reap_process(101).expect("reap group leader");
        assert!(table.process_group_in_session(101, sid));
        table.processes.get_mut(&102).unwrap().pgid = 100;
        assert!(!table.process_group_in_session(101, sid));
    }

    #[test]
    fn remove_process_does_not_create_limbo_record() {
        let mut table = ProcessTable::new();
        assert_eq!(table.create_process().unwrap(), 100);
        assert_eq!(table.fork_process_for_caller(100, 100).unwrap(), 101);
        assert_eq!(table.fork_process_for_caller(100, 100).unwrap(), 102);
        table.processes.get_mut(&101).unwrap().pgid = 101;
        table.processes.get_mut(&102).unwrap().pgid = 101;
        table.processes.get_mut(&101).unwrap().state = ProcessState::Exited;

        table.remove_process(101).expect("remove group leader");

        assert!(table.get(101).is_none());
        assert_eq!(table.get(102).unwrap().pgid, 101);
    }
}

/// Global process table wrapper for static storage.
pub struct GlobalProcessTable(pub UnsafeCell<ProcessTable>);

/// SAFETY: Access is serialized — the kernel services one syscall at a time
/// from the JS event loop (no concurrent Wasm execution).
unsafe impl Sync for GlobalProcessTable {}

/// Single global `ProcessTable` instance used by the kernel. Lives here
/// (rather than inside `wasm_api.rs`) so other modules can read the
/// currently-serviced `pid`/`tid` without a back-reference through the export
/// layer.
pub static GLOBAL_PROCESS_TABLE: GlobalProcessTable =
    GlobalProcessTable(UnsafeCell::new(ProcessTable::new()));

/// The kernel's table, for procfs's kernel-wide views. The caller holds the
/// kernel entry; a syscall's own process record is borrowed separately, so
/// readers take that process's fields from their own borrow.
pub(crate) fn global_table() -> &'static ProcessTable {
    unsafe { &*GLOBAL_PROCESS_TABLE.0.get() }
}

/// The kernel's memory-group ledger alone, without borrowing any process
/// record.
pub(crate) fn global_memory_groups() -> &'static mut crate::memory_group::MemoryGroups {
    unsafe { &mut *core::ptr::addr_of_mut!((*GLOBAL_PROCESS_TABLE.0.get()).memory_groups) }
}

/// Read the currently-serviced kernel/libc thread id (0 = main thread).
#[inline]
pub fn current_tid() -> u32 {
    unsafe { (*GLOBAL_PROCESS_TABLE.0.get()).current_tid() }
}

/// Read the currently-serviced process id.
#[inline]
pub fn current_pid() -> u32 {
    unsafe { (*GLOBAL_PROCESS_TABLE.0.get()).current_pid() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_generation_preserves_unsigned_image_identity_and_pending_children() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        for generation in [0, 1, i64::MAX as u64, (i64::MAX as u64) + 1, u64::MAX] {
            table.get_mut(pid).unwrap().exec_generation = generation;
            for state in [ProcessState::Running, ProcessState::Stopped, ProcessState::Exited] {
                let process = table.get_mut(pid).unwrap();
                process.state = state;
                process.spawn_publication_pending = true;
                assert_eq!(table.exec_generation(pid), Ok(generation));
                assert_eq!(table.get(pid).unwrap().exec_generation, generation);
            }
        }
    }

    #[test]
    fn exec_generation_refuses_missing_and_reaped_group_identities() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        table.get_mut(pid).unwrap().exec_generation = u64::MAX;
        table.get_mut(pid).unwrap().state = ProcessState::Limbo;
        assert_eq!(table.exec_generation(pid), Err(Errno::ESRCH));
        assert_eq!(table.exec_generation(u32::MAX), Err(Errno::ESRCH));
        assert_eq!(table.get(pid).unwrap().exec_generation, u64::MAX);
    }

    #[test]
    fn image_request_retires_every_image_exec_replaced() {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        table.get_mut(pid).unwrap().exec_generation = 3;
        assert_eq!(table.image_request(pid, 3), Ok(ImageRequest::Current));
        assert_eq!(table.image_request(pid, 2), Ok(ImageRequest::ExecRetired));
        assert_eq!(table.image_request(pid, 0), Ok(ImageRequest::ExecRetired));
        // An exited process keeps its image identity until it is reaped.
        table.get_mut(pid).unwrap().state = ProcessState::Exited;
        assert_eq!(table.image_request(pid, 2), Ok(ImageRequest::ExecRetired));
        // No image of this process has a later generation.
        assert_eq!(table.image_request(pid, 4), Err(Errno::ESRCH));
        assert_eq!(table.image_request(u32::MAX, 0), Err(Errno::ESRCH));
        table.get_mut(pid).unwrap().state = ProcessState::Limbo;
        assert_eq!(table.image_request(pid, 2), Err(Errno::ESRCH));
    }

    struct ResizeFixture {
        _guard: std::sync::MutexGuard<'static, ()>,
        table: ProcessTable,
        pty: usize,
        pids: [u32; 4],
        fds: [i32; 4],
    }
    impl ResizeFixture {
        fn new() -> Self {
            use crate::signal::{SignalAction, SignalHandler};
            use wasm_posix_shared::signal::SIGWINCH;
            let guard = crate::pty::test_table_lock();
            let _ = crate::wakeup::take_pty_readiness_changed();
            let mut table = ProcessTable::new();
            let pids = core::array::from_fn(|_| table.create_process().unwrap());
            let pty = crate::pty::alloc_pty(0, 0).unwrap();
            let pair = crate::pty::get_pty(pty).unwrap();
            pair.locked = false;
            pair.master_refs = 1;
            pair.slave_refs = 3;
            pair.terminal.foreground_pgid = pids[1] as i32;
            pair.terminal.session_id = pids[1] as i32;
            let fds = core::array::from_fn(|index| {
                let proc = table.get_mut(pids[index]).unwrap();
                proc.sid = if index == 0 { pids[0] } else { pids[1] };
                proc.pgid = if index == 2 { pids[1] } else { pids[index] };
                proc.signals
                    .set_action(
                        SIGWINCH,
                        SignalAction {
                            handler: SignalHandler::Handler(1),
                            flags: 0,
                            mask: 0,
                        },
                    )
                    .unwrap();
                let kind = if index == 0 {
                    FileType::PtyMaster
                } else {
                    FileType::PtySlave
                };
                let ofd = proc.ofd_table.create(
                    kind,
                    wasm_posix_shared::flags::O_RDWR,
                    pty as i64,
                    b"/dev/resize-test".to_vec(),
                );
                proc.fd_table
                    .alloc(crate::fd::OpenFileDescRef(ofd), 0)
                    .unwrap()
            });
            Self {
                _guard: guard,
                table,
                pty,
                pids,
                fds,
            }
        }
        fn ioctl(&mut self, index: usize, request: u32, buf: &mut [u8]) -> Result<(), Errno> {
            self.table
                .bind_current_tid(self.pids[index], self.pids[index])
                .unwrap();
            self.table.ioctl(
                &mut crate::process::test_host::NoopHost,
                self.fds[index],
                request,
                buf,
            )
        }
        fn size(rows: u16, cols: u16, x: u16, y: u16) -> [u8; 8] {
            let mut bytes = [0; 8];
            for (at, value) in [rows, cols, x, y].into_iter().enumerate() {
                bytes[at * 2..at * 2 + 2].copy_from_slice(&value.to_le_bytes());
            }
            bytes
        }
        fn pending(&self) -> [bool; 4] {
            self.pids.map(|pid| {
                self.table
                    .get(pid)
                    .unwrap()
                    .signal_pending_anywhere(wasm_posix_shared::signal::SIGWINCH)
            })
        }
        fn clear(&mut self) {
            for pid in self.pids {
                self.table
                    .get_mut(pid)
                    .unwrap()
                    .discard_pending_signal(wasm_posix_shared::signal::SIGWINCH);
            }
            let _ = crate::wakeup::take_pty_readiness_changed();
        }
    }
    impl Drop for ResizeFixture {
        fn drop(&mut self) {
            crate::pty::free_pty(self.pty);
        }
    }

    #[test]
    fn terminal_resize_ioctl_signals_foreground_group_not_master_caller() {
        let mut f = ResizeFixture::new();
        let mut size = ResizeFixture::size(40, 120, 1200, 800);
        f.ioctl(0, crate::terminal::TIOCSWINSZ, &mut size).unwrap();
        assert_eq!(
            f.pending(),
            [false, true, true, false],
            "master setter outside foreground group must not replace either foreground recipient"
        );
        for index in 0..4 {
            let mut got = [0; 8];
            f.ioctl(index, crate::terminal::TIOCGWINSZ, &mut got)
                .unwrap();
            assert_eq!(got, size, "both PTY endpoints share the same full winsize");
        }
    }

    #[test]
    fn terminal_resize_ioctl_identical_dimensions_do_not_signal() {
        let mut f = ResizeFixture::new();
        let mut size = ResizeFixture::size(24, 80, 0, 0);
        f.ioctl(0, crate::terminal::TIOCSWINSZ, &mut size).unwrap();
        assert_eq!(
            f.pending(),
            [false; 4],
            "a no-op resize must generate no SIGWINCH"
        );
        assert!(!crate::wakeup::take_pty_readiness_changed());
    }

    #[test]
    fn terminal_resize_ioctl_slave_setter_and_foreground_caller_are_group_scoped() {
        let mut f = ResizeFixture::new();
        for setter in [3, 1] {
            let mut size = ResizeFixture::size(30 + setter as u16, 50, 500, 300);
            f.ioctl(setter, crate::terminal::TIOCSWINSZ, &mut size)
                .unwrap();
            assert_eq!(f.pending(), [false, true, true, false]);
            assert!(crate::wakeup::take_pty_readiness_changed());
            f.clear();
        }
    }

    #[test]
    fn terminal_resize_ioctl_full_size_and_host_cell_noops_remain_distinct() {
        let mut f = ResizeFixture::new();
        let mut size = ResizeFixture::size(24, 80, 800, 480);
        f.ioctl(0, crate::terminal::TIOCSWINSZ, &mut size).unwrap();
        assert_eq!(
            f.pending(),
            [false, true, true, false],
            "guest pixel-only changes are real winsize changes"
        );
        f.clear();
        f.ioctl(0, crate::terminal::TIOCSWINSZ, &mut size).unwrap();
        assert_eq!(f.pending(), [false; 4]);
        assert!(!crate::wakeup::take_pty_readiness_changed());
        f.table
            .set_pty_winsize(f.pty, 24, 80, &mut crate::process::test_host::NoopHost)
            .unwrap();
        assert_eq!(
            f.pending(),
            [false; 4],
            "host cell no-op retains its rows/cols-only signal contract"
        );
        let mut got = [0; 8];
        f.ioctl(1, crate::terminal::TIOCGWINSZ, &mut got).unwrap();
        assert_eq!(got, ResizeFixture::size(24, 80, 0, 0));
        assert!(!crate::wakeup::take_pty_readiness_changed());
        f.table
            .set_pty_winsize(f.pty, 30, 50, &mut crate::process::test_host::NoopHost)
            .unwrap();
        assert_eq!(f.pending(), [false, true, true, false]);
        assert!(crate::wakeup::take_pty_readiness_changed());
    }

    #[test]
    fn terminal_resize_ioctl_rejections_do_not_mutate_or_generate_effects() {
        let mut f = ResizeFixture::new();
        assert_eq!(
            f.ioctl(0, crate::terminal::TIOCSWINSZ, &mut [0; 7]),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            f.table.ioctl(
                &mut crate::process::test_host::NoopHost,
                999,
                crate::terminal::TIOCSWINSZ,
                &mut [0; 8]
            ),
            Err(Errno::EBADF)
        );
        let (pipe, _) = crate::syscalls::sys_pipe2(f.table.get_mut(f.pids[0]).unwrap(), 0).unwrap();
        assert_eq!(
            f.table.ioctl(
                &mut crate::process::test_host::NoopHost,
                pipe,
                crate::terminal::TIOCSWINSZ,
                &mut [0; 8]
            ),
            Err(Errno::ENOTTY)
        );
        f.table.clear_current_tid_binding();
        assert_eq!(
            f.table.ioctl(
                &mut crate::process::test_host::NoopHost,
                f.fds[0],
                crate::terminal::TIOCSWINSZ,
                &mut [0; 8]
            ),
            Err(Errno::ESRCH)
        );
        let mut got = [0; 8];
        f.ioctl(1, crate::terminal::TIOCGWINSZ, &mut got).unwrap();
        assert_eq!(got, ResizeFixture::size(24, 80, 0, 0));
        assert_eq!(f.pending(), [false; 4]);
        assert!(!crate::wakeup::take_pty_readiness_changed());
    }

    #[test]
    fn terminal_resize_ioctl_no_foreground_or_nonlive_member_gets_no_signal() {
        let mut f = ResizeFixture::new();
        crate::pty::get_pty(f.pty).unwrap().terminal.foreground_pgid = 0;
        f.ioctl(
            0,
            crate::terminal::TIOCSWINSZ,
            &mut ResizeFixture::size(40, 60, 0, 0),
        )
        .unwrap();
        assert_eq!(f.pending(), [false; 4]);
        assert!(!crate::wakeup::take_pty_readiness_changed());
        crate::pty::get_pty(f.pty).unwrap().terminal.foreground_pgid = f.pids[1] as i32;
        f.table.get_mut(f.pids[2]).unwrap().state = ProcessState::Exited;
        f.ioctl(
            0,
            crate::terminal::TIOCSWINSZ,
            &mut ResizeFixture::size(45, 65, 0, 0),
        )
        .unwrap();
        assert_eq!(f.pending(), [false, true, false, false]);
    }

    #[test]
    fn terminal_resize_ioctl_blocked_and_ignored_target_signals_use_own_task() {
        use wasm_posix_shared::signal::SIGWINCH;
        let mut f = ResizeFixture::new();
        assert!(
            f.table
                .get_mut(f.pids[1])
                .unwrap()
                .set_blocked_for(f.pids[1], crate::signal::sig_bit(SIGWINCH))
        );
        f.table
            .get_mut(f.pids[2])
            .unwrap()
            .signals
            .set_action(
                SIGWINCH,
                crate::signal::SignalAction {
                    handler: crate::signal::SignalHandler::Ignore,
                    flags: 0,
                    mask: 0,
                },
            )
            .unwrap();
        f.ioctl(
            0,
            crate::terminal::TIOCSWINSZ,
            &mut ResizeFixture::size(40, 60, 0, 0),
        )
        .unwrap();
        assert_eq!(f.pending(), [false, true, false, false]);
        assert_eq!(
            f.table
                .get(f.pids[1])
                .unwrap()
                .pick_thread_for_shared_signal(SIGWINCH),
            None
        );
        assert!(crate::wakeup::take_pty_readiness_changed());
        assert!(
            f.table
                .get_mut(f.pids[1])
                .unwrap()
                .set_blocked_for(f.pids[1], 0)
        );
        assert_eq!(
            f.table
                .get(f.pids[1])
                .unwrap()
                .pick_thread_for_shared_signal(SIGWINCH),
            Some(f.pids[1])
        );
    }

    #[test]
    fn terminal_resize_ioctl_completes_only_foreground_kernel_parks() {
        use crate::wait_park::{Parks, Resume};
        use crate::wait_queue::WaitKind;
        let mut f = ResizeFixture::new();
        crate::wait_park::with(|parks| {
            *parks = Parks::new();
            for pid in f.pids {
                parks
                    .park(
                        pid,
                        pid,
                        WaitKind::Sleep,
                        Vec::new(),
                        Some(1_000_000_000),
                        Resume::Sleep {
                            remainder: None,
                            deadline: 1_000_000_000,
                        },
                    )
                    .unwrap();
            }
        });
        f.ioctl(
            0,
            crate::terminal::TIOCSWINSZ,
            &mut ResizeFixture::size(40, 60, 0, 0),
        )
        .unwrap();
        crate::wait_park::settle_signals(&mut f.table);
        crate::wait_park::with(|parks| {
            let mut completed = parks.take_completions();
            completed.sort_by_key(|event| event.pid);
            assert_eq!(
                completed
                    .iter()
                    .map(|event| (event.pid, event.tid, event.value))
                    .collect::<Vec<_>>(),
                vec![
                    (f.pids[1], f.pids[1], -(Errno::EINTR as i32)),
                    (f.pids[2], f.pids[2], -(Errno::EINTR as i32))
                ]
            );
            assert_eq!(
                parks.len(),
                2,
                "setter and background waits must remain parked"
            );
            *parks = Parks::new();
        });
    }

    #[test]
    fn terminal_resize_ioctl_requires_the_terminals_session_not_the_setters() {
        let mut f = ResizeFixture::new();
        for session in [0, f.pids[3] as i32] {
            crate::pty::get_pty(f.pty).unwrap().terminal.session_id = session;
            f.ioctl(
                0,
                crate::terminal::TIOCSWINSZ,
                &mut ResizeFixture::size(30 + session as u16, 50, 0, 0),
            )
            .unwrap();
            assert_eq!(
                f.pending(),
                [false; 4],
                "uncontrolled/foreign session must not redirect group signals"
            );
            assert!(!crate::wakeup::take_pty_readiness_changed());
        }
        crate::pty::get_pty(f.pty).unwrap().terminal.session_id = f.pids[1] as i32;
        f.table.get_mut(f.pids[2]).unwrap().sid = f.pids[3];
        f.ioctl(
            0,
            crate::terminal::TIOCSWINSZ,
            &mut ResizeFixture::size(60, 80, 0, 0),
        )
        .unwrap();
        assert_eq!(
            f.pending(),
            [false, true, false, false],
            "same numeric PGID in foreign session is not an authorized recipient"
        );
    }

    #[test]
    fn terminal_resize_ioctl_nonpty_terminal_is_uncontrolled_until_claimed() {
        let mut table = ProcessTable::new();
        let pid = table
            .create_process_with_stdio(StdioConfig::terminal())
            .unwrap();
        table.bind_current_tid(pid, pid).unwrap();
        let proc = table.get_mut(pid).unwrap();
        proc.signals
            .set_action(
                wasm_posix_shared::signal::SIGWINCH,
                crate::signal::SignalAction {
                    handler: crate::signal::SignalHandler::Handler(1),
                    flags: 0,
                    mask: 0,
                },
            )
            .unwrap();
        let mut size = ResizeFixture::size(30, 50, 0, 0);
        table
            .ioctl(
                &mut crate::process::test_host::NoopHost,
                0,
                crate::terminal::TIOCSWINSZ,
                &mut size,
            )
            .unwrap();
        assert!(
            !table
                .get(pid)
                .unwrap()
                .signal_pending_anywhere(wasm_posix_shared::signal::SIGWINCH)
        );
        let mut got = [0; 8];
        table
            .ioctl(
                &mut crate::process::test_host::NoopHost,
                0,
                crate::terminal::TIOCGWINSZ,
                &mut got,
            )
            .unwrap();
        assert_eq!(
            got, size,
            "uncontrolled terminal still stores its actual size"
        );
        crate::syscalls::sys_setsid(table.get_mut(pid).unwrap()).unwrap();
        table
            .ioctl(
                &mut crate::process::test_host::NoopHost,
                0,
                crate::terminal::TIOCSCTTY,
                &mut [],
            )
            .unwrap();
        table
            .ioctl(
                &mut crate::process::test_host::NoopHost,
                0,
                crate::terminal::TIOCSWINSZ,
                &mut ResizeFixture::size(40, 60, 0, 0),
            )
            .unwrap();
        assert!(
            table
                .get(pid)
                .unwrap()
                .signal_pending_anywhere(wasm_posix_shared::signal::SIGWINCH)
        );
    }

    #[test]
    fn fork_plan_admission_failure_does_not_retry_output_or_publish_a_child() {
        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let next_task = table.next_task_id;
        let process_count = table.processes.len();
        let mut allocations = 0;
        {
            let _limit = crate::io_buffer::test_budget(baseline + INITIAL_FORK_STATE_BUFFER_LEN * 2);
            let result = serialize_fork_state_with_allocator(table.get(parent_pid).unwrap(), |length| {
                allocations += 1;
                assert_eq!(length, INITIAL_FORK_STATE_BUFFER_LEN);
                crate::io_buffer::IoBuffer::allocate(length, false, |bytes| {
                    bytes.try_reserve_exact(length).map_err(|_| Errno::ENOMEM)
                })
            });
            assert!(matches!(result, Err(Errno::ENOMEM)));
            assert_eq!(allocations, 1);
            assert_eq!(table.fork_process_for_caller(parent_pid, parent_pid), Err(Errno::ENOMEM));
        }
        assert_eq!(table.next_task_id, next_task);
        assert_eq!(table.processes.len(), process_count);
        assert_eq!(table.get(parent_pid).unwrap().fork_count(), 0);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        let child = table.fork_process_for_caller(parent_pid, parent_pid).unwrap();
        assert!(table.get(child).is_some());
        table.remove_process(child).unwrap();
        table.remove_process(parent_pid).unwrap();
    }

    #[test]
    fn exec_target_kernel_table_removal_fallback_closes_each_lease_once() {
        use crate::exec_target::{PreparedExecOwner, PreparedExecTarget};
        use crate::fd::OpenFileDescRef;
        use crate::lock::FileId;
        use wasm_posix_shared::{WasmStat, WasmStatfs};
        use wasm_posix_shared::flags::O_RDONLY;
        use wasm_posix_shared::mode::S_IFREG;
        use wasm_posix_shared::statfs_flags::ST_NOSUID;

        // Host teardown and forced vfork containment both converge on this
        // table-removal fallback after their route-specific host fences. The
        // vfork marker must not change exact OFD retirement here.
        for (case, vfork_child) in [(0i64, false), (1, true)] {
            let handle = 9_452_100 + case;
            let mut table = ProcessTable::new();
            let pid = table.create_process().unwrap();
            let proc = table.get_mut(pid).unwrap();
            proc.vfork_child = vfork_child;
            let ofd_index = proc.ofd_table.create(
                FileType::Regular,
                O_RDONLY,
                handle,
                b"/bin/retained-removal-target".to_vec(),
            );
            let ofd_id = proc.ofd_table.get(ofd_index).unwrap().ofd_id;
            let target = PreparedExecTarget::new(
                PreparedExecOwner::Process {
                    pid,
                    caller_tid: pid,
                    generation: 0,
                },
                OpenFileDescRef(ofd_index),
                ofd_id,
                Some(FileId::Host { dev: 7, ino: 11 }),
                WasmStat {
                    st_dev: 7,
                    st_ino: 11,
                    st_mode: S_IFREG | 0o755,
                    st_nlink: 1,
                    st_uid: 0,
                    st_gid: 0,
                    st_size: 0,
                    st_atime_sec: 0,
                    st_atime_nsec: 0,
                    st_mtime_sec: 0,
                    st_mtime_nsec: 0,
                    st_ctime_sec: 0,
                    st_ctime_nsec: 0,
                    _pad: 0,
                    st_rdev: 0,
                    st_blksize: 0,
                    st_blocks: 0,
                },
                WasmStatfs {
                    f_type: 1,
                    f_bsize: 4096,
                    f_blocks: 1,
                    f_bfree: 0,
                    f_bavail: 0,
                    f_files: 1,
                    f_ffree: 0,
                    f_fsid: 19,
                    f_namelen: 255,
                    f_frsize: 4096,
                    f_flags: ST_NOSUID,
                    _pad: 0,
                },
                b"/bin/retained-removal-target".to_vec(),
            )
            .unwrap();
            proc.prepared_exec_targets.insert(target).unwrap();

            let removed = table.remove_process(pid).unwrap();
            assert_eq!(
                removed
                    .host_closes
                    .iter()
                    .filter(|&&candidate| candidate == handle)
                    .count(),
                1,
            );
            assert_eq!(crate::ofd::host_handle_ref_count(handle), 0);
        }
    }

    #[test]
    fn vfork_child_credential_mutation_isolated_from_parent_record() {
        use wasm_posix_shared::fork_contract::Mode;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let parent_credentials = Credentials {
            ruid: 1000,
            euid: 0,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[7000, 8000]).unwrap(),
        };
        {
            let parent = table.get_mut(parent_pid).unwrap();
            parent.install_credentials(parent_credentials.clone());
            parent.secure_exec = true;
        }

        let child_pid = table
            .fork_process_for_caller_with_mode(parent_pid, parent_pid, Mode::Vfork)
            .unwrap();
        {
            let child = table.get_mut(child_pid).unwrap();
            assert_eq!(child.credentials(), &parent_credentials);
            assert!(child.secure_exec);
            child.setgroups(&[42, 43]).unwrap();
            child.setresuid(9000, 9001, 9002).unwrap();
            child.secure_exec = false;
        }

        let parent = table.get(parent_pid).unwrap();
        assert_eq!(parent.credentials(), &parent_credentials);
        assert!(parent.secure_exec);
        let child = table.get(child_pid).unwrap();
        assert_eq!(
            (child.real_uid(), child.effective_uid(), child.saved_uid()),
            (9000, 9001, 9002),
        );
        assert_eq!(child.supplementary_groups(), &[42, 43]);
        assert!(!child.secure_exec);
    }

    #[test]
    fn fork_pipe_replay_includes_fds_above_default_nofile_limit() {
        use crate::fd::OpenFileDescRef;
        use wasm_posix_shared::flags::{O_RDONLY, O_WRONLY};

        let mut child = Process::new(100);
        child.fd_table.set_max_fds(4096);
        let read_ofd = child
            .ofd_table
            .create(FileType::Pipe, O_RDONLY, -1, b"pipe-read".to_vec());
        let write_ofd =
            child
                .ofd_table
                .create(FileType::Pipe, O_WRONLY, -1, b"pipe-write".to_vec());
        let read_fd = child
            .fd_table
            .alloc_at_min(OpenFileDescRef(read_ofd), 0, 2048)
            .unwrap();
        let write_fd = child
            .fd_table
            .alloc_at_min(OpenFileDescRef(write_ofd), 0, 2049)
            .unwrap();

        assert_eq!(build_fork_pipe_replay(&child).unwrap().as_slice(), &[(read_fd, write_fd)]);
    }

    #[test]
    fn fork_pipe_replay_refusal_releases_scratch_and_last_consumption_reclaims_credit() {
        use crate::process::test_host::NoopHost;
        let mut child = Process::new(108);
        let mut host = NoopHost;
        let (read_fd, write_fd) = crate::syscalls::sys_pipe(&mut child).unwrap();
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert!(matches!(build_fork_pipe_replay(&child), Err(Errno::ENOMEM)));
        }
        {
            let scratch = 4 * core::mem::size_of::<(usize, i32, bool)>();
            let _limit = crate::io_buffer::test_budget(baseline + scratch);
            assert!(matches!(build_fork_pipe_replay(&child), Err(Errno::ENOMEM)));
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        child.fork_pipe_replay = build_fork_pipe_replay(&child).unwrap();
        assert_eq!(child.fork_pipe_replay.as_slice(), &[(read_fd, write_fd)]);
        assert!(crate::io_buffer::IO_MEMORY.usage().0 > baseline);
        child.fork_child = true;
        assert_eq!(crate::syscalls::sys_pipe(&mut child), Ok((read_fd, write_fd)));
        assert_eq!(child.fork_pipe_replay.capacity(), 0);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        for fd in [read_fd, write_fd] { crate::syscalls::sys_close(&mut child, &mut host, fd).unwrap(); }
    }

    #[test]
    fn fork_pipe_replay_preserves_pipe_order_and_highest_alias_for_each_endpoint() {
        use crate::process::test_host::NoopHost;
        let mut child = Process::new(109);
        let mut host = NoopHost;
        let mut expected = Vec::new();
        let mut descriptors = Vec::new();
        for _ in 0..2 {
            let (read_fd, write_fd) = crate::syscalls::sys_pipe(&mut child).unwrap();
            let alias_read = crate::syscalls::sys_dup(&mut child, read_fd).unwrap();
            let alias_write = crate::syscalls::sys_dup(&mut child, write_fd).unwrap();
            let ofd = child.ofd_table.get(child.fd_table.get(read_fd).unwrap().ofd_ref.0).unwrap();
            expected.push((-(ofd.host_handle + 1), (alias_read, alias_write)));
            descriptors.extend([read_fd, write_fd, alias_read, alias_write]);
        }
        expected.sort_unstable_by_key(|(index, _)| *index);
        let expected: Vec<_> = expected.into_iter().map(|(_, pair)| pair).collect();
        let replay = build_fork_pipe_replay(&child).unwrap();
        assert_eq!(replay.as_slice(), expected.as_slice());
        for fd in descriptors { crate::syscalls::sys_close(&mut child, &mut host, fd).unwrap(); }
    }

    #[test]
    fn failed_fork_replay_preparation_never_acquires_graphics_buffer_references() {
        use crate::ofd::{DriFdState, DriOfdState, KmsFb, KmsFdState, PrimeBoState};
        use crate::fd::OpenFileDescRef;
        let _registry = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for parent_first in [false, true] {
        crate::dri::bo::reset_registry();
        let bos = core::array::from_fn::<_, 4, _>(|_| crate::dri::with_registry(|registry| registry.alloc(32, 32, 32).id));
        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let parent = table.get_mut(parent_pid).unwrap();
        crate::syscalls::sys_pipe(parent).unwrap();
        let render = DriFdState::default();
        render.gem.borrow_mut().handles.insert(1, bos[0]);
        render.gem.borrow_mut().handles.insert(2, bos[1]);
        render.gem.borrow_mut().next_handle = 3;
        let kms = KmsFdState::default();
        // Framebuffer names are machine-wide; this fixture owns the file's entry.
        kms.fbs.borrow_mut().insert(1, KmsFb { bo_id: bos[2], width: 32, height: 32, pixel_format: 0, stride: 128, offset: 0, flags: 0 });
        let mut graphics_indices = Vec::new();
        for state in [
            DriOfdState::RenderNode(render),
            DriOfdState::Card { dri: DriFdState::default(), kms: kms.into() },
            DriOfdState::PrimeBo(PrimeBoState { bo_id: bos[3], cookie: 71 }),
        ] {
            let index = parent.ofd_table.create(FileType::CharDevice, 0,
                crate::ofd::PRIME_FD_HOST_HANDLE, b"/dev/dri/test-inheritance".to_vec());
            parent.ofd_table.get_mut(index).unwrap().dri_state = Some(crate::IoBox::new(state));
            parent.fd_table.alloc(OpenFileDescRef(index), 0).unwrap();
            graphics_indices.push(index);
        }
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let process_count = table.processes.len();
        for allocation in [1, 2] {
            FAIL_FORK_REPLAY_ALLOCATION.with(|remaining| remaining.set(Some(allocation)));
            let result = table.fork_process_for_caller(parent_pid, parent_pid);
            assert_eq!(FAIL_FORK_REPLAY_ALLOCATION.with(|remaining| remaining.replace(None)), Some(0));
            assert_eq!(result, Err(Errno::ENOMEM));
            assert_eq!(table.processes.len(), process_count);
            assert_eq!(table.get(parent_pid).unwrap().fork_count(), 0);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
            for bo in bos { assert_eq!(crate::dri::with_registry(|registry| registry.get(bo).map(|buffer| buffer.refcount)), Some(1)); }
        }
        let child_pid = table.fork_process_for_caller(parent_pid, parent_pid).unwrap();
        assert_eq!(table.get(parent_pid).unwrap().fork_count(), 1);
        // GEM names and framebuffer entries belong to one shared DRM file;
        // fork adds a file alias, not another BO hold per name. PRIME is an
        // independently copied sidecar and still needs its second hold.
        for (bo, expected) in bos.into_iter().zip([1, 1, 1, 2]) {
            assert_eq!(crate::dri::with_registry(|registry| registry.get(bo).map(|buffer| buffer.refcount)), Some(expected));
        }
        {
            let parent = table.get(parent_pid).unwrap();
            let child = table.get(child_pid).unwrap();
            for &index in &graphics_indices {
                assert_eq!(parent.ofd_table.get(index).unwrap().ofd_id, child.ofd_table.get(index).unwrap().ofd_id);
            }
            let render_index = graphics_indices[0];
            let source = parent.ofd_table.get(render_index).unwrap().dri().unwrap();
            let inherited = child.ofd_table.get(render_index).unwrap().dri().unwrap();
            assert!(core::ptr::eq(&*source.gem.borrow(), &*inherited.gem.borrow()));
            assert_eq!(inherited.gem.borrow().handles.get(&1), Some(&bos[0]));
            assert_eq!(inherited.gem.borrow().handles.get(&2), Some(&bos[1]));
            let kms_index = graphics_indices[1];
            let source = parent.ofd_table.get(kms_index).unwrap().kms().unwrap();
            let inherited = child.ofd_table.get(kms_index).unwrap().kms().unwrap();
            assert!(core::ptr::eq(&*source, &*inherited));
            assert!(core::ptr::eq(&*source.fbs.borrow(), &*inherited.fbs.borrow()));
            assert_eq!(inherited.fbs.borrow().get(&1).unwrap().bo_id, bos[2]);
        }
        let (first, survivor) = if parent_first { (parent_pid, child_pid) } else { (child_pid, parent_pid) };
        let mut host = crate::process::test_host::NoopHost;
        {
            let (proc, locks) = table.process_and_advisory_locks(first).unwrap();
            crate::syscalls::sys_exit_with_locks(proc, locks, &mut host, 0);
        }
        table.remove_process(first).unwrap();
        for bo in bos { assert_eq!(crate::dri::with_registry(|registry| registry.get(bo).map(|buffer| buffer.refcount)), Some(1)); }
        // The remaining real descriptor graph must still name every buffer,
        // including when the original parent was the process removed first.
        {
            let survivor = table.get(survivor).unwrap();
            let render = survivor.ofd_table.get(graphics_indices[0]).unwrap().dri().unwrap();
            assert_eq!(render.gem.borrow().handles.get(&1), Some(&bos[0]));
            assert_eq!(render.gem.borrow().handles.get(&2), Some(&bos[1]));
            assert_eq!(survivor.ofd_table.get(graphics_indices[1]).unwrap().kms().unwrap().fbs.borrow().get(&1).unwrap().bo_id, bos[2]);
            assert!(matches!(survivor.ofd_table.get(graphics_indices[2]).unwrap().dri_state.as_deref(), Some(DriOfdState::PrimeBo(prime)) if prime.bo_id == bos[3]));
        }
        {
            let (proc, locks) = table.process_and_advisory_locks(survivor).unwrap();
            crate::syscalls::sys_exit_with_locks(proc, locks, &mut host, 0);
        }
        table.remove_process(survivor).unwrap();
        for bo in bos { assert!(crate::dri::with_registry(|registry| registry.get(bo).is_none())); }
        }
    }

    #[test]
    fn exited_parent_cannot_fork_or_spawn() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        assert_eq!(table.create_process().unwrap(), 100);
        table.get_mut(100).unwrap().state = crate::process::ProcessState::Exited;

        assert_eq!(table.fork_process_for_caller(100, 100), Err(Errno::ESRCH));
        let mut host = NoopHost;
        assert_eq!(
            table.spawn_child_for_caller(
                100,
                100,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            ),
            Err(Errno::ESRCH),
        );
    }

    #[test]
    fn stopped_parent_can_finish_spawn_after_async_resolution() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::signal::SIGSTOP;

        let mut table = ProcessTable::new();
        assert_eq!(table.create_process().unwrap(), 100);
        assert!(table.get_mut(100).unwrap().record_stop(SIGSTOP));

        // The host resolves a posix_spawn executable asynchronously. A stop
        // can land during that await; the parent remains a live process and
        // the resolved continuation must still be allowed to create its child.
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                100,
                100,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .expect("stopped parent remains eligible to complete spawn");

        assert_eq!(table.get(100).unwrap().state, ProcessState::Stopped);
        assert_eq!(table.get(child_pid).unwrap().ppid, 100);
        assert_eq!(table.get(child_pid).unwrap().state, ProcessState::Running);
    }

    #[test]
    fn spawn_recomputes_child_ofd_refs_without_inheriting_a_sibling_retry_pin() {
        use crate::fd::OpenFileDescRef;
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::flags::O_RDONLY;

        const HANDLE: i64 = 9_470_001;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let caller_tid = table
            .create_thread(parent_pid, parent_pid, 0x1000, 0, 0)
            .unwrap();
        let mut host = NoopHost;
        let (fd, ofd_index, token) = {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            let ofd_index = parent.ofd_table.create(
                FileType::Regular,
                O_RDONLY,
                HANDLE,
                b"/retry-pinned".to_vec(),
            );
            let fd = parent
                .fd_table
                .alloc(OpenFileDescRef(ofd_index), 0)
                .unwrap();
            let token = crate::syscalls::ensure_blocking_retry_ofd_binding(
                parent,
                locks,
                &mut host,
                parent_pid,
                3,
                fd,
                None,
            )
            .unwrap();
            assert_eq!(parent.ofd_table.get(ofd_index).unwrap().ref_count, 2);
            (fd, ofd_index, token)
        };

        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                caller_tid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        let child = table.get(child_pid).unwrap();
        assert_eq!(child.blocked_retries.binding_count(), 0);
        assert_eq!(child.ofd_table.get(ofd_index).unwrap().ref_count, 1);

        {
            let (child, locks) = table
                .process_and_advisory_locks(child_pid)
                .unwrap();
            crate::syscalls::sys_close_with_locks(child, locks, &mut host, fd).unwrap();
            assert!(child.ofd_table.get(ofd_index).is_none());
        }
        assert_eq!(crate::ofd::host_handle_ref_count(HANDLE), 1);

        {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            crate::syscalls::release_blocking_retry_binding(
                parent,
                locks,
                &mut host,
                parent_pid,
                token,
            )
            .unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, fd).unwrap();
        }
        assert_eq!(crate::ofd::host_handle_ref_count(HANDLE), 0);
    }

    #[test]
    fn fork_and_spawn_exclude_retry_only_ofd_and_socket_state() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::socket::{AF_INET, SOCK_DGRAM};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let caller_tid = table
            .create_thread(parent_pid, parent_pid, 0x1000, 0, 0)
            .unwrap();
        let mut host = NoopHost;
        let (ofd_index, socket_index, token) = {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            let fd =
                crate::syscalls::sys_socket(parent, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();
            let ofd_index = parent.fd_table.get(fd).unwrap().ofd_ref.0;
            let socket_index = crate::socket::SocketTable::index_from_ofd_handle(
                parent.ofd_table.get(ofd_index).unwrap().host_handle,
            )
            .unwrap();
            let token = crate::syscalls::ensure_blocking_retry_ofd_binding(
                parent,
                locks,
                &mut host,
                parent_pid,
                56,
                fd,
                None,
            )
            .unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, fd).unwrap();
            assert!(parent.ofd_table.get(ofd_index).is_some());
            assert!(parent.sockets.get(socket_index).is_some());
            (ofd_index, socket_index, token)
        };

        let fork_pid = table
            .fork_process_for_caller(parent_pid, caller_tid)
            .unwrap();
        let mut host = NoopHost;
        let spawn_pid = table
            .spawn_child_for_caller(
                parent_pid,
                caller_tid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        for child_pid in [fork_pid, spawn_pid] {
            let child = table.get(child_pid).unwrap();
            assert_eq!(child.blocked_retries.binding_count(), 0);
            assert!(child.ofd_table.get(ofd_index).is_none());
            assert!(child.sockets.get(socket_index).is_none());
        }

        let (parent, locks) = table
            .process_and_advisory_locks(parent_pid)
            .unwrap();
        crate::syscalls::release_blocking_retry_binding(
            parent,
            locks,
            &mut host,
            parent_pid,
            token,
        )
        .unwrap();
        assert!(parent.ofd_table.get(ofd_index).is_none());
        assert!(parent.sockets.get(socket_index).is_none());
    }

    #[test]
    fn fork_clofork_unix_datagram_peer_is_reachable_until_its_last_close() {
        use crate::process::test_host::NoopHost;
        use wasm_posix_shared::fd_flags::FD_CLOFORK;
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM};

        const ABSTRACT_PATH: &[u8] = b"\0kandelo-clofork-peer-proxy";

        let registry = unsafe { crate::unix_socket::global_unix_socket_registry() };
        registry.unregister(ABSTRACT_PATH);

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let (source_fd, peer_fd, peer_index) = {
            let parent = table.get_mut(parent_pid).unwrap();
            let source_fd =
                crate::syscalls::sys_socket(parent, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let peer_fd =
                crate::syscalls::sys_socket(parent, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let mut address = vec![0u8; 2 + ABSTRACT_PATH.len()];
            address[0] = AF_UNIX as u8;
            address[2..].copy_from_slice(ABSTRACT_PATH);
            crate::syscalls::sys_bind(parent, &mut host, peer_fd, &address).unwrap();
            crate::syscalls::sys_connect(parent, &mut host, source_fd, &address).unwrap();
            parent.fd_table.get_mut(peer_fd).unwrap().fd_flags |= FD_CLOFORK;

            let peer_ofd_index = parent.fd_table.get(peer_fd).unwrap().ofd_ref.0;
            let peer_index = crate::socket::SocketTable::index_from_ofd_handle(
                parent.ofd_table.get(peer_ofd_index).unwrap().host_handle,
            )
            .unwrap();
            (source_fd, peer_fd, peer_index)
        };

        let child_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();
        let child = table.get(child_pid).unwrap();
        assert!(child.fd_table.get(source_fd).is_ok());
        assert!(child.fd_table.get(peer_fd).is_err());
        assert!(
            child.sockets.get(peer_index).is_none(),
            "a non-inherited peer must not survive as a fake local endpoint"
        );

        let owner = unsafe { crate::unix_socket::global_unix_socket_registry() }
            .lookup(ABSTRACT_PATH)
            .unwrap();
        assert_eq!(owner, table.get(parent_pid).unwrap().sockets.get(peer_index).unwrap().endpoint_id);

        assert_eq!(
            crate::syscalls::sys_send(table.get_mut(child_pid).unwrap(), &mut host, source_fd, b"live", 0),
            Ok(4),
        );
        let mut received = [0; 4];
        assert_eq!(
            crate::syscalls::sys_recv(table.get_mut(parent_pid).unwrap(), &mut host, peer_fd, &mut received, 0),
            Ok(4),
        );
        assert_eq!(&received, b"live");

        {
            let (parent, locks) = table.process_and_advisory_locks(parent_pid).unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, peer_fd).unwrap();
        }
        assert!(
            unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(ABSTRACT_PATH)
                .is_none(),
            "closing the sole owning descriptor must not reveal a child proxy as an owner"
        );
        assert_eq!(
            crate::syscalls::sys_send(
                table.get_mut(child_pid).unwrap(),
                &mut host,
                source_fd,
                b"orphan",
                0,
            ),
            Err(Errno::ECONNREFUSED),
            "a child must not report success by queueing into an unreachable proxy"
        );
        {
            let (child, locks) = table.process_and_advisory_locks(child_pid).unwrap();
            crate::syscalls::sys_close_with_locks(child, locks, &mut host, source_fd).unwrap();
            assert!(child.sockets.get(peer_index).is_none());
        }

        table.remove_process(child_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
        unsafe { crate::unix_socket::global_unix_socket_registry() }.unregister(ABSTRACT_PATH);
    }

    #[test]
    fn fork_and_spawn_drop_a_connected_unix_datagram_peer_owned_only_by_retry() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM};

        const ABSTRACT_PATH: &[u8] = b"\0kandelo-retry-only-connected-peer";

        unsafe { crate::unix_socket::global_unix_socket_registry() }.unregister(ABSTRACT_PATH);

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let caller_tid = table
            .create_thread(parent_pid, parent_pid, 0x1000, 0, 0)
            .unwrap();
        let mut host = NoopHost;
        let (source_fd, peer_fd, source_index, peer_index, token) = {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            let source_fd =
                crate::syscalls::sys_socket(parent, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let peer_fd =
                crate::syscalls::sys_socket(parent, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let mut address = vec![0u8; 2 + ABSTRACT_PATH.len()];
            address[0] = AF_UNIX as u8;
            address[2..].copy_from_slice(ABSTRACT_PATH);
            crate::syscalls::sys_bind(parent, &mut host, peer_fd, &address).unwrap();
            crate::syscalls::sys_connect(parent, &mut host, source_fd, &address).unwrap();

            let source_ofd = parent.fd_table.get(source_fd).unwrap().ofd_ref.0;
            let source_index = crate::socket::SocketTable::index_from_ofd_handle(
                parent.ofd_table.get(source_ofd).unwrap().host_handle,
            )
            .unwrap();
            let peer_ofd = parent.fd_table.get(peer_fd).unwrap().ofd_ref.0;
            let peer_index = crate::socket::SocketTable::index_from_ofd_handle(
                parent.ofd_table.get(peer_ofd).unwrap().host_handle,
            )
            .unwrap();
            let token = crate::syscalls::ensure_blocking_retry_ofd_binding(
                parent,
                locks,
                &mut host,
                parent_pid,
                56,
                peer_fd,
                None,
            )
            .unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, peer_fd).unwrap();
            assert!(parent.sockets.get(peer_index).is_some());
            (source_fd, peer_fd, source_index, peer_index, token)
        };

        let fork_pid = table
            .fork_process_for_caller(parent_pid, caller_tid)
            .unwrap();
        let spawn_pid = table
            .spawn_child_for_caller(
                parent_pid,
                caller_tid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        for child_pid in [fork_pid, spawn_pid] {
            let child = table.get(child_pid).unwrap();
            assert!(child.fd_table.get(source_fd).is_ok());
            assert!(child.fd_table.get(peer_fd).is_err());
            assert!(child.sockets.get(peer_index).is_none());
            let parent = table.get(parent_pid).unwrap();
            assert_eq!(
                child.sockets.get(source_index).unwrap().endpoint_id,
                parent.sockets.get(source_index).unwrap().endpoint_id,
            );
        }

        {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            crate::syscalls::release_blocking_retry_binding(
                parent,
                locks,
                &mut host,
                parent_pid,
                token,
            )
            .unwrap();
            assert!(parent.sockets.get(peer_index).is_none());
        }
        assert!(
            unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(ABSTRACT_PATH)
                .is_none()
        );

        for child_pid in [fork_pid, spawn_pid] {
            assert_eq!(
                crate::syscalls::sys_send(
                    table.get_mut(child_pid).unwrap(),
                    &mut host,
                    source_fd,
                    b"orphan",
                    0,
                ),
                Err(Errno::ECONNREFUSED)
            );
        }

        table.remove_process(fork_pid).unwrap();
        table.remove_process(spawn_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
        unsafe { crate::unix_socket::global_unix_socket_registry() }.unregister(ABSTRACT_PATH);
    }

    #[test]
    fn fork_preserves_both_owned_unix_datagram_socketpair_roots() {
        use crate::process::test_host::NoopHost;
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let (sender_fd, receiver_fd) = crate::syscalls::sys_socketpair(
            table.get_mut(parent_pid).unwrap(),
            &mut host,
            AF_UNIX,
            SOCK_DGRAM,
            0,
        )
        .unwrap();

        let child_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();
        assert_eq!(
            crate::syscalls::sys_send(
                table.get_mut(child_pid).unwrap(),
                &mut host,
                sender_fd,
                b"owned-pair",
                0,
            ),
            Ok(10)
        );
        let mut received = [0u8; 16];
        assert_eq!(
            crate::syscalls::sys_recv(
                table.get_mut(child_pid).unwrap(),
                &mut host,
                receiver_fd,
                &mut received,
                0,
            ),
            Ok(10)
        );
        assert_eq!(&received[..10], b"owned-pair");

        table.remove_process(child_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
    }

    #[test]
    fn forked_socket_observes_live_options_and_survives_parent_close() {
        use crate::process::test_host::NoopHost;
        use crate::syscalls::{
            sys_close, sys_getsockopt_timeout, sys_recv, sys_send, sys_setsockopt_timeout, sys_socketpair,
        };
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_STREAM, SO_RCVTIMEO, SO_SNDTIMEO};

        let mut table = ProcessTable::new();
        let mut host = NoopHost;
        let parent_pid = table.create_process().unwrap();
        let (sender, receiver) =
            sys_socketpair(table.get_mut(parent_pid).unwrap(), &mut host, AF_UNIX, SOCK_STREAM, 0).unwrap();
        let child_pid = table.fork_process_for_caller(parent_pid, parent_pid).unwrap();

        let parent = table.get_mut(parent_pid).unwrap();
        sys_setsockopt_timeout(parent, sender, SO_RCVTIMEO, 2_000_000).unwrap();
        let child = table.get_mut(child_pid).unwrap();
        assert_eq!(sys_getsockopt_timeout(child, sender, SO_RCVTIMEO), Ok(2_000_000));
        sys_setsockopt_timeout(child, sender, SO_SNDTIMEO, 3_000_000).unwrap();
        let parent = table.get_mut(parent_pid).unwrap();
        assert_eq!(sys_getsockopt_timeout(parent, sender, SO_SNDTIMEO), Ok(3_000_000));
        sys_close(parent, &mut host, sender).unwrap();

        let child = table.get_mut(child_pid).unwrap();
        assert_eq!(sys_send(child, &mut host, sender, b"x", 0), Ok(1));
        let mut byte = [0];
        let parent = table.get_mut(parent_pid).unwrap();
        assert_eq!(sys_recv(parent, &mut host, receiver, &mut byte, 0), Ok(1));
        assert_eq!(&byte, b"x");
        table.remove_process(child_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
    }

    #[test]
    fn fork_clofork_stream_keeps_data_and_urgent_delivery_to_parent() {
        use crate::process::test_host::NoopHost;
        use wasm_posix_shared::fd_flags::FD_CLOFORK;
        use wasm_posix_shared::socket::{
            AF_UNIX, MSG_NOSIGNAL, MSG_OOB, SOCK_STREAM,
        };

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let (sender_fd, receiver_fd, receiver_index) = {
            let parent = table.get_mut(parent_pid).unwrap();
            let (sender_fd, receiver_fd) = crate::syscalls::sys_socketpair(
                parent,
                &mut host,
                AF_UNIX,
                SOCK_STREAM,
                0,
            )
            .unwrap();
            parent.fd_table.get_mut(receiver_fd).unwrap().fd_flags |= FD_CLOFORK;
            let receiver_ofd = parent.fd_table.get(receiver_fd).unwrap().ofd_ref.0;
            let receiver_index = crate::socket::SocketTable::index_from_ofd_handle(
                parent.ofd_table.get(receiver_ofd).unwrap().host_handle,
            )
            .unwrap();
            (sender_fd, receiver_fd, receiver_index)
        };

        let child_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();
        let child = table.get(child_pid).unwrap();
        assert!(child.fd_table.get(sender_fd).is_ok());
        assert!(child.fd_table.get(receiver_fd).is_err());
        assert!(child.sockets.get(receiver_index).is_none());

        assert_eq!(
            crate::syscalls::sys_send(
                table.get_mut(child_pid).unwrap(),
                &mut host,
                sender_fd,
                b"pipe-data",
                0,
            ),
            Ok(9)
        );
        let mut received = [0u8; 16];
        assert_eq!(
            crate::syscalls::sys_recv(
                table.get_mut(parent_pid).unwrap(),
                &mut host,
                receiver_fd,
                &mut received,
                0,
            ),
            Ok(9)
        );
        assert_eq!(&received[..9], b"pipe-data");

        assert_eq!(
            crate::syscalls::sys_send(
                table.get_mut(child_pid).unwrap(),
                &mut host,
                sender_fd,
                b"X",
                MSG_OOB | MSG_NOSIGNAL,
            ),
            Ok(1)
        );
        let parent = table.get_mut(parent_pid).unwrap();
        assert_eq!(
            crate::syscalls::sys_recv(parent, &mut host, receiver_fd, &mut received, MSG_OOB),
            Ok(1)
        );
        assert_eq!(received[0], b'X');

        table.remove_process(child_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
    }

    #[test]
    fn inherited_unix_registry_owner_is_deduplicated_across_fd_aliases() {
        use crate::process::test_host::NoopHost;
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM};

        const ABSTRACT_PATH: &[u8] = b"\0kandelo-inherited-alias-owner";

        unsafe { crate::unix_socket::global_unix_socket_registry() }.unregister(ABSTRACT_PATH);

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let (bound_fd, alias_fd, socket_index) = {
            let parent = table.get_mut(parent_pid).unwrap();
            let bound_fd =
                crate::syscalls::sys_socket(parent, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let mut address = vec![0u8; 2 + ABSTRACT_PATH.len()];
            address[0] = AF_UNIX as u8;
            address[2..].copy_from_slice(ABSTRACT_PATH);
            crate::syscalls::sys_bind(parent, &mut host, bound_fd, &address).unwrap();
            let alias_fd = crate::syscalls::sys_dup(parent, bound_fd).unwrap();
            let ofd_index = parent.fd_table.get(bound_fd).unwrap().ofd_ref.0;
            let socket_index = crate::socket::SocketTable::index_from_ofd_handle(
                parent.ofd_table.get(ofd_index).unwrap().host_handle,
            )
            .unwrap();
            (bound_fd, alias_fd, socket_index)
        };

        let child_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();

        {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, bound_fd).unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, alias_fd).unwrap();
        }
        let owner = unsafe { crate::unix_socket::global_unix_socket_registry() }
            .lookup(ABSTRACT_PATH)
            .unwrap();
        assert_eq!(owner, table.get(child_pid).unwrap().sockets.get(socket_index).unwrap().endpoint_id);

        {
            let (child, locks) = table.process_and_advisory_locks(child_pid).unwrap();
            crate::syscalls::sys_close_with_locks(child, locks, &mut host, bound_fd).unwrap();
            let owner = unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(ABSTRACT_PATH)
                .unwrap();
            assert_eq!(owner, child.sockets.get(socket_index).unwrap().endpoint_id);
            crate::syscalls::sys_close_with_locks(child, locks, &mut host, alias_fd).unwrap();
        }
        assert!(
            unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(ABSTRACT_PATH)
                .is_none()
        );

        table.remove_process(child_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
        unsafe { crate::unix_socket::global_unix_socket_registry() }.unregister(ABSTRACT_PATH);
    }

    #[test]
    fn inherited_unix_owner_follows_rename_while_old_name_is_reused() {
        use crate::fd::OpenFileDescRef;
        use crate::process::test_host::NoopHost;
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};
        use wasm_posix_shared::fd_flags::FD_CLOFORK;
        use wasm_posix_shared::flags::O_RDWR;

        const OLD_NAME: &[u8] = b"/tmp/kandelo-owner-before-rename.sock";
        const NEW_NAME: &[u8] = b"/tmp/kandelo-owner-after-rename.sock";

        let registry = unsafe { crate::unix_socket::global_unix_socket_registry() };
        registry.unregister(OLD_NAME);
        registry.unregister(NEW_NAME);

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let (renamed_fd, renamed_index, reused_fd, reused_index) = {
            let parent = table.get_mut(parent_pid).unwrap();
            let mut renamed_socket =
                SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0);
            renamed_socket.set_unix_bind_path(crate::IoBuffer::copy_from(OLD_NAME).unwrap()).unwrap();
            renamed_socket.state = SocketState::Bound;
            let renamed_index = parent.sockets.alloc(renamed_socket);
            let renamed_ofd = parent.ofd_table.create(
                FileType::Socket,
                O_RDWR,
                -((renamed_index as i64) + 1),
                b"/dev/socket".to_vec(),
            );
            let renamed_fd = parent
                .fd_table
                .alloc(OpenFileDescRef(renamed_ofd), 0)
                .unwrap();
            assert!(
                unsafe { crate::unix_socket::global_unix_socket_registry() }.register(
                    OLD_NAME.to_vec(),
                    parent.sockets.get(renamed_index).unwrap().endpoint_id,
                )
            );

            assert!(
                unsafe { crate::unix_socket::global_unix_socket_registry() }
                    .rename_path(OLD_NAME, NEW_NAME)
            );

            let mut reused_socket =
                SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0);
            reused_socket.set_unix_bind_path(crate::IoBuffer::copy_from(OLD_NAME).unwrap()).unwrap();
            reused_socket.state = SocketState::Bound;
            let reused_index = parent.sockets.alloc(reused_socket);
            let reused_ofd = parent.ofd_table.create(
                FileType::Socket,
                O_RDWR,
                -((reused_index as i64) + 1),
                b"/dev/socket".to_vec(),
            );
            let reused_fd = parent
                .fd_table
                .alloc(OpenFileDescRef(reused_ofd), 0)
                .unwrap();
            parent.fd_table.get_mut(reused_fd).unwrap().fd_flags |= FD_CLOFORK;
            assert!(
                unsafe { crate::unix_socket::global_unix_socket_registry() }.register(
                    OLD_NAME.to_vec(),
                    parent.sockets.get(reused_index).unwrap().endpoint_id,
                )
            );
            (renamed_fd, renamed_index, reused_fd, reused_index)
        };

        let child_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();
        assert!(table.get(child_pid).unwrap().fd_table.get(renamed_fd).is_ok());
        assert!(table.get(child_pid).unwrap().fd_table.get(reused_fd).is_err());

        {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, renamed_fd).unwrap();
        }
        let renamed_owner = unsafe { crate::unix_socket::global_unix_socket_registry() }
            .lookup(NEW_NAME)
            .unwrap();
        assert_eq!(
            renamed_owner,
            table.get(child_pid).unwrap().sockets.get(renamed_index).unwrap().endpoint_id
        );
        let reused_owner = unsafe { crate::unix_socket::global_unix_socket_registry() }
            .lookup(OLD_NAME)
            .unwrap();
        assert_eq!(
            reused_owner,
            table.get(parent_pid).unwrap().sockets.get(reused_index).unwrap().endpoint_id
        );

        {
            let (child, locks) = table.process_and_advisory_locks(child_pid).unwrap();
            crate::syscalls::sys_close_with_locks(child, locks, &mut host, renamed_fd).unwrap();
        }
        assert!(
            unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(NEW_NAME)
                .is_none()
        );
        {
            let (parent, locks) = table
                .process_and_advisory_locks(parent_pid)
                .unwrap();
            crate::syscalls::sys_close_with_locks(parent, locks, &mut host, reused_fd).unwrap();
        }
        assert!(
            unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(OLD_NAME)
                .is_none()
        );

        table.remove_process(child_pid).unwrap();
        table.remove_process(parent_pid).unwrap();
        let registry = unsafe { crate::unix_socket::global_unix_socket_registry() };
        registry.unregister(OLD_NAME);
        registry.unregister(NEW_NAME);
    }

    #[test]
    fn invalid_socket_root_fails_before_any_inherited_authority_is_mutated() {
        use crate::socket::{SocketDomain, SocketInfo, SocketType};
        use wasm_posix_shared::flags::{O_RDONLY, O_RDWR};

        const ABSTRACT_PATH: &[u8] = b"\0kandelo-invalid-root-atomicity";
        const HOST_HANDLE: i64 = 9_490_001;
        const PARENT_PID: u32 = 9_490_010;
        const CHILD_PID: u32 = 9_490_011;

        let registry = unsafe { crate::unix_socket::global_unix_socket_registry() };
        registry.unregister(ABSTRACT_PATH);
        assert!(registry.register(ABSTRACT_PATH.to_vec(), u64::from(PARENT_PID)));

        let mut child = Process::new(CHILD_PID);
        let socket_index = child.sockets.alloc(SocketInfo::new(
            SocketDomain::Unix,
            SocketType::Dgram,
            0,
        ));
        assert_eq!(socket_index, 0);
        child.sockets.get(socket_index).unwrap()
            .set_unix_bind_path(crate::IoBuffer::copy_from(ABSTRACT_PATH).unwrap()).unwrap();
        child.ofd_table.create(
            FileType::Regular,
            O_RDONLY,
            HOST_HANDLE,
            b"/host-backed".to_vec(),
        );
        child.ofd_table.create(
            FileType::Socket,
            O_RDWR,
            -((socket_index as i64) + 1),
            b"/dev/socket".to_vec(),
        );
        child.ofd_table.create(
            FileType::Socket,
            O_RDWR,
            -100,
            b"/dev/socket".to_vec(),
        );

        assert_eq!(
            bump_inherited_resource_refcounts(PARENT_PID, &child),
            Err(Errno::EBADF)
        );
        assert_eq!(crate::ofd::host_handle_ref_count(HOST_HANDLE), 0);
        let owner = unsafe { crate::unix_socket::global_unix_socket_registry() }
            .lookup(ABSTRACT_PATH)
            .unwrap();
        assert_eq!(owner, u64::from(PARENT_PID));

        unsafe { crate::unix_socket::global_unix_socket_registry() }
            .retire_endpoint(u64::from(PARENT_PID));
        assert!(
            unsafe { crate::unix_socket::global_unix_socket_registry() }
                .lookup(ABSTRACT_PATH)
                .is_none()
        );
    }

    #[test]
    fn spawn_reopens_inherited_directory_without_owning_the_parent_iterator() {
        use crate::fd::OpenFileDescRef;
        use crate::ofd::PendingDirEntry;
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::flags::O_RDONLY;

        const BACKING_HANDLE: i64 = 9_450_010;
        const ITERATOR_HANDLE: i64 = 9_450_011;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let inherited_fd = {
            let parent = table.get_mut(parent_pid).unwrap();
            let ofd_idx = parent.ofd_table.create(
                FileType::Directory,
                O_RDONLY,
                BACKING_HANDLE,
                b"/inherited-directory".to_vec(),
            );
            let ofd = parent.ofd_table.get_mut(ofd_idx).unwrap();
            ofd.set_directory_offset(4);
            ofd.dir_host_handle = ITERATOR_HANDLE;
            ofd.dir_synth_state = 2;
            ofd.dir_entry_offset = 4;
            ofd.dir_pending_entry = Some(PendingDirEntry::new(77, 8, b"pending").unwrap());
            parent.fd_table.alloc(OpenFileDescRef(ofd_idx), 0).unwrap()
        };

        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        let child_entry = table
            .get(child_pid)
            .unwrap()
            .fd_table
            .get(inherited_fd)
            .unwrap();
        let child_ofd = table
            .get(child_pid)
            .unwrap()
            .ofd_table
            .get(child_entry.ofd_ref.0)
            .unwrap();
        assert_eq!(child_ofd.offset(), 4);
        assert_eq!(child_ofd.dir_entry_offset, 4);
        assert_eq!(child_ofd.dir_synth_state, 2);
        assert_eq!(child_ofd.dir_host_handle, -1);
        assert!(child_ofd.dir_pending_entry.is_none());

        let parent_entry = table
            .get(parent_pid)
            .unwrap()
            .fd_table
            .get(inherited_fd)
            .unwrap();
        let parent_ofd = table
            .get(parent_pid)
            .unwrap()
            .ofd_table
            .get(parent_entry.ofd_ref.0)
            .unwrap();
        assert_eq!(parent_ofd.dir_host_handle, ITERATOR_HANDLE);
        assert_eq!(
            parent_ofd.dir_pending_entry.as_ref().unwrap().name(),
            b"pending"
        );

        // Crash/rollback-style child cleanup must not close the iterator that
        // remains owned by the parent. Parent cleanup releases it exactly once.
        let child_cleanup = table.remove_process(child_pid).unwrap();
        assert!(!child_cleanup.host_dir_closes.contains(&ITERATOR_HANDLE));
        let parent_cleanup = table.remove_process(parent_pid).unwrap();
        assert_eq!(
            parent_cleanup
                .host_dir_closes
                .iter()
                .filter(|&&handle| handle == ITERATOR_HANDLE)
                .count(),
            1,
        );
    }

    #[test]
    fn fork_reopens_inherited_directory_without_owning_the_parent_iterator() {
        use crate::fd::OpenFileDescRef;
        use crate::ofd::PendingDirEntry;
        use wasm_posix_shared::flags::O_RDONLY;

        const BACKING_HANDLE: i64 = 9_451_010;
        const ITERATOR_HANDLE: i64 = 9_451_011;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let inherited_fd = {
            let parent = table.get_mut(parent_pid).unwrap();
            let ofd_idx = parent.ofd_table.create(
                FileType::Directory,
                O_RDONLY,
                BACKING_HANDLE,
                b"/forked-directory".to_vec(),
            );
            let ofd = parent.ofd_table.get_mut(ofd_idx).unwrap();
            ofd.set_directory_offset(3);
            ofd.dir_host_handle = ITERATOR_HANDLE;
            ofd.dir_synth_state = 2;
            ofd.dir_entry_offset = 3;
            ofd.dir_pending_entry = Some(PendingDirEntry::new(88, 8, b"next").unwrap());
            parent.fd_table.alloc(OpenFileDescRef(ofd_idx), 0).unwrap()
        };

        let child_pid = table
            .fork_process_for_caller(parent_pid, parent_pid)
            .unwrap();

        let child_entry = table
            .get(child_pid)
            .unwrap()
            .fd_table
            .get(inherited_fd)
            .unwrap();
        let child_ofd = table
            .get(child_pid)
            .unwrap()
            .ofd_table
            .get(child_entry.ofd_ref.0)
            .unwrap();
        assert_eq!(child_ofd.offset(), 3);
        assert_eq!(child_ofd.dir_entry_offset, 3);
        assert_eq!(child_ofd.dir_host_handle, -1);
        assert!(child_ofd.dir_pending_entry.is_none());

        let child_cleanup = table.remove_process(child_pid).unwrap();
        assert!(!child_cleanup.host_dir_closes.contains(&ITERATOR_HANDLE));
        let parent_cleanup = table.remove_process(parent_pid).unwrap();
        assert_eq!(
            parent_cleanup
                .host_dir_closes
                .iter()
                .filter(|&&handle| handle == ITERATOR_HANDLE)
                .count(),
            1,
        );
    }

    #[test]
    fn fork_modes_share_mutable_ofd_state_with_exact_lifetime() {
        use crate::fd::OpenFileDescRef;
        use wasm_posix_shared::flags::{O_APPEND, O_NONBLOCK, O_RDWR};
        use wasm_posix_shared::fork_contract::Mode;

        for mode in [Mode::Fork, Mode::Vfork] {
            let mut table = ProcessTable::new();
            let parent_pid = table.create_process().unwrap();
            let ofd_idx = {
                let parent = table.get_mut(parent_pid).unwrap();
                let ofd_idx = parent.ofd_table.create(
                    FileType::Regular,
                    O_RDWR,
                    9_452_010,
                    b"/shared-ofd".to_vec(),
                );
                parent
                    .fd_table
                    .alloc(OpenFileDescRef(ofd_idx), 0)
                    .unwrap();
                let ofd = parent.ofd_table.get_mut(ofd_idx).unwrap();
                ofd.set_offset(4);
                ofd.set_owner_pid(parent_pid);
                assert_eq!(ofd.shared_state_ref_count(), 1);
                ofd_idx
            };

            let child_pid = table
                .fork_process_for_caller_with_mode(parent_pid, parent_pid, mode)
                .unwrap();
            assert_eq!(
                table
                    .get(parent_pid)
                    .unwrap()
                    .ofd_table
                    .get(ofd_idx)
                    .unwrap()
                    .shared_state_ref_count(),
                2,
            );

            {
                let child_ofd = table
                    .get_mut(child_pid)
                    .unwrap()
                    .ofd_table
                    .get_mut(ofd_idx)
                    .unwrap();
                child_ofd.set_offset(17);
                child_ofd.set_status_flags_raw(O_RDWR | O_NONBLOCK);
                child_ofd.set_owner_pid(child_pid);
            }
            let parent_ofd = table
                .get(parent_pid)
                .unwrap()
                .ofd_table
                .get(ofd_idx)
                .unwrap();
            assert_eq!(parent_ofd.offset(), 17);
            assert_eq!(parent_ofd.status_flags(), O_RDWR | O_NONBLOCK);
            assert_eq!(parent_ofd.owner_pid(), child_pid);

            table
                .get_mut(parent_pid)
                .unwrap()
                .ofd_table
                .get_mut(ofd_idx)
                .unwrap()
                .set_status_flags_raw(O_RDWR | O_APPEND);
            assert_eq!(
                table
                    .get(child_pid)
                    .unwrap()
                    .ofd_table
                    .get(ofd_idx)
                    .unwrap()
                    .status_flags(),
                O_RDWR | O_APPEND,
            );

            table.remove_process(child_pid).unwrap();
            assert_eq!(
                table
                    .get(parent_pid)
                    .unwrap()
                    .ofd_table
                    .get(ofd_idx)
                    .unwrap()
                    .shared_state_ref_count(),
                1,
            );
            table.remove_process(parent_pid).unwrap();
        }
    }

    #[test]
    fn process_exit_closes_tcp_pipes_orderly() {
        use crate::pipe::{DEFAULT_PIPE_CAPACITY, PipeBuffer, global_pipe_table};
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};

        let pipe_table = unsafe { global_pipe_table() };
        let send_idx = pipe_table.alloc(PipeBuffer::new(DEFAULT_PIPE_CAPACITY));
        let recv_idx = pipe_table.alloc(PipeBuffer::new(DEFAULT_PIPE_CAPACITY));

        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let proc = table.processes.get_mut(&pid).unwrap();
        let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Stream, 6);
        socket.state = SocketState::Connected;
        socket.send_buf_idx = Some(send_idx);
        socket.recv_buf_idx = Some(recv_idx);
        socket.global_pipes = true;
        let sock_idx = proc.sockets.alloc(socket);
        let ofd_idx = proc.ofd_table.create(
            FileType::Socket,
            wasm_posix_shared::flags::O_RDWR,
            -((sock_idx as i64) + 1),
            Vec::new(),
        );
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();

        table.remove_process(pid).unwrap();

        let send_pipe = pipe_table.get_mut(send_idx).unwrap();
        assert!(!send_pipe.is_write_end_open());
        assert!(send_pipe.is_read_end_open());
        let recv_pipe = pipe_table.get_mut(recv_idx).unwrap();
        assert!(recv_pipe.is_read_end_open());
        assert_eq!(recv_pipe.write(b"after-exit-one"), 14);
        assert_eq!(recv_pipe.write(b"after-exit-two"), 14);
        assert_eq!(recv_pipe.available(), 0);

        pipe_table.get_mut(send_idx).unwrap().close_read_end();
        pipe_table.free_if_closed(send_idx);
        pipe_table.get_mut(recv_idx).unwrap().close_write_end();
        pipe_table.free_if_closed(recv_idx);
        assert!(pipe_table.get(send_idx).is_none());
        assert!(pipe_table.get(recv_idx).is_none());
    }

    fn install_bound_udp4_socket(table: &mut ProcessTable, pid: u32, port: u16) -> usize {
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};

        let sock_idx = {
            let proc = table.processes.get_mut(&pid).unwrap();
            let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Dgram, 17);
            socket.state = SocketState::Bound;
            socket.bind_addr = [127, 0, 0, 1];
            socket.bind_port = port;
            let sock_idx = proc.sockets.alloc(socket);
            let ofd_idx = proc.ofd_table.create(
                FileType::Socket,
                wasm_posix_shared::flags::O_RDWR,
                -((sock_idx as i64) + 1),
                b"/dev/socket".to_vec(),
            );
            proc.fd_table
                .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
                .unwrap();
            sock_idx
        };
        let socket = table.processes[&pid].sockets.downgrade(sock_idx).unwrap();
        crate::socket::udp_register(pid, sock_idx, socket, [127, 0, 0, 1], port, false).unwrap();
        sock_idx
    }

    fn assert_udp_owner(port: u16, pid: u32, sock_idx: usize, present: bool) {
        let present_in_lookup = crate::socket::udp_lookup([127, 0, 0, 1], port)
            .iter()
            .any(|target| target.pid == pid && target.sock_idx == sock_idx);
        assert_eq!(present_in_lookup, present);
    }

    #[test]
    fn fork_process_grows_state_buffer_for_large_parent_state() {
        const LARGE_FD_COUNT: usize = 80;
        const LARGE_PATH_LEN: usize = 1024;

        let mut table = ProcessTable::new();
        assert_eq!(table.create_process().unwrap(), 100);

        let last_fd = {
            let parent = table.processes.get_mut(&100).unwrap();
            let mut last_fd = -1;

            for _ in 0..LARGE_FD_COUNT {
                let path = alloc::vec![b'x'; LARGE_PATH_LEN];
                let ofd_ref = parent.ofd_table.create(FileType::Regular, 0, -10, path);
                last_fd = parent
                    .fd_table
                    .alloc(crate::fd::OpenFileDescRef(ofd_ref), 0)
                    .unwrap();
            }

            last_fd
        };

        {
            let parent = table.processes.get(&100).unwrap();
            let mut old_limit_buf = alloc::vec![0u8; INITIAL_FORK_STATE_BUFFER_LEN];

            assert_eq!(
                crate::fork::serialize_fork_state(parent, &mut old_limit_buf),
                Err(Errno::ENOMEM)
            );
        }

        assert_eq!(
            table
                .fork_process_for_caller(100, 100)
                .expect("fork should grow its process-state buffer"),
            101
        );

        let child = table.processes.get(&101).unwrap();
        let child_fd = child.fd_table.get(last_fd).unwrap();
        let child_ofd = child.ofd_table.get(child_fd.ofd_ref.0).unwrap();

        assert_eq!(child.ppid, 100);
        assert_eq!(child_ofd.file_type, FileType::Regular);
        assert_eq!(child_ofd.path.len(), LARGE_PATH_LEN);
    }

    #[test]
    fn fork_inherits_udp_binding_owner_before_parent_exit() {
        const PARENT: u32 = 930_001;
        const CHILD: u32 = 930_002;
        const PORT: u16 = 64_905;

        crate::socket::udp_cleanup_process(PARENT);
        crate::socket::udp_cleanup_process(CHILD);
        let mut table = ProcessTable::new();
        table.next_task_id = PARENT;
        assert_eq!(table.create_process().unwrap(), PARENT);
        let sock_idx = install_bound_udp4_socket(&mut table, PARENT, PORT);

        assert_eq!(
            table.fork_process_for_caller(PARENT, PARENT).unwrap(),
            CHILD
        );
        assert_udp_owner(PORT, PARENT, sock_idx, true);
        assert_udp_owner(PORT, CHILD, sock_idx, true);

        table.remove_process(PARENT).unwrap();
        assert_udp_owner(PORT, PARENT, sock_idx, false);
        assert_udp_owner(PORT, CHILD, sock_idx, true);
        assert!(!crate::socket::udp_can_bind(
            930_003,
            0,
            [127, 0, 0, 1],
            PORT,
            false
        ));

        table.remove_process(CHILD).unwrap();
        assert!(crate::socket::udp_lookup([127, 0, 0, 1], PORT).is_empty());
        assert!(crate::socket::udp_can_bind(
            930_003,
            0,
            [127, 0, 0, 1],
            PORT,
            false
        ));
    }

    #[test]
    fn spawn_inherits_udp_binding_owner_before_parent_exit() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        const PARENT: u32 = 940_001;
        const PORT: u16 = 64_906;

        crate::socket::udp_cleanup_process(PARENT);
        let mut table = ProcessTable::new();
        table.next_task_id = PARENT;
        assert_eq!(table.create_process().unwrap(), PARENT);
        let sock_idx = install_bound_udp4_socket(&mut table, PARENT, PORT);
        let mut host = NoopHost;

        let child_pid = table
            .spawn_child_for_caller(
                PARENT,
                PARENT,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();
        assert_udp_owner(PORT, PARENT, sock_idx, true);
        assert_udp_owner(PORT, child_pid, sock_idx, true);

        table.remove_process(PARENT).unwrap();
        assert_udp_owner(PORT, PARENT, sock_idx, false);
        assert_udp_owner(PORT, child_pid, sock_idx, true);

        table.remove_process(child_pid).unwrap();
        assert!(crate::socket::udp_lookup([127, 0, 0, 1], PORT).is_empty());
    }

    #[test]
    fn poll_wait_event_selects_and_consumes_exit_status() {
        use wasm_posix_shared::wait::{CLD_EXITED, EVENT_EXITED};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let child_pid = table.create_process().unwrap();
        let child = table.processes.get_mut(&child_pid).unwrap();
        child.ppid = parent_pid;
        assert!(child.record_normal_exit(7));

        let (pid, event) = table
            .poll_wait_event(parent_pid, -1, EVENT_EXITED, 0)
            .unwrap()
            .unwrap();
        assert_eq!(pid, child_pid);
        assert_eq!(event.wait_status, 7 << 8);
        assert_eq!(event.si_code, CLD_EXITED);
        assert_eq!(event.si_status, 7);
        assert!(table.get(child_pid).unwrap().wait_event.is_none());
        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, 0),
            Ok(None)
        );
    }

    #[test]
    fn poll_wait_event_wnowait_repeats_the_same_signal_exit() {
        use wasm_posix_shared::wait::{CLD_KILLED, EVENT_EXITED, WNOWAIT};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let child_pid = table.create_process().unwrap();
        table.processes.get_mut(&child_pid).unwrap().ppid = parent_pid;
        table.get_mut(child_pid).unwrap().record_signal_exit(15);

        for _ in 0..2 {
            let (_, event) = table
                .poll_wait_event(parent_pid, child_pid as i32, EVENT_EXITED, WNOWAIT)
                .unwrap()
                .unwrap();
            assert_eq!(event.wait_status, 15);
            assert_eq!(event.si_code, CLD_KILLED);
            assert_eq!(event.si_status, 15);
        }
        assert!(table.get(child_pid).unwrap().wait_event.is_some());
    }

    #[test]
    fn pending_spawn_exit_is_hidden_until_one_parent_bound_publication() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::signal::SIGTERM;
        use wasm_posix_shared::wait::{CLD_KILLED, EVENT_EXITED};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[b"/bin/child".as_slice()],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        assert!(table.get_mut(child_pid).unwrap().record_signal_exit(SIGTERM));
        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, 0),
            Ok(None),
            "a sibling waiter may park but cannot consume an unpublished spawn child",
        );
        assert!(!table.is_exited_child_of(parent_pid, child_pid));

        assert_eq!(
            table.publish_spawn_child(parent_pid, child_pid),
            Ok(SIGTERM as i32),
        );
        let (waited_pid, event) = table
            .poll_wait_event(parent_pid, -1, EVENT_EXITED, 0)
            .unwrap()
            .unwrap();
        assert_eq!(waited_pid, child_pid);
        assert_eq!(event.wait_status, SIGTERM as i32);
        assert_eq!(event.si_code, CLD_KILLED);
        assert!(table.is_exited_child_of(parent_pid, child_pid));
        assert_eq!(
            table.publish_spawn_child(parent_pid, child_pid),
            Err(Errno::EINVAL),
            "publication is a one-shot parent/child transaction",
        );
    }

    #[test]
    fn failed_pending_spawn_removal_releases_the_hidden_wait_relationship() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;
        use wasm_posix_shared::wait::EVENT_EXITED;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, 0),
            Ok(None),
        );
        assert!(table.remove_process(child_pid).is_some());
        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, 0),
            Err(Errno::ECHILD),
        );
    }

    #[test]
    fn pending_spawn_with_absent_parent_remains_owned_for_one_rollback() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        assert!(table.remove_process(parent_pid).is_some());
        assert_eq!(
            table.publish_spawn_child(parent_pid, child_pid),
            Err(Errno::ECHILD),
            "ECHILD tells the host that the exact unpublished child still needs rollback",
        );
        assert!(table.remove_process(child_pid).is_some());
        assert!(table.get(child_pid).is_none());
    }

    #[test]
    fn pending_spawn_with_exited_parent_remains_owned_for_one_rollback() {
        use crate::process::test_host::NoopHost;
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let mut host = NoopHost;
        let child_pid = table
            .spawn_child_for_caller(
                parent_pid,
                parent_pid,
                &[],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut host,
            )
            .unwrap();

        assert!(table.get_mut(parent_pid).unwrap().record_normal_exit(0));
        assert_eq!(
            table.publish_spawn_child(parent_pid, child_pid),
            Err(Errno::ECHILD),
            "an exited parent cannot receive the pending spawn result",
        );
        assert!(table.remove_process(child_pid).is_some());
    }

    #[test]
    fn poll_wait_event_nonmatching_mask_preserves_latest_record() {
        use wasm_posix_shared::signal::SIGTSTP;
        use wasm_posix_shared::wait::{EVENT_EXITED, EVENT_STOPPED};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let child_pid = table.create_process().unwrap();
        let child = table.processes.get_mut(&child_pid).unwrap();
        child.ppid = parent_pid;
        assert!(child.record_stop(SIGTSTP));

        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, 0),
            Ok(None)
        );
        assert_eq!(
            table.get(child_pid).unwrap().wait_event.unwrap().event_mask,
            EVENT_STOPPED
        );
        assert!(
            table
                .poll_wait_event(parent_pid, -1, EVENT_STOPPED, 0)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn poll_wait_event_distinguishes_running_from_no_child_and_validates_input() {
        use wasm_posix_shared::wait::{EVENT_EXITED, WNOWAIT};

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        let child_pid = table.create_process().unwrap();
        table.processes.get_mut(&child_pid).unwrap().ppid = parent_pid;

        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, 0),
            Ok(None)
        );
        assert_eq!(
            table.poll_wait_event(parent_pid, 999, EVENT_EXITED, 0),
            Err(Errno::ECHILD)
        );
        assert_eq!(
            table.poll_wait_event(parent_pid, -1, 0, 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            table.poll_wait_event(parent_pid, -1, EVENT_EXITED, WNOWAIT | 2),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn poll_wait_event_matches_process_groups() {
        use wasm_posix_shared::wait::EVENT_EXITED;

        let mut table = ProcessTable::new();
        let parent_pid = table.create_process().unwrap();
        table.processes.get_mut(&parent_pid).unwrap().pgid = 20;
        let same_group_child = table.create_process().unwrap();
        {
            let child = table.processes.get_mut(&same_group_child).unwrap();
            child.ppid = parent_pid;
            child.pgid = 20;
            child.record_normal_exit(0);
        }
        let other_group_child = table.create_process().unwrap();
        {
            let child = table.processes.get_mut(&other_group_child).unwrap();
            child.ppid = parent_pid;
            child.pgid = 30;
            child.record_normal_exit(1);
        }

        assert_eq!(
            table
                .poll_wait_event(parent_pid, 0, EVENT_EXITED, 0)
                .unwrap()
                .unwrap()
                .0,
            same_group_child
        );
        assert_eq!(
            table
                .poll_wait_event(parent_pid, -30, EVENT_EXITED, 0)
                .unwrap()
                .unwrap()
                .0,
            other_group_child
        );
    }

    #[test]
    fn remove_process_releases_process_and_final_ofd_locks() {
        use crate::lock::{AdvisoryLockType, FileId, LockOwner, LockRange, OfdId};

        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let file = FileId::Host { dev: 3, ino: 9 };
        let process_range = LockRange::normalize(0, 10).unwrap();
        let ofd_range = LockRange::normalize(20, 10).unwrap();
        let ofd_id = OfdId(80_020);

        table
            .advisory_locks_mut()
            .set_lock(
                file,
                LockOwner::Process(pid),
                Some(AdvisoryLockType::Write),
                process_range,
            )
            .unwrap();
        table
            .advisory_locks_mut()
            .set_lock(
                file,
                LockOwner::OpenFileDescription(ofd_id),
                Some(AdvisoryLockType::Write),
                ofd_range,
            )
            .unwrap();

        let proc = table.processes.get_mut(&pid).unwrap();
        let idx = proc.ofd_table.create(
            FileType::Regular,
            wasm_posix_shared::flags::O_RDWR,
            901,
            b"/locked".to_vec(),
        );
        proc.ofd_table.get_mut(idx).unwrap().ofd_id = ofd_id;
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(idx), 0)
            .unwrap();

        table.remove_process(pid).expect("process removed");
        assert!(table.advisory_locks().is_empty());
    }

    #[test]
    fn task_lookup_resolves_unique_leaders_and_excludes_dead_worker_threads() {
        let mut table = ProcessTable::new();
        let first_pid = table.create_process().unwrap();
        let second_pid = table.create_process().unwrap();
        let tid = table.create_thread(first_pid, first_pid, 0, 0, 0).unwrap();

        assert_eq!(
            table.get_process_containing_task(first_pid).unwrap().pid,
            first_pid
        );
        assert_eq!(
            table.get_process_containing_task(second_pid).unwrap().pid,
            second_pid
        );
        assert_eq!(
            table.get_process_containing_task(tid).unwrap().pid,
            first_pid
        );

        table.get_mut(first_pid).unwrap().state = ProcessState::Stopped;
        assert_eq!(
            table.get_process_containing_task(tid).unwrap().pid,
            first_pid
        );
        table.get_mut(first_pid).unwrap().state = ProcessState::Exited;
        assert_eq!(
            table.get_process_containing_task(first_pid).unwrap().pid,
            first_pid
        );
        assert!(table.get_process_containing_task(tid).is_none());

        table.get_mut(second_pid).unwrap().state = ProcessState::Exited;
        assert_eq!(
            table.get_process_containing_task(second_pid).unwrap().pid,
            second_pid
        );
        table.get_mut(second_pid).unwrap().state = ProcessState::Limbo;
        assert!(table.get_process_containing_task(second_pid).is_none());

        assert!(table.get_process_containing_task(9999).is_none());
    }

    #[test]
    fn process_removal_streams_existing_owners_at_full_allowance_in_close_order() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum RemovalEvent { Directory(i64), File(i64), Framebuffer(u32), Bo(u32) }
        struct RemovalLog { events: [Option<RemovalEvent>; 16], length: usize }
        impl RemovalLog {
            fn record(&mut self, event: RemovalEvent) { self.events[self.length] = Some(event); self.length += 1; }
        }
        impl ProcessRemovalIo for RemovalLog {
            fn close_directory(&mut self, handle: i64) { self.record(RemovalEvent::Directory(handle)); }
            fn close_file(&mut self, handle: i64) { self.record(RemovalEvent::File(handle)); }
            fn release_dri_effect(&mut self, effect: crate::syscalls::DriReleaseEffect) {
                match effect { crate::syscalls::DriReleaseEffect::DestroyBo(bo_id) => self.record(RemovalEvent::Bo(bo_id)),
                    _ => panic!("unexpected DRI effect") }
            }
            fn unbind_framebuffer(&mut self, pid: u32) { self.record(RemovalEvent::Framebuffer(pid)); }
        }
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let process = table.get_mut(pid).unwrap();
        process.fd_table = crate::fd::FdTable::new();
        process.ofd_table = crate::ofd::OfdTable::new();
        let directory = process.ofd_table.create(FileType::Directory, 0, 9_900_001, b"/directory".to_vec());
        process.ofd_table.get_mut(directory).unwrap().dir_host_handle = 9_900_002;
        process.fd_table.alloc(crate::fd::OpenFileDescRef(directory), 0).unwrap();
        let file = process.ofd_table.create(FileType::Regular, 0, 9_900_003, b"/file".to_vec());
        process.fd_table.alloc(crate::fd::OpenFileDescRef(file), 0).unwrap();
        process.fb_binding = Some(crate::process::FbBinding {
            addr: 0x04000000, len: 0x10000, w: 1, h: 1, stride: 4, fmt: 0,
        });
        let _device = crate::framebuffer::lock_device_for_test();
        crate::framebuffer::set_geometry(1280, 800).unwrap();
        let previous_owner = FB0_OWNER.swap(pid as i32, core::sync::atomic::Ordering::SeqCst);
        add_listening_socket(&mut table, pid, 8080, 10);
        let mut log = RemovalLog { events: [None; 16], length: 0 };
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            crate::prepared_map::fail_after_allocations(0);
            let state = table.remove_process_with_io(pid, &mut log).unwrap();
            crate::prepared_map::fail_after_allocations(usize::MAX);
            assert!(state.had_framebuffer_binding);
            assert!(table.get(pid).is_none());
            assert_eq!(&log.events[..log.length], &[
                Some(RemovalEvent::Directory(9_900_002)), Some(RemovalEvent::File(9_900_001)),
                Some(RemovalEvent::File(9_900_003)), Some(RemovalEvent::Framebuffer(pid)),
            ]);
            assert_eq!(FB0_OWNER.load(core::sync::atomic::Ordering::SeqCst), -1);
            assert_eq!(
                crate::framebuffer::geometry(),
                crate::framebuffer::Geometry {
                    width: crate::framebuffer::DEFAULT_WIDTH,
                    height: crate::framebuffer::DEFAULT_HEIGHT,
                },
            );
        }
        FB0_OWNER.store(previous_owner, core::sync::atomic::Ordering::SeqCst);
        drop(table);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn process_removal_destroys_last_deferred_prime_owner_without_new_admission() {
        struct DestroyRecorder { destroyed: Option<u32> }
        impl ProcessRemovalIo for DestroyRecorder {
            fn close_directory(&mut self, _handle: i64) {}
            fn close_file(&mut self, _handle: i64) {}
            fn unbind_framebuffer(&mut self, _pid: u32) {}
            fn release_dri_effect(&mut self, effect: crate::syscalls::DriReleaseEffect) {
                match effect { crate::syscalls::DriReleaseEffect::DestroyBo(bo_id) => assert!(self.destroyed.replace(bo_id).is_none()),
                    _ => panic!("unexpected DRI effect") }
            }
        }
        let _registry = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::dri::bo::reset_registry();
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let bo_id = crate::dri::with_registry(|registry| registry.alloc(32, 32, 32).id);
        let cookie = crate::dri::with_registry(|registry| registry.ensure_prime_cookie(bo_id).unwrap());
        let mut queued = crate::pipe::InFlightFd::new(crate::lock::OfdId(9_900_071), None,
            FileType::CharDevice, 0, crate::ofd::PRIME_FD_HOST_HANDLE, 0, b"/prime");
        queued.prime_bo = Some(crate::ofd::PrimeBoState { bo_id, cookie });
        queued.retain_reference().unwrap();
        assert_eq!(crate::dri::with_registry(|registry| registry.decref(bo_id)), Some(1));
        let mut recorder = DestroyRecorder { destroyed: None };
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            crate::prepared_map::fail_after_allocations(0);
            drop(queued);
            table.remove_process_with_io(pid, &mut recorder).unwrap();
            crate::prepared_map::fail_after_allocations(usize::MAX);
        }
        assert_eq!(recorder.destroyed, Some(bo_id));
        assert!(crate::dri::with_registry(|registry| registry.get(bo_id).is_none()));
        assert!(!crate::pipe::has_deferred_in_flight_releases());
    }

    #[test]
    fn listener_cursor_refusal_preserves_selection_and_reuses_admitted_node() {
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let first = table.create_process().unwrap();
        let second = table.create_process().unwrap();
        table.get_mut(first).unwrap().ppid = parent;
        table.get_mut(second).unwrap().ppid = parent;
        add_listening_socket(&mut table, parent, 8080, 3);
        add_listening_socket(&mut table, first, 8080, 3);
        add_listening_socket(&mut table, second, 8080, 3);
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(table.pick_tcp_listener_target(8080, 0), Err(Errno::ENOMEM));
            assert!(table.tcp_listener_rr.is_empty());
        }
        crate::prepared_map::fail_after_allocations(0);
        assert_eq!(table.pick_tcp_listener_target(8080, 0), Err(Errno::ENOMEM));
        assert!(table.tcp_listener_rr.is_empty());
        assert_eq!(table.pick_tcp_listener_target(8080, 0).unwrap(), Some((first, 3)));
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            crate::prepared_map::fail_after_allocations(0);
            assert_eq!(table.pick_tcp_listener_target(8080, 0).unwrap(), Some((second, 3)));
            assert_eq!(table.pick_tcp_listener_target(8080, 0).unwrap(), Some((first, 3)));
            table.get_mut(first).unwrap().state = ProcessState::Exited;
            table.get_mut(second).unwrap().state = ProcessState::Exited;
            assert_eq!(table.pick_tcp_listener_target(8080, parent).unwrap(), None);
            assert!(table.tcp_listener_rr.is_empty());
            crate::prepared_map::fail_after_allocations(usize::MAX);
        }
    }

    #[test]
    fn group_pid_cursor_preserves_membership_without_allocating_a_cohort() {
        let mut table = ProcessTable::new();
        let leader = table.create_process().unwrap();
        let member = table.create_process().unwrap();
        let other = table.create_process().unwrap();
        table.get_mut(member).unwrap().pgid = leader;
        table.get_mut(member).unwrap().state = ProcessState::Exited;
        let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
        assert_eq!(table.next_pid_in_group(leader, 0), Some(leader));
        assert_eq!(table.next_pid_in_group(leader, leader), Some(member));
        assert_eq!(table.next_pid_in_group(leader, member), None);
        assert_eq!(table.next_pid_in_group(other, 0), Some(other));
        table.get_mut(member).unwrap().state = ProcessState::Limbo;
        assert_eq!(table.next_pid_in_group(leader, leader), None);
    }

    #[test]
    fn tcp_listener_target_policy_prefers_fork_children() {
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let first_child = table.create_process().unwrap();
        let second_child = table.create_process().unwrap();
        table.processes.get_mut(&first_child).unwrap().ppid = parent;
        table.processes.get_mut(&second_child).unwrap().ppid = parent;

        add_listening_socket(&mut table, parent, 8080, 3);
        add_listening_socket(&mut table, first_child, 8080, 3);
        add_listening_socket(&mut table, second_child, 8080, 3);

        assert_eq!(
            table.pick_tcp_listener_target(8080, 0).unwrap(),
            Some((first_child, 3))
        );
        assert_eq!(
            table.pick_tcp_listener_target(8080, 0).unwrap(),
            Some((second_child, 3))
        );
        assert_eq!(
            table.pick_tcp_listener_target(8080, 0).unwrap(),
            Some((first_child, 3))
        );
    }

    #[test]
    fn tcp_listener_target_policy_can_exclude_a_process_during_cleanup() {
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let child = table.create_process().unwrap();
        table.processes.get_mut(&child).unwrap().ppid = parent;

        add_listening_socket(&mut table, parent, 8080, 3);
        add_listening_socket(&mut table, child, 8080, 3);

        assert_eq!(
            table.pick_tcp_listener_target(8080, parent).unwrap(),
            Some((child, 3))
        );
        assert_eq!(
            table.pick_tcp_listener_target(8080, child).unwrap(),
            Some((parent, 3))
        );
        assert_eq!(table.pick_tcp_listener_target(9999, 0).unwrap(), None);
    }

    fn add_listening_socket(table: &mut ProcessTable, pid: u32, port: u16, fd: i32) {
        use crate::fd::OpenFileDescRef;
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};
        use wasm_posix_shared::flags::O_RDWR;

        let proc = table.processes.get_mut(&pid).unwrap();
        let mut sock = SocketInfo::new(SocketDomain::Inet, SocketType::Stream, 0);
        sock.state = SocketState::Listening;
        sock.bind_port = port;
        let sock_idx = proc.sockets.alloc(sock);
        let ofd_idx = proc.ofd_table.create(
            FileType::Socket,
            O_RDWR,
            -((sock_idx as i64) + 1),
            b"socket".to_vec(),
        );
        proc.fd_table
            .alloc_at_min(OpenFileDescRef(ofd_idx), 0, fd)
            .unwrap();
    }
}

#[cfg(test)]
mod orphan_tests {
    use super::*;
    use crate::process::test_host::NoopHost;
    use crate::signal::SignalHandler;
    use wasm_posix_shared::signal::{SIGCONT, SIGHUP, SIGTSTP};
    use wasm_posix_shared::wait::EVENT_EXITED;

    /// Create a live process with explicit lineage, group and session.
    fn process(table: &mut ProcessTable, ppid: u32, pgid: u32, sid: u32) -> u32 {
        let pid = table.create_process().unwrap();
        let proc = table.get_mut(pid).unwrap();
        proc.ppid = ppid;
        proc.pgid = pgid;
        proc.sid = sid;
        pid
    }

    /// Exit `pid` and let the kernel apply every queued exit, as it does
    /// before any kernel call returns. No host acknowledgement happens here.
    fn exit(table: &mut ProcessTable, pid: u32) -> ExitApplication {
        assert!(table.get_mut(pid).unwrap().record_normal_exit(0));
        table.apply_pending_exits(&mut NoopHost)
    }

    /// The host acknowledges an exit it has observed.
    fn publish(table: &mut ProcessTable, pid: u32) -> ProcessExitPublication {
        table.publish_process_exit(pid).unwrap()
    }

    fn reaped(results: &[InitReap]) -> Vec<u32> {
        results.iter().map(|reap| reap.pid).collect()
    }

    #[test]
    fn exit_reparents_children_before_the_host_publishes_it() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let first = process(&mut table, parent, parent, 0);
        let second = process(&mut table, parent, parent, 0);

        let application = exit(&mut table, parent);

        assert_eq!(table.get(first).unwrap().ppid, SYNTHETIC_INIT_PID);
        assert_eq!(table.get(second).unwrap().ppid, SYNTHETIC_INIT_PID);
        assert!(reaped(&application.reaped).is_empty());
        assert!(application.signaled.is_empty());
        assert!(!table.get(parent).unwrap().exit_published);
        // The host-parent sentinel still owns the exited parent's status.
        assert_eq!(table.get(parent).unwrap().state, ProcessState::Exited);
        // The dead parent no longer has a waitable child set.
        assert_eq!(
            table.poll_wait_event(parent, -1, EVENT_EXITED, 0),
            Err(Errno::ECHILD)
        );
    }

    #[test]
    fn pending_exits_are_applied_once() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, parent, parent, 0);
        assert!(table.get_mut(parent).unwrap().record_normal_exit(0));
        assert_eq!(table.get(child).unwrap().ppid, parent, "queued, not yet applied");

        table.apply_pending_exits(&mut NoopHost);
        let again = table.apply_pending_exits(&mut NoopHost);

        assert_eq!(table.get(child).unwrap().ppid, SYNTHETIC_INIT_PID);
        assert!(again.reaped.is_empty() && again.signaled.is_empty());
    }

    #[test]
    fn exit_publication_query_follows_the_zombie_without_retaining_reaped_pids() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, parent, parent, 0);
        assert_eq!(table.process_exit_published(child), Ok(false));
        assert_eq!(table.process_exit_published(u32::MAX), Err(Errno::ESRCH));
        exit(&mut table, child);
        assert_eq!(table.process_exit_published(child), Ok(false));
        publish(&mut table, child);
        assert_eq!(table.process_exit_published(child), Ok(true));
        publish(&mut table, child);
        assert_eq!(table.process_exit_published(child), Ok(true));
        table.reap_process_with_io(child, &mut NoopHost).unwrap();
        assert_eq!(table.process_exit_published(child), Err(Errno::ESRCH));
    }

    #[test]
    fn init_reaps_an_adopted_child_when_its_exit_is_published() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, parent, parent, 0);
        exit(&mut table, parent);
        exit(&mut table, child);
        assert_eq!(
            table.get(child).unwrap().state,
            ProcessState::Exited,
            "the host still needs the zombie until it has seen the exit",
        );

        let publication = publish(&mut table, child);

        assert!(publication.reaped_by_init.is_some());
        assert!(table.get(child).is_none(), "init consumed the zombie");
        assert_eq!(table.parent_pid(child), None);
    }

    #[test]
    fn init_reaps_report_how_each_process_ended() {
        use wasm_posix_shared::signal::SIGTERM;

        // Init has no wait loop, so the kernel acts as its wait(). Kernel
        // started init children (the exchange agent) learn how they ended
        // from what init reaped, exactly as a waiting parent would.
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let zombie = process(&mut table, parent, parent, 0);
        let live = process(&mut table, parent, parent, 0);
        assert!(table.get_mut(zombie).unwrap().record_normal_exit(7));
        table.apply_pending_exits(&mut NoopHost);
        publish(&mut table, zombie);

        let application = exit(&mut table, parent);
        let adopted = &application.reaped[0];
        assert_eq!((adopted.pid, adopted.exit_status, adopted.exit_signal), (zombie, 7, 0));

        assert!(table.get_mut(live).unwrap().record_signal_exit(SIGTERM));
        table.apply_pending_exits(&mut NoopHost);
        let reaped = publish(&mut table, live).reaped_by_init.unwrap();
        assert_eq!((reaped.pid, reaped.exit_status, reaped.exit_signal), (live, 0, SIGTERM));
    }

    #[test]
    fn init_reaps_a_published_zombie_child_at_adoption() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, parent, parent, 0);
        // The child's exit is published to its still-live parent first.
        exit(&mut table, child);
        assert!(publish(&mut table, child).reaped_by_init.is_none());
        assert_eq!(table.get(child).unwrap().ppid, parent);

        let application = exit(&mut table, parent);

        assert_eq!(reaped(&application.reaped), vec![child]);
        assert!(table.get(child).is_none());
    }

    #[test]
    fn unpublished_zombie_child_is_reaped_only_when_its_exit_is_published() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, parent, parent, 0);
        // One kernel operation can terminate both before the host has
        // retired either worker. The host still needs the child's zombie
        // record to observe that death.
        assert!(table.get_mut(child).unwrap().record_normal_exit(4));
        let application = exit(&mut table, parent);

        assert!(reaped(&application.reaped).is_empty());
        assert_eq!(table.get(child).unwrap().ppid, SYNTHETIC_INIT_PID);
        assert_eq!(table.get(child).unwrap().state, ProcessState::Exited);

        assert!(publish(&mut table, child).reaped_by_init.is_some());
        assert!(table.get(child).is_none());
    }

    #[test]
    fn exit_publication_is_idempotent_and_requires_an_exited_process() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, 0, 0, 0);
        table.get_mut(child).unwrap().ppid = SYNTHETIC_INIT_PID;

        assert_eq!(
            table.publish_process_exit(parent).err(),
            Some(Errno::EINVAL),
            "a live process has no exit to publish",
        );
        assert_eq!(
            table.publish_process_exit(SYNTHETIC_INIT_PID).err(),
            Some(Errno::EINVAL),
        );
        assert_eq!(table.publish_process_exit(9999).err(), Some(Errno::ESRCH));

        exit(&mut table, parent);
        assert!(publish(&mut table, parent).reaped_by_init.is_none());
        assert!(publish(&mut table, parent).reaped_by_init.is_none());
        assert_eq!(table.get(parent).unwrap().state, ProcessState::Exited);
    }

    #[test]
    fn pending_spawn_child_stays_with_its_parent_for_rollback() {
        use crate::spawn::SpawnAttrs;

        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let child = table
            .spawn_child_for_caller(
                parent,
                parent,
                &[],
                &[],
                &[],
                &SpawnAttrs::empty(),
                &mut NoopHost,
            )
            .unwrap();

        exit(&mut table, parent);

        assert_eq!(table.get(child).unwrap().ppid, parent);
        assert_eq!(
            table.publish_spawn_child(parent, child),
            Err(Errno::ECHILD),
            "rollback still owns the exact unpublished child",
        );
    }

    #[test]
    fn removing_a_process_reparents_its_children() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let child = process(&mut table, parent, parent, 0);

        assert!(table.remove_process(parent).is_some());

        assert_eq!(table.get(child).unwrap().ppid, SYNTHETIC_INIT_PID);
    }

    #[test]
    fn removal_reports_published_zombie_children_for_init_to_reap() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let published = process(&mut table, parent, parent, 0);
        let unpublished = process(&mut table, parent, parent, 0);
        exit(&mut table, published);
        publish(&mut table, published);
        assert!(table.get_mut(unpublished).unwrap().record_normal_exit(0));

        let result = table.remove_process(parent).unwrap();

        assert_eq!(result.adopted_zombies, vec![published]);
        assert_eq!(table.get(unpublished).unwrap().ppid, SYNTHETIC_INIT_PID);
    }

    #[test]
    fn init_reaped_group_leader_keeps_no_visible_parent() {
        let mut table = ProcessTable::new();
        let parent = process(&mut table, 0, 0, 0);
        let leader = process(&mut table, parent, 0, 0);
        table.get_mut(leader).unwrap().pgid = leader;
        let member = process(&mut table, leader, leader, 0);
        exit(&mut table, parent);
        exit(&mut table, leader);

        assert!(publish(&mut table, leader).reaped_by_init.is_some());

        // The group still has a member, so the leader's identity survives
        // as a resource-free Limbo record. It is not a process, and the host
        // must not find a parent to notify for it.
        assert_eq!(table.get(leader).unwrap().state, ProcessState::Limbo);
        assert_eq!(table.parent_pid(leader), None);
        assert_eq!(table.get(member).unwrap().ppid, SYNTHETIC_INIT_PID);
    }

    /// Session 5 with a parent in group 10 whose child leads group 20.
    fn job_control_session(table: &mut ProcessTable) -> (u32, u32, u32) {
        let shell = process(table, 0, 0, 5);
        table.get_mut(shell).unwrap().pgid = shell;
        let leader = process(table, shell, 0, 5);
        table.get_mut(leader).unwrap().pgid = leader;
        let member = process(table, leader, leader, 5);
        (shell, leader, member)
    }

    #[test]
    fn newly_orphaned_stopped_group_receives_sighup_then_sigcont() {
        let mut table = ProcessTable::new();
        let (shell, leader, member) = job_control_session(&mut table);
        for pid in [leader, member] {
            let proc = table.get_mut(pid).unwrap();
            // Caught handlers keep both signals pending so the test can
            // observe generation rather than a default action.
            proc.signals.set_handler(SIGHUP, SignalHandler::Handler(42)).unwrap();
            proc.signals.set_handler(SIGCONT, SignalHandler::Handler(43)).unwrap();
        }
        assert!(table.get_mut(leader).unwrap().record_stop(SIGTSTP));

        let application = exit(&mut table, shell);

        assert_eq!(application.signaled, vec![leader, member]);
        for pid in [leader, member] {
            let proc = table.get(pid).unwrap();
            assert!(proc.signals.is_pending(SIGHUP), "pid {pid} got SIGHUP");
            assert!(proc.signals.is_pending(SIGCONT), "pid {pid} got SIGCONT");
            assert_eq!(proc.state, ProcessState::Running);
        }
        assert_eq!(table.get(leader).unwrap().ppid, SYNTHETIC_INIT_PID);
    }

    /// A shell that leads the session of a new terminal, with a job in the
    /// foreground and one in the background. All of them catch SIGHUP.
    fn session_with_jobs(table: &mut ProcessTable) -> (usize, [u32; 3]) {
        let shell = process(table, 0, 0, 0);
        let front = process(table, shell, 0, shell);
        let back = process(table, shell, 0, shell);
        table.get_mut(shell).unwrap().sid = shell;
        for pid in [shell, front, back] {
            let proc = table.get_mut(pid).unwrap();
            proc.pgid = pid;
            proc.signals.set_handler(SIGHUP, SignalHandler::Handler(42)).unwrap();
        }
        let terminal = crate::pty::alloc_pty(0, 0).unwrap();
        let pty = crate::pty::get_pty(terminal).unwrap();
        (pty.master_refs, pty.slave_refs) = (2, 1);
        (pty.terminal.session_id, pty.terminal.foreground_pgid) = (shell as i32, front as i32);
        (terminal, [shell, front, back])
    }

    fn hung_up(table: &ProcessTable, pid: u32) -> bool {
        table.get(pid).unwrap().signals.is_pending(SIGHUP)
    }

    #[test]
    fn the_end_of_a_session_leader_hangs_up_the_foreground_group() {
        let mut table = ProcessTable::new();
        let (terminal, [shell, front, back]) = session_with_jobs(&mut table);
        exit(&mut table, front);
        assert!(!hung_up(&table, back), "only the leader's end counts");
        let next = process(&mut table, shell, front, shell);
        table.get_mut(next).unwrap().signals.set_handler(SIGHUP, SignalHandler::Handler(42)).unwrap();

        exit(&mut table, shell);

        assert!(hung_up(&table, next) && !hung_up(&table, back));
        let lost = &crate::pty::get_pty(terminal).unwrap().terminal;
        assert_eq!((lost.session_id, lost.foreground_pgid), (0, 0));
        crate::pty::free_pty(terminal);
    }

    #[test]
    fn a_terminal_that_goes_hangs_up_its_session_leader() {
        let mut table = ProcessTable::new();
        let (terminal, [shell, front, back]) = session_with_jobs(&mut table);
        assert!(table.get_mut(shell).unwrap().record_stop(SIGTSTP));
        let pty = crate::pty::get_pty(terminal).unwrap();

        pty.close_master();
        table.apply_pending_exits(&mut NoopHost);
        assert!(!hung_up(&table, shell), "another master side is open");

        pty.close_master();
        assert!(has_pending_exits());
        table.apply_pending_exits(&mut NoopHost);
        assert!(hung_up(&table, shell) && !hung_up(&table, front) && !hung_up(&table, back));
        assert_eq!(table.get(shell).unwrap().state, ProcessState::Running);

        exit(&mut table, shell);
        assert!(hung_up(&table, front) && !hung_up(&table, back));
        crate::pty::free_pty(terminal);
    }

    #[test]
    fn default_sighup_deaths_are_applied_in_the_same_pass() {
        let mut table = ProcessTable::new();
        let (shell, leader, member) = job_control_session(&mut table);
        // A child of the member, in its own group, survives the hang-up and
        // must be adopted when the member dies of it.
        let outsider = process(&mut table, member, 0, 5);
        table.get_mut(outsider).unwrap().pgid = outsider;
        assert!(table.get_mut(leader).unwrap().record_stop(SIGTSTP));

        let application = exit(&mut table, shell);

        assert_eq!(application.signaled, vec![leader, member]);
        for pid in [leader, member] {
            let proc = table.get(pid).unwrap();
            assert_eq!(proc.state, ProcessState::Exited);
            assert_eq!(proc.exit_signal, SIGHUP);
        }
        assert_eq!(table.get(outsider).unwrap().ppid, SYNTHETIC_INIT_PID);
        assert_eq!(table.get(outsider).unwrap().state, ProcessState::Running);
    }

    #[test]
    fn newly_orphaned_group_without_a_stopped_member_is_not_signaled() {
        let mut table = ProcessTable::new();
        let (shell, leader, member) = job_control_session(&mut table);

        let application = exit(&mut table, shell);

        assert!(application.signaled.is_empty());
        for pid in [leader, member] {
            let proc = table.get(pid).unwrap();
            assert_eq!(proc.state, ProcessState::Running);
            assert!(!proc.signals.is_pending(SIGHUP));
        }
    }

    #[test]
    fn group_still_linked_by_another_member_is_not_orphaned() {
        let mut table = ProcessTable::new();
        let (shell, leader, _member) = job_control_session(&mut table);
        // A second parent in the same session but another group keeps the
        // job's group attached to job control.
        let other_parent = process(&mut table, 0, 0, 5);
        table.get_mut(other_parent).unwrap().pgid = other_parent;
        let linked = process(&mut table, other_parent, leader, 5);
        assert!(table.get_mut(linked).unwrap().record_stop(SIGTSTP));

        let application = exit(&mut table, shell);

        assert!(application.signaled.is_empty());
        assert_eq!(table.get(linked).unwrap().state, ProcessState::Stopped);
        assert!(!table.get(leader).unwrap().signals.is_pending(SIGHUP));
    }

    #[test]
    fn parent_in_another_session_was_never_a_link() {
        let mut table = ProcessTable::new();
        let (shell, leader, _member) = job_control_session(&mut table);
        table.get_mut(shell).unwrap().sid = 6;
        assert!(table.get_mut(leader).unwrap().record_stop(SIGTSTP));

        let application = exit(&mut table, shell);

        assert!(application.signaled.is_empty());
        assert_eq!(table.get(leader).unwrap().state, ProcessState::Stopped);
    }

    #[test]
    fn exiting_link_orphans_its_own_stopped_group() {
        let mut table = ProcessTable::new();
        // shell (group 10) -> job leader (group 20) -> stopped member (group 20)
        let (_shell, leader, member) = job_control_session(&mut table);
        assert!(table.get_mut(member).unwrap().record_stop(SIGTSTP));
        table
            .get_mut(member)
            .unwrap()
            .signals
            .set_handler(SIGHUP, SignalHandler::Handler(42))
            .unwrap();

        // The leader was the group's only connection to its session's shell.
        let application = exit(&mut table, leader);

        assert_eq!(application.signaled, vec![member]);
        let member = table.get(member).unwrap();
        assert_eq!(member.state, ProcessState::Running);
        assert!(member.signals.is_pending(SIGHUP));
        assert_eq!(member.ppid, SYNTHETIC_INIT_PID);
    }

    #[test]
    fn a_job_is_reaped_as_a_whole_or_not_at_all() {
        let mut table = ProcessTable::new();
        let [first, child, stranger] = [0; 3].map(|_| table.create_process().unwrap());
        table.get_mut(child).unwrap().ppid = first;
        let family = [child, first, 9_999];
        assert_eq!(table.reapable_family(&family), Err(Errno::EBUSY), "it still runs");
        for pid in [first, child] {
            table.get_mut(pid).unwrap().state = ProcessState::Exited;
        }
        assert_eq!(table.reapable_family(&family), Ok(alloc::vec![child, first]), "children first");
        assert_eq!(table.reapable_family(&[child]), Err(Errno::ECHILD), "its parent may still wait for it");
        table.get_mut(child).unwrap().ppid = stranger;
        assert_eq!(table.reapable_family(&family), Err(Errno::ECHILD));
        table.get_mut(first).unwrap().state = ProcessState::Limbo;
        assert_eq!(table.reapable_family(&[first]), Ok(alloc::vec![]), "only its number is left");
    }
}
