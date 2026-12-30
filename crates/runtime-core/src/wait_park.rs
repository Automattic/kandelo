//! Kernel-owned parking: the kernel withholds a syscall's result and later
//! decides it.
//!
//! # Why this exists
//!
//! [`crate::wait_queue`] records *who* is asleep and *what* can end the sleep.
//! Until this module, nothing ever parked in it: every guest wait lived in
//! host TypeScript, where a container per wait kind held the blocked channel
//! and a JavaScript timer or `Atomics.waitAsync` callback decided when, and
//! with what result, to complete it. Those decisions are kernel control flow.
//! They are also the one thing a deterministic scheduler must be able to see
//! and serialize, and they were per host: the native host shared none of the
//! TypeScript and, for `futex`, never really waited at all (its pump answered
//! every `FUTEX_WAIT` with `EAGAIN`, so musl span through the kernel).
//!
//! This module is where the decision now lives. A syscall parks here; the
//! kernel entry that can end the wait -- a `FUTEX_WAKE`, a signal, a
//! cancellation, a thread exit, or the deadline -- decides the result and
//! queues a completion record. Hosts only transport it: they publish the
//! recorded result into the named channel and re-enter the kernel at
//! [`next_timeout_ns`]. The wire is `wasm_posix_shared::wait_completion_wire`.
//!
//! # How a park ends, and why each way is decided here
//!
//! Parked today: `futex` waits and sleeps (`nanosleep`, `clock_nanosleep`,
//! `usleep`), and `kandelo.kgpu.v2` waits, which the GPU device decides
//! (`crate::dri::kgpu`).
//!
//! * **A source fires** (`FUTEX_WAKE`): the waking syscall runs in the kernel,
//!   so the wake and the park are ordered by the kernel's own serialization.
//!   No lost wakeup is possible between a compare and a park: if the wake is
//!   handled first, the later wait reads the new word and returns `EAGAIN`; if
//!   the wait is handled first, the wake finds it here.
//! * **The deadline passes**: deadlines are `CLOCK_MONOTONIC` nanoseconds read
//!   by the kernel in [`now_ns`]; a host only sleeps for the relative time the
//!   kernel reports. That single clock read is also the hook where a
//!   deterministic scheduler substitutes virtual time.
//! * **A signal targets the parked thread**: every signal generation passes
//!   through `Process::prepare_signal_generation`, which calls
//!   [`note_signal_generated`]. The next drain sweeps the parked set once
//!   ([`sweep_signals`]). One choke point and one decision function replace
//!   the per-wait-kind interrupt arms the host used to keep in step. A new
//!   park asks for a sweep of its own process only: a signal already
//!   pending there may target the parking thread or, if that thread blocks
//!   it, another parked thread of the same process -- never a task of any
//!   other process, whose targets this park cannot change. Changes that can
//!   retarget a pending process-directed signal without generating one (a
//!   mask change, a thread's exit) count as a generation. A deliverable
//!   default-action stop is not an interruption: the sweep reports it, the
//!   caller stops the process, and the park stays so the call resumes when
//!   `SIGCONT` continues it. A caught stop signal still interrupts.
//! * **Cancellation, exit, exec**: the kernel's own task cleanup calls
//!   [`cancel_task`], [`retire_task`] and [`retire_process`].
//!
//! # What this module deliberately does not do
//!
//! It never writes a guest's channel and never notifies a guest. Publishing a
//! result into a `WebAssembly.Memory` the kernel does not own is the host's
//! irreducible act (floor act F2 in the K3 grounding). It records the decision
//! and raises `TYPE_WAIT_COMPLETE` on the wake-event stream so the host knows
//! to collect it.

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use wasm_posix_shared::abi::extended_syscalls as ext;
use wasm_posix_shared::wait_completion_wire as wire;
use wasm_posix_shared::Errno;

use crate::blocked_call::BlockedCall;
use crate::process::{Process, ProcessState};
use crate::process_table::ProcessTable;
use crate::psync::{ConditionWake, WaitState as PsyncWaitState};
use crate::wait_queue::{
    MonotonicNs, ParkRequest, WaitKind, WaitQueue, WaiterId, WakeReason, WakeSource, Wakeup,
};

/// State for a synchronization park and its position in the object's queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PsyncResume {
    state: PsyncWaitState,
    order: u64,
}

/// What a held thread waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Its stopped process goes on.
    Stop,
    /// The thaw of a machine freeze.
    Freeze,
    /// A replay names it next (`crate::replication`).
    Turn,
}

/// A thread that waits to go on.
struct Held {
    pid: u32,
    tid: u32,
    generation: u64,
    hold: Hold,
}

/// Process `pid` was stopped or went on, as `si_code` and `si_status` of its
/// parent's SIGCHLD say.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StopNotice {
    pub pid: u32,
    pub code: i32,
    pub status: i32,
}

/// How the kernel answers a park, by the way it ends.
/// A wait to look at again.
#[derive(Debug)]
pub enum Due {
    Call(BlockedCall),
    Epoll(crate::wait_epoll::Request),
}

#[derive(Debug, Eq, PartialEq)]
pub enum Resume {
    /// `FUTEX_WAIT` / `FUTEX_WAIT_BITSET`.
    ///
    /// `bitset` narrows which `FUTEX_WAKE_BITSET` reaches this waiter
    /// (`FUTEX_WAIT` is `u32::MAX`). `timeout_ns` is the wait's length on the
    /// guest's clock, if it has one: Linux answers a timed wait that a caught
    /// handler interrupted with `EINTR` regardless of `SA_RESTART`, and an
    /// image-build kernel credits the task's logical clock with the full
    /// timeout when the wait runs out (`image_build_determinism`).
    Futex { bitset: u32, timeout_ns: Option<u64> },
    /// A process-shared synchronization request. The object operation
    /// commits the handoff before this park reports success.
    PSync(PsyncResume),
    /// `nanosleep` / `clock_nanosleep` / `usleep`: only the deadline or a
    /// signal ends it.
    ///
    /// `remainder` is the guest `rem` address of a relative sleep; a signal
    /// interruption fills it with the unslept part of `deadline`.
    Sleep {
        remainder: Option<u64>,
        deadline: MonotonicNs,
    },
    /// `wait4` / `waitid`: a child's state change or a signal ends it. The
    /// kernel re-polls the request whenever a child's waitable state changes
    /// ([`note_children_changed`]); see `crate::wait_child`.
    Child(crate::wait_child::ChildWait),
    /// `sigsuspend` / `pause`: only a signal the (temporary) mask lets
    /// through ends it, always with `EINTR`.
    Suspend,
    /// `rt_sigtimedwait`: a signal in the set (taken by the kernel; see
    /// `crate::wait_signal`), a caught signal outside it (`EINTR`), or the
    /// deadline (`EAGAIN`).
    SigTimed(crate::wait_signal::SigWait),
    /// An epoll wait retains its description and writes into its caller's memory.
    Epoll(crate::wait_epoll::Request),
    /// A blocking call the kernel re-executes when one of its sources fires
    /// (`crate::wait_retry`). A caught signal interrupts it with `EINTR`
    /// (restartable under `SA_RESTART`, as Linux's ERESTARTSYS).
    Retry(crate::wait_retry::RetryOp),
    /// A call the kernel runs again when something it waits for changes.
    Call(BlockedCall),
    /// A `kandelo.kgpu.v2` wait for a sequence number to retire, which the
    /// GPU device decides (`crate::dri::kgpu`). The device re-decides it when
    /// one of its kgpu wake sources fires and publishes the result through
    /// the ordinary completion queue.
    Kgpu(crate::dri::kgpu::KgpuPark),
    /// The caller of `posix_spawn`, while its program with this number starts
    /// (`crate::program_control`). Only the launch's own answer ends it. No
    /// signal does: POSIX gives the call no EINTR, and the answer is what says
    /// whether there is a child.
    Launch(u64),
    /// A call that changes the memory of its group
    /// (`crate::group_operation`). No signal ends it: it is halfway through.
    GroupCall,
}

impl Resume {
    fn woken_value(&self) -> i32 {
        match self {
            Resume::Futex { .. }
            | Resume::PSync(_)
            | Resume::Sleep { .. }
            | Resume::Child(_)
            | Resume::Suspend
            | Resume::SigTimed(_)
            | Resume::Epoll(_)
            | Resume::Retry(_)
            | Resume::Call(_)
            | Resume::Kgpu(_)
            | Resume::Launch(_)
            | Resume::GroupCall => 0,
        }
    }

    fn deadline_value(&self) -> i32 {
        match self {
            Resume::Futex { .. } | Resume::PSync(_) => -(Errno::ETIMEDOUT as i32),
            // A sleep that ran its course succeeded.
            Resume::Sleep { .. } | Resume::Epoll(_) => 0,
            // Child waits and suspends carry no deadline.
            Resume::Call(call) => call.timed_out,
            Resume::Child(_) | Resume::Suspend | Resume::Retry(_) | Resume::Launch(_) | Resume::GroupCall => {
                -(Errno::ETIMEDOUT as i32)
            }
            // POSIX: a sigtimedwait whose timeout passes fails with EAGAIN.
            Resume::SigTimed(_) => -(Errno::EAGAIN as i32),
            // A DRM-style fence wait that runs out reports ETIME.
            Resume::Kgpu(_) => -(Errno::ETIME as i32),
        }
    }

    fn interrupted_flags(&self) -> u32 {
        match self {
            Resume::Futex { timeout_ns: Some(_), .. } => wire::FLAG_SUPPRESS_RESTART,
            Resume::Futex { timeout_ns: None, .. } | Resume::PSync(_) => 0,
            // Linux answers a sleep a caught handler interrupted with EINTR
            // whatever SA_RESTART says (nanosleep(2), signal(7)).
            Resume::Sleep { .. } => wire::FLAG_SUPPRESS_RESTART,
            // wait4/waitid restart under SA_RESTART (signal(7)); the libc
            // glue reissues them.
            Resume::Child(_) => 0,
            Resume::Retry(op) if op.restartable() => 0,
            Resume::Call(call) if call.restartable => 0,
            Resume::Call(_) => wire::FLAG_SUPPRESS_RESTART,
            Resume::Retry(_) => wire::FLAG_SUPPRESS_RESTART,
            // Neither is ever restarted (signal(7)).
            Resume::Suspend | Resume::SigTimed(_) | Resume::Epoll(_) => wire::FLAG_SUPPRESS_RESTART,
            // The kgpu import returns its result directly and has no libc
            // restart path, so an interrupted wait is EINTR to the driver.
            Resume::Kgpu(_) => wire::FLAG_SUPPRESS_RESTART,
            Resume::Launch(_) | Resume::GroupCall => wire::FLAG_SUPPRESS_RESTART,
        }
    }

    /// The lock whose queue of writers this wait stands in.
    fn queued_write(&self) -> Option<crate::memory::PsyncKey> {
        match self {
            Resume::PSync(PsyncResume { state: PsyncWaitState::Write { key }, .. }) => Some(*key),
            _ => None,
        }
    }

    fn interrupted_remainder(&self) -> Option<Remainder> {
        match self {
            Resume::Sleep {
                remainder: Some(addr),
                deadline,
            } => Some(Remainder { addr: *addr, deadline: *deadline }),
            _ => None,
        }
    }
}

/// A `rem` write owed to an interrupted sleep: the unslept part of
/// `deadline`, stored at guest address `addr` as a `struct timespec`.
///
/// It is computed and written when the decision is drained -- the moment
/// before the guest can observe it -- because that is when the kernel next
/// reads its clock; the sweep that decided the interruption has no clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Remainder {
    pub addr: u64,
    pub deadline: MonotonicNs,
}

impl Remainder {
    /// The `struct timespec` bytes for the time left at `now_ns`. Sixteen
    /// bytes on both caller widths; on wasm32 the high half of the second
    /// word is `tv_nsec`'s padding, written as zero.
    pub fn timespec_at(&self, now_ns: MonotonicNs) -> [u8; 16] {
        let left = self.deadline.saturating_sub(now_ns).max(0);
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&(left / 1_000_000_000).to_le_bytes());
        out[8..16].copy_from_slice(&(left % 1_000_000_000).to_le_bytes());
        out
    }
}

/// One decided result, waiting for a host to publish it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Completion {
    pub generation: u64,
    pub pid: u32,
    pub tid: u32,
    pub value: i32,
    pub flags: u32,
    /// Owed to an interrupted relative sleep; see [`Remainder`].
    pub remainder: Option<Remainder>,
}

impl Completion {
    fn encode(&self, out: &mut [u8]) {
        out[wire::GENERATION_OFFSET..wire::GENERATION_OFFSET + 8]
            .copy_from_slice(&self.generation.to_le_bytes());
        out[wire::PID_OFFSET..wire::PID_OFFSET + 4].copy_from_slice(&self.pid.to_le_bytes());
        out[wire::TID_OFFSET..wire::TID_OFFSET + 4].copy_from_slice(&self.tid.to_le_bytes());
        out[wire::VALUE_OFFSET..wire::VALUE_OFFSET + 4].copy_from_slice(&self.value.to_le_bytes());
        out[wire::FLAGS_OFFSET..wire::FLAGS_OFFSET + 4].copy_from_slice(&self.flags.to_le_bytes());
    }
}

/// The machine's kernel-owned parks.
///
/// A second [`WaitQueue`] instance, separate from the deadline-authority one
/// in `wait_queue::global`, on purpose: that queue holds deadline-only records
/// the *host* still owns (poll and select), and expiring one
/// of those here would silently end a wait the host is still timing. When
/// those families move here (steps 4 and 5 of
/// `docs/plans/2026-09-27-guest-waits-into-rust.md`) the other instance goes
/// away.
pub struct Parks {
    queue: WaitQueue,
    resume: BTreeMap<WaiterId, Resume>,
    completions: VecDeque<Completion>,
    /// Threads of stopped processes that came to the kernel ([`Self::hold`]).
    held: Vec<Held>,
    /// Set by every signal generation; cleared by the sweep that consumes it.
    signals_dirty: bool,
    /// Processes a new park asked to have swept (see [`Self::park`]); a
    /// narrower request than `signals_dirty`, consumed by the same sweep.
    sweep_pids: Vec<u32>,
    /// See [`note_parked_result`].
    last_park: Option<u64>,
    /// The current syscall's `EAGAIN` is its final answer
    /// (`note_eagain_final`).
    eagain_final: bool,
    /// When the call that is running gives up (`note_wait_until`).
    wait_until: Option<MonotonicNs>,
    /// Set whenever a child's waitable state changes; cleared by the kernel
    /// pass that re-polls parked `wait4`/`waitid` callers.
    children_dirty: bool,
    /// Processes whose exit is recorded but not yet announced to the parent
    /// (SIGCHLD, or the SA_NOCLDWAIT auto-reap); see [`note_process_ended`].
    exit_notices: Vec<u32>,
    /// Stops and continues that are not yet announced to the parent.
    stop_notices: Vec<StopNotice>,
    /// Wake sources that fired since the last re-execution pass: advisory
    /// lock state, a pipe's readiness. Parked re-executable calls waiting on
    /// one of them are re-run by the next settle.
    dirty_sources: Vec<WakeSource>,
    /// `(pid, tid, token)` of re-executable calls whose park completed: the
    /// kernel releases each blocked-retry binding (`crate::wait_retry`)
    /// before the completion can reach the guest.
    released_retry_bindings: Vec<(u32, u32, i64)>,
    next_psync_order: u64,
    psync_conditions: usize,
    finished_epoll: Vec<(u32, u32, u64, bool)>,
    /// The last wait of each thread that `pthread_cancel` may end, by its
    /// generation.
    cancel_points: BTreeMap<(u32, u32), u64>,
    /// Threads that were cancelled while no such wait was there. The next one
    /// ends at once.
    cancels: Vec<(u32, u32)>,
    /// Some call goes on without waiting for anything.
    next_turn: bool,
    /// Some call missed a change because its process was stopped.
    calls_missed: bool,
    /// A decision was made that no drain has seen.
    undrained: bool,
    /// See [`Self::owe_settle`].
    settle_owed: bool,
    /// Parks whose thread sleeps in a direct syscall (the in-thread kernel)
    /// instead of on a channel, by generation: the task, and its result once
    /// decided. Finishing one stores the result and wakes the sleeper; no
    /// completion is queued for a host to publish.
    direct: BTreeMap<u64, DirectPark>,
    /// A direct park with a deadline was added since the last check: the
    /// host must re-arm its park timer (`kernel_wait_next_timeout_ns`).
    direct_deadlines_changed: bool,
    /// The generations of the parks a freeze may end ([`Self::accept_freeze`]).
    freezable: BTreeSet<u64>,
}

/// A freeze ended the park. Kept out of the completion's wire flags.
const FROZEN: u32 = 1 << 31;

/// A park claimed by a direct sleeper; see [`Parks::claim_direct`].
#[derive(Clone, Copy, Debug)]
struct DirectPark {
    pid: u32,
    tid: u32,
    result: Option<(i32, u32)>,
    /// The blocked-retry token of a decided request that pins its
    /// descriptor (a blocking lock request), which the sleeper releases
    /// before its call returns; 0 for none. A channel waiter's pin is
    /// released through `take_released_retry_bindings` when its completion
    /// is drained, but a direct sleeper queues no completion.
    retry_token: i64,
}

impl Default for Parks {
    fn default() -> Self {
        Self::new()
    }
}

impl Parks {
    pub const fn new() -> Self {
        Self {
            queue: WaitQueue::new(),
            resume: BTreeMap::new(),
            completions: VecDeque::new(),
            held: Vec::new(),
            signals_dirty: false,
            sweep_pids: Vec::new(),
            last_park: None,
            eagain_final: false,
            wait_until: None,
            children_dirty: false,
            exit_notices: Vec::new(),
            stop_notices: Vec::new(),
            dirty_sources: Vec::new(),
            released_retry_bindings: Vec::new(),
            next_psync_order: 0,
            psync_conditions: 0,
            finished_epoll: Vec::new(),
            cancel_points: BTreeMap::new(),
            cancels: Vec::new(),
            next_turn: false,
            calls_missed: false,
            undrained: false,
            settle_owed: false,
            direct: BTreeMap::new(),
            direct_deadlines_changed: false,
            freezable: BTreeSet::new(),
        }
    }

    /// The park `generation` belongs to a thread that sleeps on its own
    /// wake word in a direct syscall. Whatever ends it -- a wake, a deadline,
    /// a signal or cancellation sweep -- stores the result for that thread
    /// ([`Self::take_direct`]) and wakes it through the sleep queue.
    /// Returns whether the park has a deadline, which the host's park timer
    /// must then cover (see [`Self::take_direct_deadlines_changed`]).
    pub fn claim_direct(&mut self, generation: u64) -> bool {
        let Some(park) = self.queue.iter().find(|park| park.channel.0 == generation) else {
            return false;
        };
        let deadline = park.deadline.is_some();
        let (pid, tid) = (park.pid, park.tid);
        self.direct.insert(generation, DirectPark { pid, tid, result: None, retry_token: 0 });
        self.direct_deadlines_changed |= deadline;
        deadline
    }

    /// The result of the direct park `generation` once something ended it:
    /// the syscall's value and completion flags, and the blocked-retry token
    /// the caller must release before the call returns (0 for none; see
    /// `DirectPark::retry_token`). Releases the claim.
    pub fn take_direct(&mut self, generation: u64) -> Option<(i32, u32, i64)> {
        let park = self.direct.get(&generation)?;
        let (value, flags) = park.result?;
        let token = park.retry_token;
        self.direct.remove(&generation);
        Some((value, flags, token))
    }

    /// The direct sleeper of `generation` ends its wait itself (a signal,
    /// a cancellation, a deadline it observed, or a fallback): drop the park
    /// without a result. A result already decided is dropped too; the caller
    /// checks [`Self::take_direct`] first.
    ///
    /// Returns the blocked-retry token of a dropped request that pins its
    /// descriptor (a blocking lock request), which the caller must release:
    /// a completion queues that release (`take_released_retry_bindings`),
    /// but a withdrawn park is not completed. Otherwise 0.
    pub fn withdraw_direct(&mut self, generation: u64) -> i64 {
        let Some(park) = self.direct.remove(&generation) else { return 0 };
        if park.result.is_some() {
            // Decided but not taken: the decision already removed the park,
            // and its pin is the caller's to release.
            return park.retry_token;
        }
        let token = self
            .queue
            .iter()
            .find(|sleeper| sleeper.channel.0 == generation)
            .and_then(|sleeper| match self.resume.get(&sleeper.id) {
                Some(Resume::Retry(op)) if op.pins_descriptor() => Some(op.token()),
                _ => None,
            })
            .unwrap_or(0);
        self.retire_task(park.pid, park.tid);
        token
    }

    /// Whether a direct park with a deadline was added since the last call.
    pub fn take_direct_deadlines_changed(&mut self) -> bool {
        core::mem::take(&mut self.direct_deadlines_changed)
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub(crate) fn owns_task(&self, pid: u32, tid: u32) -> bool {
        self.queue.iter().any(|sleeper| sleeper.pid == pid && sleeper.tid == tid)
            || self.completions.iter().any(|completion| completion.pid == pid && completion.tid == tid)
    }

    /// Whether a process ended that its parent was not told of yet. That can
    /// be too early for a child that `posix_spawn` has not returned.
    pub fn exits_unannounced(&self) -> bool {
        !self.exit_notices.is_empty()
    }

    pub fn pending_completions(&self) -> usize {
        self.completions.len()
    }

    /// Keep thread `tid` of the stopped process `pid` from going on, at the
    /// boundary of a system call. Returns the generation of its wait, which
    /// ends with `FLAG_CONTINUED` once the process goes on.
    ///
    /// A process cannot be stopped anywhere else: a thread that computes
    /// comes here with its next call.
    pub fn hold(&mut self, pid: u32, tid: u32) -> u64 {
        self.hold_as(pid, tid, Hold::Stop)
    }

    /// Keep thread `tid` of `pid`, whose stack is stored, from going on until
    /// [`Parks::thaw`]. Returns the generation of its wait.
    pub fn hold_frozen(&mut self, pid: u32, tid: u32) -> u64 {
        self.hold_as(pid, tid, Hold::Freeze)
    }

    /// Keep thread `tid` of `pid`, whose call a replay does not run yet, from
    /// going on until [`Parks::turn_came`]. Returns the generation of its
    /// wait, which ends with `FLAG_CONTINUED`: the thread makes the call
    /// again.
    pub fn hold_for_turn(&mut self, pid: u32, tid: u32) -> u64 {
        self.hold_as(pid, tid, Hold::Turn)
    }

    fn hold_as(&mut self, pid: u32, tid: u32, hold: Hold) -> u64 {
        if let Some(held) = self.held.iter().find(|held| held.pid == pid && held.tid == tid && held.hold == hold) {
            return held.generation;
        }
        let channel = self.queue.open_channel();
        self.queue.release_channel(channel);
        self.held.push(Held { pid, tid, generation: channel.0, hold });
        channel.0
    }

    /// A replay names thread `tid` of `pid` next, or follows no order any
    /// more. The call that [`Parks::hold_for_turn`] holds goes on, and the
    /// next settle runs the call again that the thread waits in.
    pub fn turn_came(&mut self, pid: u32, tid: u32) {
        let (completions, freezable) = (&mut self.completions, &mut self.freezable);
        self.held.retain(|&Held { pid: of, tid: thread, generation, hold }| {
            let goes = of == pid && thread == tid && hold == Hold::Turn;
            if goes {
                freezable.remove(&generation);
                let flags = wire::FLAG_CONTINUED;
                completions.push_back(Completion { generation, pid, tid, value: 0, flags, remainder: None });
            }
            !goes
        });
        for sleeper in self.queue.iter().filter(|sleeper| sleeper.pid == pid && sleeper.tid == tid) {
            match self.resume.get_mut(&sleeper.id) {
                Some(Resume::Call(call)) => call.missed = true,
                Some(Resume::Epoll(request)) => request.missed = true,
                _ => continue,
            }
            self.calls_missed = true;
        }
        self.undrained = true;
    }

    /// A replay names an event of the host next (`crate::replication`),
    /// which the kernel runs when the host comes: the host has to come.
    pub fn owe_event(&mut self) {
        self.undrained = true;
    }

    /// The threads that a stop holds, with their processes.
    pub fn held(&self) -> Vec<(u32, u32)> {
        self.held.iter().filter(|held| held.hold == Hold::Stop).map(|held| (held.pid, held.tid)).collect()
    }

    /// Let every thread of `pid` go on that a stop holds.
    pub fn let_go(&mut self, pid: u32) {
        let completions = &mut self.completions;
        self.held.retain(|&Held { pid: of, tid, generation, hold }| {
            let goes = of == pid && hold == Hold::Stop;
            if goes {
                let flags = wire::FLAG_CONTINUED;
                completions.push_back(Completion { generation, pid, tid, value: 0, flags, remainder: None });
            }
            !goes
        });
    }

    /// The freeze is over: answer the park request of every thread it holds.
    pub fn thaw(&mut self) {
        let completions = &mut self.completions;
        self.held.retain(|&Held { pid, tid, generation, hold }| {
            let frozen = hold == Hold::Freeze;
            if frozen {
                completions.push_back(Completion { generation, pid, tid, value: 0, flags: 0, remainder: None });
            }
            !frozen
        });
        self.undrained |= !self.completions.is_empty();
    }

    /// The request of park `generation` reads a checkpoint request from its
    /// completion, so a freeze may end the park.
    pub fn accept_freeze(&mut self, generation: u64) {
        self.freezable.insert(generation);
    }

    /// End every park a freeze may end with `EINTR`, as a signal would, and
    /// return the tasks whose calls libc has to submit again.
    ///
    /// A call that already moved data reports that and is complete. The
    /// caller of `posix_spawn` and a process-shared lock wait have no
    /// restart, and stay parked. A call that waits for its turn
    /// ([`Parks::hold_for_turn`]) did not begin, and ends the same way,
    /// unless the freeze is `logged` (`Freeze::is_logged`): that call gets
    /// its turn from the log.
    pub fn interrupt_for_freeze(&mut self, logged: bool) -> Vec<(u32, u32)> {
        let ids: Vec<WaiterId> = self
            .queue
            .iter()
            .filter(|sleeper| self.freezable.contains(&sleeper.channel.0))
            .filter(|sleeper| !matches!(self.resume.get(&sleeper.id), Some(Resume::Launch(_) | Resume::PSync(_))))
            .map(|sleeper| sleeper.id)
            .collect();
        let mut restart = Vec::new();
        for id in ids {
            let Some(wakeup) = self.queue.remove_with_reason(id, WakeReason::Interrupted) else { continue };
            let value = match self.resume.get(&wakeup.id) {
                Some(Resume::Retry(op)) => op.interrupted_value(),
                Some(Resume::Call(call)) => call.interrupted_value(),
                _ => -(Errno::EINTR as i32),
            };
            if value == -(Errno::EINTR as i32) {
                restart.push((wakeup.pid, wakeup.tid));
            }
            self.finish_with(wakeup, value, FROZEN, None);
        }
        let (completions, freezable) = (&mut self.completions, &mut self.freezable);
        self.held.retain(|&Held { pid, tid, generation, hold }| {
            let ends = !logged && hold == Hold::Turn && freezable.remove(&generation);
            if ends {
                let value = -(Errno::EINTR as i32);
                completions.push_back(Completion { generation, pid, tid, value, flags: 0, remainder: None });
                restart.push((pid, tid));
            }
            !ends
        });
        self.undrained |= !self.completions.is_empty();
        restart
    }

    /// Park `(pid, tid)` until one of `sources` fires or `deadline` passes.
    /// Returns the park generation the host must quote back.
    pub fn park(
        &mut self,
        pid: u32,
        tid: u32,
        kind: WaitKind,
        sources: Vec<WakeSource>,
        deadline: Option<MonotonicNs>,
        resume: Resume,
    ) -> Result<u64, Errno> {
        let channel = self.queue.open_channel();
        let id = match self.queue.park(ParkRequest {
            pid,
            tid,
            channel,
            kind,
            sources,
            deadline,
            target: None,
        }) {
            Ok(id) => id,
            Err(error) => {
                self.queue.release_channel(channel);
                return Err(error);
            }
        };
        self.resume.insert(id, resume);
        // A signal may already be pending in this process, for this thread or
        // -- when this thread blocks it -- for another of its parked threads.
        // Let the next sweep decide it rather than duplicating the targeting
        // rule here (the caller's host drains immediately after a park), but
        // sweep only this process: no other process's targets changed.
        if !self.sweep_pids.contains(&pid) {
            self.sweep_pids.push(pid);
        }
        Ok(channel.0)
    }

    fn finish(&mut self, wakeup: Wakeup, value: i32, flags: u32) {
        self.finish_with(wakeup, value, flags, None);
    }

    fn finish_with(&mut self, wakeup: Wakeup, value: i32, flags: u32, remainder: Option<Remainder>) {
        let direct = self.direct.contains_key(&wakeup.channel.0);
        let mut retry_token = 0;
        match self.remove_resume(wakeup.id) {
            // A direct sleeper releases its own pin before its call returns
            // (`take_direct`); a channel waiter's is released when its
            // completion is drained.
            Some(Resume::Retry(op)) if op.pins_descriptor() && direct => retry_token = op.token(),
            Some(Resume::Retry(op)) if op.pins_descriptor() => {
                self.released_retry_bindings.push((wakeup.pid, wakeup.tid, op.token()));
            }
            // (A call has no direct sleeper.) An open holds a place at its
            // FIFO instead of a pin, and a read of random bytes the rest of it.
            Some(Resume::Call(call)) if call.token > 0 || call.call.opens() || call.delivered > 0 => {
                self.released_retry_bindings.push((wakeup.pid, wakeup.tid, call.token));
            }
            Some(Resume::Epoll(request)) => {
                // Cancellation has no handler to restore the temporary mask.
                // An ordinary signal interruption leaves it for delivery.
                let restore = value != -(Errno::EINTR as i32) || flags & (wire::FLAG_CANCELLED | FROZEN) != 0;
                self.finished_epoll.push((wakeup.pid, wakeup.tid, request.token, restore));
            }
            _ => {}
        }
        self.queue.release_channel(wakeup.channel);
        self.freezable.remove(&wakeup.channel.0);
        if let Some(park) = self.direct.get_mut(&wakeup.channel.0) {
            park.result = Some((value, flags));
            park.retry_token = retry_token;
            #[cfg(feature = "direct-entry")]
            crate::sleepq::wake_park(wakeup.channel.0);
            return;
        }
        self.undrained = true;
        self.completions.push_back(Completion {
            generation: wakeup.channel.0,
            pid: wakeup.pid,
            tid: wakeup.tid,
            value,
            flags: flags & !FROZEN,
            remainder,
        });
    }

    fn remove_resume(&mut self, id: WaiterId) -> Option<Resume> {
        let resume = self.resume.remove(&id);
        if self.psync_conditions != 0 && matches!(
            resume,
            Some(Resume::PSync(PsyncResume { state: PsyncWaitState::Condition { .. }, .. }))
        ) {
            self.psync_conditions -= 1;
        }
        resume
    }

    fn forget(&mut self, wakeup: Wakeup) {
        let resume = self.remove_resume(wakeup.id);
        self.queue.release_channel(wakeup.channel);
        self.freezable.remove(&wakeup.channel.0);
        if let Some(Resume::PSync(PsyncResume { state: PsyncWaitState::Write { key }, .. })) = resume {
            // A reader held back by writer preference can proceed when the
            // last queued writer retires, even if another reader still holds it.
            crate::psync::writer_departed(self, key, i64::MIN);
        }
    }

    /// `FUTEX_WAKE[_BITSET]`: wake at most `max` waiters on `(pid, addr)`
    /// whose bitset intersects `bitset`, oldest first. Returns how many woke.
    pub fn futex_wake(&mut self, pid: u32, addr: u64, max: usize, bitset: u32) -> usize {
        let resume = &self.resume;
        let woken = self.queue.wake_limited(WakeSource::Futex { pid, addr }, max, |s| {
            match resume.get(&s.id) {
                Some(Resume::Futex { bitset: mine, .. }) => mine & bitset != 0,
                Some(_) | None => false,
            }
        });
        let count = woken.len();
        for wakeup in woken {
            let value = self
                .resume
                .get(&wakeup.id)
                .map(|r| r.woken_value())
                .unwrap_or(0);
            self.finish(wakeup, value, 0);
        }
        count
    }

    /// `FUTEX_REQUEUE` tail: move at most `max` waiters from `from` to `to`
    /// without waking them. Returns how many moved.
    pub fn futex_requeue(&mut self, pid: u32, from: u64, to: u64, max: usize) -> usize {
        if from == to {
            return 0;
        }
        self.queue.retarget(
            WakeSource::Futex { pid, addr: from },
            WakeSource::Futex { pid, addr: to },
            max,
        )
    }

    fn issue_psync_order(&mut self) -> u64 {
        self.next_psync_order = self.next_psync_order.checked_add(1)
            .expect("psync sequence exhausted");
        self.next_psync_order
    }

    pub(crate) fn park_psync(
        &mut self, pid: u32, tid: u32, token: u64, deadline: Option<MonotonicNs>,
        state: PsyncWaitState,
    ) -> Result<u64, Errno> {
        let mut sources = Vec::new();
        sources.try_reserve_exact(1).map_err(|_| Errno::ENOMEM)?;
        sources.push(WakeSource::PSync { token });
        let order = self.issue_psync_order();
        let condition = matches!(state, PsyncWaitState::Condition { .. });
        let generation = self.park(
            pid, tid, WaitKind::PSync, sources, deadline,
            Resume::PSync(PsyncResume { state, order }),
        )?;
        if condition {
            self.psync_conditions += 1;
        }
        Ok(generation)
    }

    pub(crate) fn psync_next(
        &self, token: u64, now: MonotonicNs, mut accepts: impl FnMut(&PsyncWaitState) -> bool,
    ) -> Option<(WaiterId, u32, PsyncWaitState)> {
        let source = WakeSource::PSync { token };
        self.queue.iter()
            .filter(|wait| wait.sources.contains(&source) && wait.deadline.is_none_or(|d| d > now))
            .filter_map(|wait| match self.resume.get(&wait.id) {
                Some(Resume::PSync(PsyncResume { state, order })) if accepts(state) =>
                    Some((*order, wait.id, wait.tid, state)),
                _ => None,
            })
            .min_by_key(|&(order, ..)| order)
            .map(|(_, id, tid, state)| (id, tid, state.clone()))
    }

    pub(crate) fn psync_finish(&mut self, id: WaiterId, token: u64, value: i32, flags: u32) {
        let wake = self.queue.remove_with_reason(id, WakeReason::Source(WakeSource::PSync { token }))
            .expect("live psync wait");
        self.finish(wake, value, flags);
    }

    pub(crate) fn psync_cond_state(&self, id: WaiterId) -> Option<PsyncWaitState> {
        match self.resume.get(&id) {
            Some(Resume::PSync(PsyncResume { state: state @ (PsyncWaitState::Condition { .. }
                | PsyncWaitState::ConditionMutex { .. }), .. })) => Some(state.clone()),
            _ => None,
        }
    }

    pub(crate) fn psync_cond_refers_to(&self, key: crate::memory::PsyncKey) -> bool {
        self.resume.values().any(|resume| matches!(resume, Resume::PSync(PsyncResume {
            state: PsyncWaitState::Condition { mutex, .. } | PsyncWaitState::ConditionMutex { mutex, .. }, ..
        }) if *mutex == key))
    }

    pub(crate) fn psync_parked_tid(&self, id: WaiterId) -> Option<u32> {
        self.queue.get(id).map(|park| park.tid)
    }

    pub(crate) fn psync_task_waiter(&self, pid: u32, tid: u32) -> Option<WaiterId> {
        self.queue.iter().find(|park| park.pid == pid && park.tid == tid && park.kind == WaitKind::PSync)
            .map(|park| park.id)
    }

    pub(crate) fn psync_requeue(&mut self, id: WaiterId, token: u64, state: PsyncWaitState) {
        if matches!(self.resume.get(&id), Some(Resume::PSync(PsyncResume {
            state: PsyncWaitState::ConditionMutex { .. }, ..
        }))) {
            let Some(Resume::PSync(PsyncResume { state: previous, .. })) = self.resume.get_mut(&id) else { unreachable!() };
            *previous = state;
            return;
        }

        let order = self.issue_psync_order();
        self.queue.retarget_psync(id, token);
        let previous = self.resume.get_mut(&id).expect("live condition wait");
        debug_assert!(matches!(previous, Resume::PSync(PsyncResume { state: PsyncWaitState::Condition { .. }, .. })));
        self.psync_conditions -= 1;
        *previous = Resume::PSync(PsyncResume { state, order });
    }

    pub(crate) fn psync_fail(&mut self, id: WaiterId, value: i32) {
        if let Some(wakeup) = self.queue.remove_with_reason(id, WakeReason::Interrupted) {
            self.finish(wakeup, value, 0);
        }
    }

    pub(crate) fn psync_retire_mutex_references(&mut self, key: crate::memory::PsyncKey) {
        loop {
            let id = self.resume.iter().find_map(|(id, resume)| match resume {
                Resume::PSync(PsyncResume { state: PsyncWaitState::Condition { mutex, .. }
                    | PsyncWaitState::ConditionMutex { mutex, .. }, .. }) if *mutex == key => Some(*id),
                _ => None,
            });
            let Some(id) = id else { break; };
            self.psync_fail(id, -(Errno::EINVAL as i32));
        }
    }

    pub(crate) fn psync_has_waiters(&self, token: u64) -> bool {
        let source = WakeSource::PSync { token };
        self.queue.iter().any(|sleeper| sleeper.sources.contains(&source))
    }

    pub(crate) fn psync_retire(&mut self, token: u64) {
        let source = WakeSource::PSync { token };
        loop {
            let id = self.queue.iter().find(|sleeper| sleeper.sources.contains(&source))
                .map(|sleeper| sleeper.id);
            let Some(id) = id else { break; };
            let wake = self.queue.remove_with_reason(id, WakeReason::Source(source))
                .expect("live synchronization wait");
            self.finish(wake, -(Errno::EINVAL as i32), 0);
        }
    }

    /// Transfer one permit to the oldest live waiter. A task whose absolute
    /// deadline has already elapsed does not consume a permit if the timer
    /// and this post arrive in the same kernel entry.
    pub(crate) fn psync_handoff(&mut self, token: u64, now: MonotonicNs) -> bool {
        let source = WakeSource::PSync { token };
        let id = self.queue.iter()
            .find(|sleeper| sleeper.sources.contains(&source)
                && sleeper.deadline.is_none_or(|deadline| deadline > now))
            .map(|sleeper| sleeper.id);
        if let Some(wakeup) = id.and_then(|id| self.queue.remove_with_reason(id, WakeReason::Source(source))) {
            self.finish(wakeup, 0, 0);
            true
        } else {
            false
        }
    }

    /// End every park whose deadline is at or before `now_ns`.
    ///
    /// Returns the timed futex waits that ran out, as `(pid, tid, timeout)`:
    /// an image-build kernel advances each task's logical clock by its
    /// timeout (`image_build_determinism`), as the host's deadline records
    /// did before the wait moved here. The caller applies them, so this
    /// decision stays testable without that mode's machine-wide state.
    /// (Sleeps are credited when they begin.)
    pub fn expire(&mut self, now_ns: MonotonicNs) -> Vec<(u32, u32, u64)> {
        let mut credits = Vec::new();
        while self.psync_conditions != 0 {
            let pending = self.queue.iter()
                .find(|park| park.deadline.is_some_and(|d| d <= now_ns) && matches!(
                    self.resume.get(&park.id),
                    Some(Resume::PSync(PsyncResume { state: PsyncWaitState::Condition { .. }, .. }))))
                .map(|park| park.id);
            let Some(id) = pending else { break; };
            crate::psync::condition_ended(self, id, ConditionWake::TimedOut, now_ns);
        }
        for wakeup in self.queue.expire(now_ns) {
            let resume = self.resume.get(&wakeup.id);
            match resume {
                Some(&Resume::Futex { timeout_ns: Some(ns), .. })
                | Some(&Resume::SigTimed(crate::wait_signal::SigWait {
                    timeout_ns: Some(ns),
                    ..
                }))
                | Some(&Resume::Epoll(crate::wait_epoll::Request { timeout_ns: Some(ns), .. })) => credits.push((wakeup.pid, wakeup.tid, ns)),
                _ => {}
            }
            let value = resume
                .map(|r| r.deadline_value())
                .unwrap_or(-(Errno::ETIMEDOUT as i32));
            let written = resume.and_then(Resume::queued_write);
            self.finish(wakeup, value, 0);
            if let Some(key) = written {
                crate::psync::writer_departed(self, key, now_ns);
            }
        }
        credits
    }

    /// Whether a drain needs the clock: some park has a deadline to expire,
    /// or some queued decision owes a `rem` measured against it. Without
    /// either, the clock read (a host call) is skipped.
    pub fn needs_clock(&mut self) -> bool {
        self.has_deadline()
            || self.completions.iter().any(|c| c.remainder.is_some())
    }

    /// Whether any park has a deadline, or goes on at the next turn.
    pub fn has_deadline(&mut self) -> bool {
        self.next_turn || self.queue.next_deadline_ns().is_some()
    }

    /// Nanoseconds until the earliest park deadline, saturating at zero.
    pub fn next_timeout_ns(&mut self, now_ns: MonotonicNs) -> Option<MonotonicNs> {
        if self.next_turn {
            return Some(0);
        }
        self.queue.next_deadline_ns().map(|deadline| deadline.saturating_sub(now_ns).max(0))
    }

    pub fn finish_epoll_waiter(&mut self, id: WaiterId, value: i32) {
        if let Some(wakeup) = self.queue.remove_with_reason(id, WakeReason::Source(WakeSource::Readiness)) {
            let flags = if value == -(Errno::EINTR as i32) { wire::FLAG_SUPPRESS_RESTART } else { 0 };
            self.finish(wakeup, value, flags);
        }
    }

    pub fn take_finished_epoll(&mut self) -> Vec<(u32, u32, u64, bool)> {
        core::mem::take(&mut self.finished_epoll)
    }

    pub fn note_children_changed(&mut self) {
        self.children_dirty = true;
    }

    /// The parked `wait4`/`waitid` callers, oldest first, if a child's state
    /// changed since the last call. The kernel re-polls each and reports a
    /// decision with [`Self::finish_child_waiter`].
    pub fn take_dirty_child_waiters(&mut self) -> Option<Vec<(WaiterId, u32, u32, crate::wait_child::ChildWait)>> {
        if !core::mem::take(&mut self.children_dirty) {
            return None;
        }
        let resume = &self.resume;
        Some(
            self.queue
                .iter()
                .filter_map(|s| match resume.get(&s.id) {
                    Some(Resume::Child(wait)) => Some((s.id, s.pid, s.tid, *wait)),
                    _ => None,
                })
                .collect(),
        )
    }

    /// Decide the child wait `id` of `parent` that the kernel re-polled.
    /// Returns false if it is no longer parked.
    pub fn finish_child_waiter(&mut self, id: WaiterId, parent: u32, value: i32) -> bool {
        match self
            .queue
            .remove_with_reason(id, WakeReason::Source(WakeSource::ChildEvent { parent }))
        {
            Some(wakeup) => {
                self.finish(wakeup, value, 0);
                true
            }
            None => false,
        }
    }

    /// The parked `rt_sigtimedwait` callers, oldest first, if a signal was
    /// generated since the last sweep. The kernel offers each one the signals
    /// in its set before the sweep runs ([`Self::finish_signal_waiter`]);
    /// the flag stays set for that sweep.
    pub fn dirty_signal_waiters(&self) -> Vec<(WaiterId, u32, u32, crate::wait_signal::SigWait)> {
        if !self.signals_dirty {
            return Vec::new();
        }
        self.queue
            .iter()
            .filter_map(|s| match self.resume.get(&s.id) {
                Some(Resume::SigTimed(wait)) => Some((s.id, s.pid, s.tid, *wait)),
                _ => None,
            })
            .collect()
    }

    /// Decide the `rt_sigtimedwait` `id` of `(pid, tid)` the kernel answered.
    pub fn finish_signal_waiter(&mut self, id: WaiterId, pid: u32, tid: u32, value: i32) -> bool {
        match self
            .queue
            .remove_with_reason(id, WakeReason::Source(WakeSource::Signal { pid, tid }))
        {
            Some(wakeup) => {
                self.finish(wakeup, value, 0);
                true
            }
            None => false,
        }
    }

    /// Take the sources that fired since the last pass and that calls wait
    /// for. kgpu sources belong to the GPU device's own pass
    /// (`take_dirty_kgpu_waiters`); they stay for it.
    pub fn take_dirty_sources(&mut self) -> Vec<WakeSource> {
        if self.dirty_sources.is_empty() {
            return Vec::new();
        }
        let (kgpu, dirty): (Vec<_>, Vec<_>) = core::mem::take(&mut self.dirty_sources)
            .into_iter()
            .partition(|source| crate::dri::kgpu::is_kgpu_source(*source));
        self.dirty_sources = kgpu;
        dirty
    }

    /// The parked re-executable calls that wait for one of `dirty`, oldest
    /// first.
    pub fn retry_waiters(&self, dirty: &[WakeSource]) -> Vec<(WaiterId, u32, u32, crate::wait_retry::RetryOp)> {
        if dirty.is_empty() {
            return Vec::new();
        }
        let resume = &self.resume;
        self.queue
            .iter()
            .filter_map(|s| match resume.get(&s.id) {
                Some(Resume::Retry(op)) if dirty.contains(&op.source()) => {
                    Some((s.id, s.pid, s.tid, *op))
                }
                _ => None,
            })
            .collect()
    }

    /// Take the waits to look at again, oldest first: those that wait for one
    /// of `dirty`, and at time `now`, if it was read, those that go on by
    /// themselves or whose time is up. A call is taken out, and must come
    /// back, through [`Self::keep_call`] or [`Self::finish_call`].
    ///
    /// The wait of a process that is `stopped` stays, and is taken once it goes
    /// on: what it would read may be meant for another process by then.
    ///
    /// A call whose time is up is marked, and its deadline is gone: the caller
    /// answers it if it still would block. [`Self::expire`] answers an epoll's.
    pub fn take_due(
        &mut self,
        dirty: &[WakeSource],
        now: Option<MonotonicNs>,
        stopped: &dyn Fn(u32) -> bool,
    ) -> Vec<(WaiterId, u32, u32, Due)> {
        let next_turn = now.is_some() && core::mem::take(&mut self.next_turn);
        let timed = now.is_some_and(|now| self.queue.next_deadline_ns().is_some_and(|at| at <= now));
        if dirty.is_empty() && !next_turn && !timed && !self.calls_missed {
            return Vec::new();
        }
        self.calls_missed = false;
        let mut taken = Vec::new();
        let mut over = Vec::new();
        for sleeper in self.queue.iter() {
            let timed = now.is_some_and(|now| sleeper.deadline.is_some_and(|at| at <= now));
            let (again, missed) = match self.resume.get_mut(&sleeper.id) {
                Some(Resume::Call(call)) => {
                    if timed {
                        call.over = true;
                        over.push(sleeper.id);
                    }
                    (call.over || next_turn && call.delivered > 0, &mut call.missed)
                }
                Some(Resume::Epoll(request)) => (timed, &mut request.missed),
                _ => continue,
            };
            let due = *missed || again || sleeper.sources.iter().any(|source| dirty.contains(source));
            *missed = due && stopped(sleeper.pid);
            if *missed {
                self.calls_missed = true;
            } else if due {
                taken.push((sleeper.id, sleeper.pid, sleeper.tid));
            }
        }
        over.into_iter().for_each(|id| self.queue.clear_deadline(id));
        taken
            .into_iter()
            .filter_map(|(id, pid, tid)| {
                if let Some(Resume::Epoll(request)) = self.resume.get(&id) {
                    return Some((id, pid, tid, Due::Epoll(*request)));
                }
                match self.resume.remove(&id) {
                    Some(Resume::Call(call)) => Some((id, pid, tid, Due::Call(call))),
                    _ => None,
                }
            })
            .collect()
    }

    /// The wait `id` goes on. What it asks about may have changed meanwhile, so
    /// it waits for `sources` from now on. Returns whether it is still there.
    pub fn watch(&mut self, id: WaiterId, sources: Vec<WakeSource>) -> bool {
        self.queue.set_sources(id, sources);
        self.queue.get(id).is_some()
    }

    /// Some call goes on without waiting for anything, once the host has had
    /// its turn.
    pub fn go_on_next_turn(&mut self) {
        self.next_turn = true;
    }

    /// `call` still waits for what it waited for from the start.
    pub fn keep_call(&mut self, id: WaiterId, call: BlockedCall) {
        // It is gone if its process ended meanwhile.
        if self.queue.get(id).is_some() {
            if call.delivered > 0 {
                self.next_turn = true;
            }
            self.resume.insert(id, Resume::Call(call));
        }
    }

    /// The calls that wait for `source`.
    fn calls_waiting_for(&self, source: WakeSource) -> impl Iterator<Item = &BlockedCall> {
        self.queue.iter().filter(move |sleeper| sleeper.sources.contains(&source)).filter_map(|sleeper| {
            match self.resume.get(&sleeper.id) {
                Some(Resume::Call(call)) => Some(call),
                _ => None,
            }
        })
    }

    /// `call` is answered.
    pub fn finish_call(&mut self, id: WaiterId, call: BlockedCall, value: i32, flags: u32) {
        if let Some(wakeup) = self.queue.remove_with_reason(id, WakeReason::Source(WakeSource::Readiness)) {
            self.resume.insert(id, Resume::Call(call));
            self.finish(wakeup, value, flags);
        }
    }

    /// The parked kgpu calls a kgpu source that fired since the last pass
    /// concerns, oldest first. The device re-decides each one and reports
    /// it with [`Self::finish_kgpu_waiter`]; one still pending stays parked
    /// until another source concerns it.
    pub fn take_dirty_kgpu_waiters(&mut self) -> Vec<(WaiterId, u32, u32, crate::dri::kgpu::KgpuPark)> {
        if !self.dirty_sources.iter().any(|s| crate::dri::kgpu::is_kgpu_source(*s)) {
            return Vec::new();
        }
        let (dirty, rest): (Vec<_>, Vec<_>) = core::mem::take(&mut self.dirty_sources)
            .into_iter()
            .partition(|source| crate::dri::kgpu::is_kgpu_source(*source));
        self.dirty_sources = rest;
        let resume = &self.resume;
        self.queue
            .iter()
            .filter_map(|s| match resume.get(&s.id) {
                Some(Resume::Kgpu(park)) if dirty.iter().any(|d| park.concerned_by(*d)) => {
                    Some((s.id, s.pid, s.tid, *park))
                }
                _ => None,
            })
            .collect()
    }

    /// Decide the parked kgpu call `id`.
    pub fn finish_kgpu_waiter(&mut self, id: WaiterId, park: crate::dri::kgpu::KgpuPark, value: i32) -> bool {
        match self.queue.remove_with_reason(id, WakeReason::Source(park.source())) {
            Some(wakeup) => {
                self.finish(wakeup, value, 0);
                true
            }
            None => false,
        }
    }

    /// The task that waits for program `id` to start, if it still does.
    pub fn launch_waiter(&self, id: u64) -> Option<(u32, u32)> {
        let source = WakeSource::Launch(id);
        self.queue.iter().find(|sleeper| sleeper.sources.contains(&source)).map(|sleeper| (sleeper.pid, sleeper.tid))
    }

    /// Answer the call that waits for program `id` to start.
    pub fn finish_launch(&mut self, id: u64, value: i32) {
        self.answer(WakeSource::Launch(id), value);
    }

    /// Answer the call that waits for operation `token` of `group`.
    pub fn finish_group_call(&mut self, group: u32, token: u64, value: i32) {
        self.answer(WakeSource::GroupCall { group, token }, value);
    }

    /// Let the caller of operation `token` of `group` make its call again.
    /// Returns whether somebody waits.
    pub fn continue_group_call(&mut self, group: u32, token: u64) -> bool {
        self.end_wait_for(WakeSource::GroupCall { group, token }, 0, wire::FLAG_CONTINUED)
    }

    /// The kernel launches a program for which nobody waits. The host hears that
    /// it has something to do.
    pub fn tell_of_launch(&mut self) {
        self.undrained = true;
        self.completions.push_back(Completion {
            generation: 0, pid: 0, tid: 0, value: 0, flags: wire::FLAG_LAUNCH, remainder: None,
        });
    }

    /// The call that waits for operation `token` of `group` waits for program
    /// `id` to start from now on. The host hears that it has something to do.
    pub fn turn_into_launch(&mut self, group: u32, token: u64, id: u64) -> Result<(), Errno> {
        let source = WakeSource::GroupCall { group, token };
        let waiter = self.queue.iter().find(|sleeper| sleeper.sources.contains(&source)).ok_or(Errno::ESRCH)?;
        let (waiter, generation, pid, tid) = (waiter.id, waiter.channel.0, waiter.pid, waiter.tid);
        self.queue.set_source(waiter, WaitKind::Launch, WakeSource::Launch(id));
        self.resume.insert(waiter, Resume::Launch(id));
        self.undrained = true;
        self.completions.push_back(Completion {
            generation, pid, tid, value: 0, flags: wire::FLAG_LAUNCH, remainder: None,
        });
        Ok(())
    }

    fn answer(&mut self, source: WakeSource, value: i32) {
        self.end_wait_for(source, value, 0);
    }

    fn end_wait_for(&mut self, source: WakeSource, value: i32, flags: u32) -> bool {
        let waiter = self.queue.iter().find(|sleeper| sleeper.sources.contains(&source)).map(|sleeper| sleeper.id);
        let wakeup = waiter.and_then(|waiter| self.queue.remove_with_reason(waiter, WakeReason::Source(source)));
        let waited = wakeup.is_some();
        if let Some(wakeup) = wakeup {
            self.finish(wakeup, value, flags);
        }
        waited
    }

    /// Record that `source` fired, if anything is parked to care.
    pub fn note_source_ready(&mut self, source: WakeSource) {
        // A source no park waits for is dropped, so it leaves nothing to
        // settle. A kgpu source can concern a park registered on another
        // one (`KgpuPark::concerned_by`), so it is kept for any park.
        let concerns = |sleeper: &crate::wait_queue::Sleeper| {
            crate::dri::kgpu::is_kgpu_source(source) || sleeper.sources.contains(&source)
        };
        if !self.dirty_sources.contains(&source) && self.queue.iter().any(concerns) {
            self.dirty_sources.push(source);
        }
    }

    /// Whether something happened that the next settle must act on for a
    /// parked call: a source fired, a signal was generated, a child changed or
    /// the call was answered. A park that nothing has touched is no work, however many
    /// there are. Nor is the sweep a new park asks for (`sweep_pids`): the
    /// host settles right after a channel call parks, and an in-thread call
    /// looks for its own pending signal before it sleeps.
    pub fn awaits_settle(&self) -> bool {
        self.undrained || self.settle_owed || !self.queue.is_empty()
            && (!self.dirty_sources.is_empty()
                || self.signals_dirty
                || self.children_dirty)
    }

    /// The host has to settle after this entry, whoever waits: a signal came
    /// that can stop, continue or end a process.
    pub fn owe_settle(&mut self) {
        self.settle_owed = true;
    }

    /// The host settles now.
    pub fn begin_settle(&mut self) {
        self.settle_owed = false;
    }

    /// Decide the re-executed call `id` of `(pid, tid)`.
    pub fn finish_retry_waiter(&mut self, id: WaiterId, op: crate::wait_retry::RetryOp, value: i32) -> bool {
        match self.queue.remove_with_reason(id, WakeReason::Source(op.source())) {
            Some(wakeup) => {
                self.finish(wakeup, value, 0);
                true
            }
            None => false,
        }
    }

    /// The blocked-retry bindings of completed re-executable parks, for the
    /// kernel to release. A park that was retired instead (its thread or
    /// image is gone) is not listed: that lifecycle cleanup releases it.
    pub fn take_released_retry_bindings(&mut self) -> Vec<(u32, u32, i64)> {
        core::mem::take(&mut self.released_retry_bindings)
    }

    #[cfg(test)]
    pub fn note_advisory_lock_changed_for_test(&mut self) {
        self.note_source_ready(WakeSource::AdvisoryLock);
    }

    pub fn note_signal_generated(&mut self) {
        if !self.queue.is_empty() {
            self.signals_dirty = true;
            // A signalfd may be readable.
            self.note_source_ready(WakeSource::Readiness);
        }
    }

    /// Interrupt every park a pending signal now targets, and retire every
    /// park whose task no longer exists. Runs only after a signal generation
    /// (every park), or a new park (that park's process only).
    ///
    /// A deliverable default-action stop is not an interruption. Those
    /// `(pid, tid, signum)` records let the caller apply the stop outside
    /// this borrow, since recording a child-state change re-enters the park set.
    fn sweep_signals(&mut self, table: &ProcessTable) -> Vec<(u32, u32, u32)> {
        use crate::signal::{default_action, DefaultAction, SignalHandler};
        let all = core::mem::take(&mut self.signals_dirty);
        let pids = core::mem::take(&mut self.sweep_pids);
        if !all && pids.is_empty() {
            return Vec::new();
        }
        let mut interrupt: Vec<(WaiterId, bool)> = Vec::new();
        let mut retire: Vec<WaiterId> = Vec::new();
        let mut stops = Vec::new();
        for sleeper in self.queue.iter() {
            if !all && !pids.contains(&sleeper.pid) {
                continue;
            }
            let Some(proc) = table
                .get(sleeper.pid)
                .filter(|proc| proc.is_live_explicit_tid(sleeper.tid))
            else {
                retire.push(sleeper.id);
                continue;
            };
            let Some(signum) = targeted_signal(proc, sleeper.tid) else {
                continue;
            };
            let handler = proc.signals.get_handler(signum);
            if handler == SignalHandler::Default && default_action(signum) == DefaultAction::Stop {
                stops.push((sleeper.pid, sleeper.tid, signum));
                continue;
            }
            match self.resume.get(&sleeper.id) {
                Some(Resume::Retry(op)) if !op.signal_interrupts() => continue,
                Some(Resume::Launch(_) | Resume::GroupCall) => continue,
                _ => {}
            }
            interrupt.push((sleeper.id, matches!(handler, SignalHandler::Handler(_))));
        }
        for id in retire {
            if let Some(wakeup) = self.queue.remove_with_reason(id, WakeReason::Retired) {
                self.forget(wakeup);
            }
        }
        for (id, caught) in interrupt {
            if caught {
                match self.psync_cond_state(id) {
                    Some(PsyncWaitState::Condition { .. }) => {
                        crate::psync::condition_ended(self, id, ConditionWake::Interrupted, i64::MIN);
                        continue;
                    }
                    Some(PsyncWaitState::ConditionMutex { .. }) => continue,
                    _ => {}
                }
            }
            if let Some(wakeup) = self.queue.remove_with_reason(id, WakeReason::Interrupted) {
                let resume = self.resume.get(&wakeup.id);
                let flags = resume.map(Resume::interrupted_flags).unwrap_or(0);
                let remainder = resume.and_then(Resume::interrupted_remainder);
                let value = match resume {
                    Some(Resume::Retry(op)) => op.interrupted_value(),
                    Some(Resume::Call(call)) => call.interrupted_value(),
                    _ => -(Errno::EINTR as i32),
                };
                let written = resume.and_then(Resume::queued_write);
                self.finish_with(wakeup, value, flags, remainder);
                if let Some(key) = written {
                    crate::psync::writer_departed(self, key, i64::MIN);
                }
            }
        }
        stops
    }

    /// `pthread_cancel` reached a thread parked here: end the park with
    /// `EINTR`. Returns whether a park existed. A thread that is held stays
    /// held, and acts on the cancellation when it goes on.
    pub fn cancel_task(&mut self, pid: u32, tid: u32) -> bool {
        if let Some(id) = self.psync_task_waiter(pid, tid) {
            if crate::psync::condition_ended(self, id, ConditionWake::Cancelled, i64::MIN) {
                return true;
            }
        }
        let woken = self.queue.cancel_task(pid, tid);
        let any = !woken.is_empty();
        for wakeup in woken {
            let value = match self.resume.get(&wakeup.id) {
                Some(Resume::Call(call)) => call.interrupted_value(),
                _ => -(Errno::EINTR as i32),
            };
            self.finish(wakeup, value, wire::FLAG_CANCELLED);
        }
        any
    }

    /// `pthread_cancel` of a thread may end this park, which just began.
    /// Returns whether one came before, so that the park has to end now.
    pub fn note_cancel_point(&mut self, pid: u32, tid: u32, generation: u64) -> bool {
        self.cancel_points.insert((pid, tid), generation);
        let before = self.cancels.len();
        self.cancels.retain(|&task| task != (pid, tid));
        self.cancels.len() != before
    }

    /// Another thread cancels this one. Returns whether it waits where that
    /// may end the wait; if not, it is remembered for its next such wait.
    pub fn request_cancel(&mut self, pid: u32, tid: u32) -> bool {
        let waits = self.cancel_points.get(&(pid, tid)).is_some_and(|&generation| {
            self.queue.iter().any(|park| park.channel.0 == generation)
        });
        if !waits && !self.cancels.contains(&(pid, tid)) {
            self.cancels.push((pid, tid));
        }
        waits
    }

    /// The thread is gone: drop its park without a completion.
    pub fn retire_task(&mut self, pid: u32, tid: u32) {
        self.cancel_points.remove(&(pid, tid));
        self.cancels.retain(|&task| task != (pid, tid));
        for wakeup in self.queue.cancel_task(pid, tid) {
            self.forget(wakeup);
        }
        self.held.retain(|held| held.pid != pid || held.tid != tid);
        self.retire_direct(|park| park.pid == pid && park.tid == tid);
    }

    /// The process image is gone (exit, exec, removal): drop every park
    /// without a completion, so no decision can reach a successor image.
    pub fn retire_process(&mut self, pid: u32) {
        self.cancel_points.retain(|&(p, _), _| p != pid);
        self.cancels.retain(|&(p, _)| p != pid);
        for wakeup in self.queue.retire_process(pid) {
            self.forget(wakeup);
        }
        self.completions.retain(|c| c.pid != pid || c.flags & (wire::FLAG_ENDED | wire::FLAG_LAUNCH) != 0);
        let freezable = &mut self.freezable;
        self.held.retain(|held| {
            if held.pid == pid {
                freezable.remove(&held.generation);
            }
            held.pid != pid
        });
        self.retire_direct(|park| park.pid == pid);
        self.released_retry_bindings.retain(|&(p, _, _)| p != pid);
        self.finished_epoll.retain(|&(p, _, _, _)| p != pid);
    }

    /// Drop the direct claims `retired` selects, and wake each sleeper. A
    /// channel waiter of a retired image is ended by the host's retirement
    /// marker, but a direct sleeper waits on its own wake word, which only
    /// the kernel notifies: left asleep, it would hold its Worker until the
    /// host gave up and terminated it. Woken, it finds no result and its
    /// call no longer eligible, and goes back to the channel, which answers
    /// it with that marker.
    fn retire_direct(&mut self, mut retired: impl FnMut(&DirectPark) -> bool) {
        self.direct.retain(|&generation, park| {
            if !retired(park) {
                return true;
            }
            #[cfg(feature = "direct-entry")]
            crate::sleepq::wake_park(generation);
            #[cfg(not(feature = "direct-entry"))]
            let _ = generation;
            false
        });
    }

    /// Move up to `max` records into `out`; the rest stay queued in order. So
    /// do those of processes that are `stopped`.
    ///
    /// A record that owes a `rem` write gets it first, through
    /// `write_guest(pid, addr, bytes)` (the kernel's cross-memory write);
    /// `now_ns` is the clock the remainder is measured against. If the write
    /// fails the result becomes `EFAULT`, as Linux reports a `rem` it cannot
    /// store.
    pub fn drain(
        &mut self,
        out: &mut [u8],
        max: u32,
        now_ns: MonotonicNs,
        stopped: &dyn Fn(u32) -> bool,
        write_guest: &mut dyn FnMut(u32, u64, &[u8]) -> bool,
    ) -> u32 {
        self.undrained = false;
        let fit = (out.len() / wire::RECORD_BYTES).min(max as usize);
        let (mut count, mut kept) = (0, 0);
        while count < fit && kept < self.completions.len() {
            // A launch goes on while its caller is stopped.
            if self.completions[kept].flags & wire::FLAG_LAUNCH == 0 && stopped(self.completions[kept].pid) {
                kept += 1;
                continue;
            }
            let mut completion = self.completions.remove(kept).expect("it was just looked at");
            let i = count;
            if let Some(remainder) = completion.remainder.take() {
                if !write_guest(completion.pid, remainder.addr, &remainder.timespec_at(now_ns)) {
                    completion.value = -(Errno::EFAULT as i32);
                }
            }
            completion.encode(&mut out[i * wire::RECORD_BYTES..(i + 1) * wire::RECORD_BYTES]);
            count += 1;
        }
        count as u32
    }

    /// Take the queued decisions. Test and native-host convenience.
    pub fn take_completions(&mut self) -> Vec<Completion> {
        self.completions.drain(..).collect()
    }
}

/// The pending, unblocked signal directed at `tid`, if one would be
/// delivered to it.
///
/// This is the same targeting the host applied before this module existed,
/// now in one place: a thread-directed signal targets exactly its thread; a
/// process-directed one targets the thread `pick_thread_for_shared_signal`
/// picks (the main thread when it accepts the signal). Waking any other
/// thread would complete its wait early while the signal stayed pending for
/// the intended one.
///
/// A stopped process is never interrupted: its threads resume on `SIGCONT`,
/// and `SIGCONT` is itself a generation that re-runs the sweep.
///
/// An ignored signal never interrupts (`ignored_signals`). Linux discards one
/// at generation unless it is blocked; one that was blocked and is now let
/// through -- `sigsuspend` with a mask that unblocks a default-ignored
/// SIGCHLD -- is discarded without the wait returning (the syscall restarts,
/// since no handler ran). Here it simply stays pending until the next
/// syscall boundary consumes it.
pub fn signal_targets_task(proc: &Process, tid: u32) -> bool {
    targeted_signal(proc, tid).is_some()
}

pub(crate) fn targeted_signal(proc: &Process, tid: u32) -> Option<u32> {
    if proc.state == ProcessState::Stopped {
        return None;
    }
    let blocked = proc.blocked_for(tid) | ignored_signals(proc);
    let directed = if proc.pid == tid {
        proc.main_thread_signals.pending
    } else {
        match proc.get_thread(tid) {
            Some(thread) => thread.signals.pending,
            None => return None,
        }
    };
    let directed = directed & !blocked;
    if directed != 0 {
        return Some(directed.trailing_zeros() + 1);
    }
    let mut shared = proc.signals.pending & !blocked;
    while shared != 0 {
        let signum = shared.trailing_zeros() + 1;
        if proc.pick_thread_for_shared_signal(signum) == Some(tid) {
            return Some(signum);
        }
        shared &= shared - 1;
    }
    None
}

fn apply_parked_stops(table: &mut ProcessTable, stops: &[(u32, u32, u32)]) -> bool {
    let mut recorded = false;
    for &(pid, tid, signum) in stops {
        if let Some(proc) = table.get_mut(pid) {
            recorded |= crate::signal::deliver_default_stop(proc, tid, signum);
        }
    }
    recorded
}

/// The signals whose delivery would do nothing to a running process: those
/// set to `SIG_IGN`, and those left at a default action of "ignore" (SIGCHLD,
/// SIGWINCH, ...) or "continue" (SIGCONT, whose resume happens at
/// generation). As a bit mask in the `pending` layout.
fn ignored_signals(proc: &Process) -> u64 {
    use crate::signal::{default_action, DefaultAction, SignalHandler};
    let mut mask = 0u64;
    for signum in 1..wasm_posix_shared::signal::NSIG {
        let ignored = match proc.signals.get_action(signum).handler {
            SignalHandler::Ignore => true,
            SignalHandler::Default => matches!(
                default_action(signum),
                DefaultAction::Ignore | DefaultAction::Continue
            ),
            SignalHandler::Handler(_) => false,
        };
        if ignored {
            mask |= crate::signal::sig_bit(signum);
        }
    }
    mask
}

// ---------------------------------------------------------------------------
// The one `Parks` a running kernel owns.
// ---------------------------------------------------------------------------

struct ParksGlobal(UnsafeCell<Parks>);

// SAFETY: the kernel is entered by one host thread at a time (the same
// serialization `wakeup.rs` and `fork_lifecycle.rs` rely on), and no
// reference escapes `with`.
unsafe impl Sync for ParksGlobal {}

#[cfg(not(test))]
static PARKS: ParksGlobal = ParksGlobal(UnsafeCell::new(Parks::new()));

// Native unit tests run in parallel; give each its own set.
#[cfg(test)]
std::thread_local! {
    static TEST_PARKS: core::cell::RefCell<Parks> = core::cell::RefCell::new(Parks::new());
}

pub fn with<R>(f: impl FnOnce(&mut Parks) -> R) -> R {
    #[cfg(test)]
    {
        return TEST_PARKS.with(|p| f(&mut p.borrow_mut()));
    }
    #[cfg(not(test))]
    f(unsafe { &mut *PARKS.0.get() })
}

/// The kernel's one clock read for park deadlines: `CLOCK_MONOTONIC`, in
/// nanoseconds.
///
/// Every deadline a park carries, and every expiry check, goes through here
/// and nowhere else. That is deliberate: it is the single point where a
/// deterministic scheduler replaces real time with virtual time (see §8 of
/// `docs/plans/2026-09-27-guest-waits-into-rust.md`). Hosts never see an
/// absolute deadline, only [`Parks::next_timeout_ns`]'s relative answer, so
/// no host changes when this clock does.
///
/// A machine that records or replays keeps the reading in its replication
/// log (`crate::replication`).
pub fn now_ns(host: &mut dyn crate::process::HostIO) -> Result<MonotonicNs, Errno> {
    crate::replication::clock_for_current_task(crate::replication::PARK_CLOCK, || Ok((host.host_monotonic_ns()?, 0)))
        .map(|(ns, _)| ns)
}

/// [`now_ns`] for a call of the task `tid` of `pid` that is no longer bound:
/// the reading that sets the deadline of its wait is that task's.
pub fn now_ns_for(host: &mut dyn crate::process::HostIO, pid: u32, tid: u32) -> Result<MonotonicNs, Errno> {
    crate::replication::clock_for_task(pid, tid, crate::replication::PARK_CLOCK, || Ok((host.host_monotonic_ns()?, 0)))
        .map(|(ns, _)| ns)
}

/// Record the generation of the park the current syscall just made.
///
/// The syscall dispatcher reports a park as `errno = PARKED_ERRNO`; the
/// generation travels in the return slot, which the narrow `i32` dispatch
/// path cannot carry. The kernel is entered by one caller at a time, so the
/// value set here is taken by the same entry's result writer.
pub fn note_parked_result(generation: u64) {
    with(|p| p.last_park = Some(generation));
}

pub fn take_parked_result() -> Option<u64> {
    with(|p| p.last_park.take())
}

/// Whether a call waits for a message from the POSIX message queue `source`.
pub fn receiver_waits(source: WakeSource) -> bool {
    with(|p| p.calls_waiting_for(source).any(|call| call.call.nr == ext::SYS_MQ_TIMEDRECEIVE))
}

/// How many `semop` calls that wait for semaphore set `source` do operations
/// that `counts`.
pub fn semaphore_operations(source: WakeSource, counts: impl Fn(&[crate::ipc::SemOp]) -> bool) -> usize {
    with(|p| {
        p.calls_waiting_for(source)
            .filter(|call| call.call.semaphore_operations().is_ok_and(|operations| counts(&operations)))
            .count()
    })
}

/// Record that the `EAGAIN` the current syscall answers is the caller's
/// answer, not a request for the host's blocking retry: a non-blocking
/// call that would have parked (`KGPU_SUBMIT_NONBLOCK`). The kernel
/// decides this, as it decides every other park; the channel result writer
/// takes it in the same entry and reports it to the host
/// (`wait_completion_wire::FINAL_EAGAIN_ERRNO`).
pub fn note_eagain_final() {
    with(|p| p.eagain_final = true);
}

pub fn take_eagain_final() -> bool {
    with(|p| core::mem::take(&mut p.eagain_final))
}

/// The call that answers `EAGAIN` waits no longer than until `at` on the
/// monotonic clock: it is run again then, and says itself what its end is.
pub fn note_wait_until(at: MonotonicNs) {
    with(|p| p.wait_until = Some(at));
}

pub fn take_wait_until() -> Option<MonotonicNs> {
    with(|p| p.wait_until.take())
}

/// Whether a live park owns this exact blocked-retry binding.
pub(crate) fn has_parked_retry(pid: u32, tid: u32, token: i64) -> bool {
    with(|p| {
        p.queue.iter().any(|sleeper| {
            sleeper.pid == pid
                && sleeper.tid == tid
                && matches!(p.resume.get(&sleeper.id), Some(Resume::Retry(op)) if op.token() == token)
        })
    })
}

/// A child's waitable state changed: an event was recorded, a zombie was
/// reaped, a process group changed, or a spawned child was published. Parked
/// `wait4`/`waitid` callers are re-polled by the next settle.
pub fn note_children_changed() {
    with(|p| p.note_children_changed());
}

/// The exit of process `pid`, a child of `parent`, was just recorded. The host
/// learns of it with the next completions. The parent is told (SIGCHLD, or an
/// SA_NOCLDWAIT/SIG_IGN auto-reap) by the kernel's next exit-notice pass,
/// which always runs before any wait is re-decided, so a parent's `wait`
/// never returns an exit whose SIGCHLD has not been generated (Linux's
/// exit_notify order).
///
/// WHY a queue and not an inline signal: the exit is recorded on the child's
/// `Process`, which has no access to its parent; the pass runs where the
/// process table is in hand.
pub fn note_process_ended(pid: u32, parent: u32, status: i32) {
    with(|p| {
        let flags = wire::FLAG_ENDED;
        p.completions.push_back(Completion { generation: 0, pid, tid: parent, value: status, flags, remainder: None });
        p.exit_notices.push(pid);
        p.children_dirty = true;
    });
}

/// A process was stopped or went on. The kernel tells its parent at the next
/// settle, when the process table is in hand.
pub fn note_child_stopped(notice: StopNotice) {
    with(|p| p.stop_notices.push(notice));
}

/// Take the queued stops and continues, oldest first.
pub fn take_stop_notices() -> Vec<StopNotice> {
    with(|p| core::mem::take(&mut p.stop_notices))
}

/// Advisory-lock state changed (a lock was released or downgraded, an owner
/// went away): parked lock requests are re-executed by the next settle.
pub fn note_advisory_lock_changed() {
    note_source_ready(WakeSource::AdvisoryLock);
}

/// A pipe (or the socket buffer backed by it) changed readiness: parked
/// transfers on it are re-executed by the next settle (`crate::wait_retry`).
pub fn note_pipe_ready(idx: u32) {
    note_source_ready(WakeSource::Pipe(idx));
}

/// Something a descriptor can be ready for changed, that has no source of its
/// own.
pub fn note_readiness() {
    note_source_ready(WakeSource::Readiness);
}

/// Something that calls wait for changed. Descriptions end with their
/// threads in tests, after the test's own set of parks.
pub fn note_source_ready(source: WakeSource) {
    #[cfg(test)]
    let _ = TEST_PARKS.try_with(|parks| parks.borrow_mut().note_source_ready(source));
    #[cfg(not(test))]
    with(|parks| parks.note_source_ready(source));
}

/// Take the queued exit notices, oldest first.
pub fn take_exit_notices() -> Vec<u32> {
    with(|p| core::mem::take(&mut p.exit_notices))
}

/// Put back notices that cannot be announced yet (an unpublished spawn
/// child), ahead of any queued since.
pub fn requeue_exit_notices(mut pids: Vec<u32>) {
    if pids.is_empty() {
        return;
    }
    with(|p| {
        pids.append(&mut p.exit_notices);
        p.exit_notices = pids;
    });
}

/// Called from `Process::prepare_signal_generation`.
pub fn note_signal_generated() {
    with(|p| p.note_signal_generated());
}

/// A pending process-directed signal of `pid` may now target another of its
/// threads, though nothing was generated: a mask changed, or the thread it
/// targeted exited. The next sweep re-decides the parks; a thread asleep in a
/// direct syscall has none the sweep could end, so wake it to check for
/// itself, as generation does.
pub fn note_signal_retargeted(pid: u32) {
    note_signal_generated();
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_process(pid);
    #[cfg(not(feature = "direct-entry"))]
    let _ = pid;
}

pub fn retire_process(pid: u32) {
    with(|p| p.retire_process(pid));
    crate::freeze::with(|freeze| freeze.forget_process(pid));
    // A thread of the image asleep in a direct pipe read has no park, so
    // `retire_direct` above does not reach it, and no channel request for
    // the host to answer. Wake every direct sleeper of the image: each finds
    // its image retired and takes its call to the channel, where exec's
    // retirement marker or the exit ends it.
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_process(pid);
    // Host-retried DRM sync-object waits keep their fence snapshot outside
    // this queue; the same lifecycle ends them.
    crate::dri::syncobj::forget_process(pid);
    // GPU contexts belong to the process image; the device destroys them
    // where the process table is in hand (`crate::dri::kgpu`).
    crate::dri::kgpu::note_process_retired(pid);
}

pub fn retire_task(pid: u32, tid: u32) {
    with(|p| p.retire_task(pid, tid));
    crate::freeze::with(|freeze| freeze.forget_restart(pid, tid));
    // As for `retire_process`: a direct sleeper of the task must wake to
    // leave its dropped park.
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_task(pid, tid);
    crate::dri::syncobj::forget_task(pid, tid);
}

pub fn cancel_task(pid: u32, tid: u32) -> bool {
    with(|p| p.cancel_task(pid, tid))
}

/// See [`Parks::note_cancel_point`].
pub fn note_cancel_point(pid: u32, tid: u32, generation: u64) -> bool {
    with(|p| p.note_cancel_point(pid, tid, generation))
}

/// See [`Parks::request_cancel`].
pub fn request_cancel(pid: u32, tid: u32) -> bool {
    with(|p| p.request_cancel(pid, tid))
}

/// Settle pending signals. A newly recorded stop needs another child-wait pass.
pub fn settle_signals(table: &mut ProcessTable) -> bool {
    let stops = with(|p| p.sweep_signals(table));
    apply_parked_stops(table, &stops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const MS: MonotonicNs = 1_000_000;
    const ANY: u32 = u32::MAX;

    fn futex(parks: &mut Parks, pid: u32, tid: u32, addr: u64, deadline: Option<MonotonicNs>) -> u64 {
        parks
            .park(
                pid,
                tid,
                WaitKind::Futex,
                vec![WakeSource::Futex { pid, addr }],
                deadline,
                Resume::Futex {
                    bitset: ANY,
                    timeout_ns: deadline.map(|d| d as u64),
                },
            )
            .expect("park")
    }

    #[test]
    fn a_wake_completes_the_oldest_waiters_up_to_the_count() {
        let mut parks = Parks::new();
        let first = futex(&mut parks, 10, 11, 0x100, None);
        let second = futex(&mut parks, 10, 12, 0x100, None);
        let _third = futex(&mut parks, 10, 13, 0x100, None);

        assert_eq!(parks.futex_wake(10, 0x100, 2, ANY), 2);
        let done = parks.take_completions();
        assert_eq!(
            done,
            vec![
                Completion { generation: first, pid: 10, tid: 11, value: 0, flags: 0, remainder: None },
                Completion { generation: second, pid: 10, tid: 12, value: 0, flags: 0, remainder: None },
            ]
        );
        assert_eq!(parks.len(), 1, "the third waiter must stay parked");
    }

    #[test]
    fn a_wake_reaches_only_its_own_process_and_word() {
        let mut parks = Parks::new();
        futex(&mut parks, 10, 10, 0x100, None);
        futex(&mut parks, 20, 20, 0x100, None);
        futex(&mut parks, 10, 11, 0x104, None);
        assert_eq!(parks.futex_wake(10, 0x100, usize::MAX, ANY), 1);
        assert_eq!(parks.take_completions()[0].pid, 10);
        assert_eq!(parks.len(), 2);
    }

    #[test]
    fn a_bitset_wake_skips_waiters_whose_bitset_does_not_intersect() {
        let mut parks = Parks::new();
        parks
            .park(1, 1, WaitKind::Futex, vec![WakeSource::Futex { pid: 1, addr: 8 }], None,
                Resume::Futex { bitset: 0b01, timeout_ns: None })
            .unwrap();
        parks
            .park(1, 2, WaitKind::Futex, vec![WakeSource::Futex { pid: 1, addr: 8 }], None,
                Resume::Futex { bitset: 0b10, timeout_ns: None })
            .unwrap();
        assert_eq!(parks.futex_wake(1, 8, usize::MAX, 0b10), 1);
        assert_eq!(parks.take_completions()[0].tid, 2);
    }

    #[test]
    fn a_requeued_waiter_is_woken_only_through_its_new_word() {
        let mut parks = Parks::new();
        futex(&mut parks, 1, 1, 0x10, None);
        futex(&mut parks, 1, 2, 0x10, None);
        assert_eq!(parks.futex_requeue(1, 0x10, 0x20, 1), 1);
        assert_eq!(parks.futex_wake(1, 0x10, usize::MAX, ANY), 1);
        assert_eq!(parks.take_completions()[0].tid, 2);
        assert_eq!(parks.futex_wake(1, 0x20, usize::MAX, ANY), 1);
        assert_eq!(parks.take_completions()[0].tid, 1);
    }

    #[test]
    fn a_deadline_ends_a_park_with_etimedout_and_is_reported_relative() {
        let mut parks = Parks::new();
        let generation = futex(&mut parks, 1, 1, 0x10, Some(50 * MS));
        futex(&mut parks, 1, 2, 0x10, None);
        assert_eq!(parks.next_timeout_ns(20 * MS), Some(30 * MS));
        parks.expire(49 * MS);
        assert!(parks.take_completions().is_empty(), "not due yet");
        parks.expire(50 * MS);
        assert_eq!(
            parks.take_completions(),
            vec![Completion {
                generation,
                pid: 1,
                tid: 1,
                value: -(Errno::ETIMEDOUT as i32),
                flags: 0,
                remainder: None,
            }]
        );
        assert_eq!(parks.next_timeout_ns(60 * MS), None, "the untimed waiter has no deadline");
    }

    #[test]
    fn only_a_timed_futex_that_runs_out_reports_its_timeout() {
        let mut parks = Parks::new();
        futex(&mut parks, 1, 1, 0x10, Some(50 * MS));
        futex(&mut parks, 1, 2, 0x10, Some(80 * MS));
        futex(&mut parks, 1, 3, 0x10, None);
        parks
            .park(1, 4, WaitKind::Sleep, Vec::new(), Some(10 * MS),
                Resume::Sleep { remainder: None, deadline: 10 * MS })
            .unwrap();
        // The sleep and the first futex are due; the sleep credits nothing
        // here (sleeps are credited when they begin).
        assert_eq!(parks.expire(60 * MS), vec![(1, 1, (50 * MS) as u64)]);
        // A wait woken before its deadline credits nothing either.
        assert_eq!(parks.futex_wake(1, 0x10, usize::MAX, ANY), 2);
        assert!(parks.expire(100 * MS).is_empty());
    }

    #[test]
    fn a_direct_park_keeps_its_result_for_its_sleeper() {
        let mut parks = Parks::new();
        let waiter = futex(&mut parks, 1, 2, 0x10, None);
        let other = futex(&mut parks, 1, 3, 0x10, None);
        assert!(!parks.claim_direct(waiter), "no deadline to cover");
        assert_eq!(parks.take_direct(waiter), None, "nothing decided yet");
        assert_eq!(parks.futex_wake(1, 0x10, usize::MAX, ANY), 2);
        // The direct sleeper takes its own result; only the channel waiter's
        // completion is queued for a host.
        assert_eq!(parks.take_direct(waiter), Some((0, 0, 0)));
        assert_eq!(parks.take_direct(waiter), None, "the claim is released");
        let done = parks.take_completions();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].generation, other);
    }

    #[test]
    fn a_requeued_direct_park_answers_to_its_new_word() {
        // musl's condition variables requeue a woken waiter from its
        // predecessor's barrier onto the mutex. The in-thread kernel runs
        // that requeue, so a direct sleeper and a channel waiter can move
        // together, and whichever path wakes the new word ends both.
        let mut parks = Parks::new();
        let direct = futex(&mut parks, 1, 2, 0x10, None);
        let channel = futex(&mut parks, 1, 3, 0x10, None);
        let stays = futex(&mut parks, 1, 4, 0x10, None);
        parks.claim_direct(direct);
        assert_eq!(parks.futex_requeue(1, 0x10, 0x20, 2), 2, "the two oldest move");
        assert_eq!(parks.futex_wake(1, 0x10, usize::MAX, ANY), 1, "only the third is left on the old word");
        assert_eq!(parks.take_direct(direct), None, "a requeue wakes nobody");
        let done = parks.take_completions();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].generation, stays);
        assert_eq!(parks.futex_wake(1, 0x20, usize::MAX, ANY), 2);
        assert_eq!(parks.take_direct(direct), Some((0, 0, 0)));
        let done = parks.take_completions();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].generation, channel);
        assert!(parks.is_empty());
    }

    #[test]
    fn a_direct_park_with_a_deadline_asks_for_the_timer() {
        let mut parks = Parks::new();
        let waiter = futex(&mut parks, 1, 2, 0x10, Some(50 * MS));
        assert!(parks.claim_direct(waiter));
        assert!(parks.take_direct_deadlines_changed());
        assert!(!parks.take_direct_deadlines_changed());
        // Its expiry is decided here, as a channel park's is.
        parks.expire(60 * MS);
        assert_eq!(parks.take_direct(waiter), Some((-(Errno::ETIMEDOUT as i32), 0, 0)));
        assert!(parks.take_completions().is_empty());
    }

    #[test]
    fn a_direct_sleeper_owns_the_pin_of_its_finished_lock_request() {
        let flock_wait = |parks: &mut Parks, tid: u32, token: i64| {
            let op = crate::wait_retry::RetryOp::Flock { fd: 3, operation: 2, token };
            let generation = parks
                .park(1, tid, WaitKind::AdvisoryLock, alloc::vec![op.source()], None, Resume::Retry(op))
                .unwrap();
            (generation, op)
        };
        let mut parks = Parks::new();
        let (direct, _) = flock_wait(&mut parks, 2, 7);
        let (channel, _) = flock_wait(&mut parks, 3, 8);
        parks.claim_direct(direct);
        parks.note_advisory_lock_changed_for_test();
        let dirty = parks.take_dirty_sources();
        for (id, _, _, op) in parks.retry_waiters(&dirty) {
            assert!(parks.finish_retry_waiter(id, op, 0));
        }
        // The direct sleeper gets its token to release before its call
        // returns; only the channel waiter's pin waits for the drain.
        assert_eq!(parks.take_direct(direct), Some((0, 0, 7)));
        assert_eq!(parks.take_released_retry_bindings(), alloc::vec![(1, 3, 8)]);
        assert_eq!(parks.take_completions()[0].generation, channel);

        // A request withdrawn before anything decided it hands back its
        // token too: no completion will release it.
        let (withdrawn, _) = flock_wait(&mut parks, 2, 9);
        parks.claim_direct(withdrawn);
        assert_eq!(parks.withdraw_direct(withdrawn), 9);
        assert!(parks.is_empty());
        assert!(parks.take_released_retry_bindings().is_empty());
    }

    #[test]
    fn a_withdrawn_or_retired_direct_park_leaves_nothing() {
        let mut parks = Parks::new();
        let waiter = futex(&mut parks, 1, 2, 0x10, None);
        parks.claim_direct(waiter);
        parks.withdraw_direct(waiter);
        assert!(parks.is_empty());
        assert_eq!(parks.futex_wake(1, 0x10, usize::MAX, ANY), 0);
        assert!(parks.take_completions().is_empty());

        let waiter = futex(&mut parks, 1, 2, 0x10, None);
        parks.claim_direct(waiter);
        parks.retire_process(1);
        assert!(parks.is_empty());
        assert_eq!(parks.take_direct(waiter), None);
    }

    #[test]
    fn cancellation_ends_a_park_with_eintr_and_says_so() {
        let mut parks = Parks::new();
        futex(&mut parks, 1, 3, 0x10, None);
        assert!(parks.cancel_task(1, 3));
        let done = parks.take_completions();
        assert_eq!(done[0].value, -(Errno::EINTR as i32));
        assert_eq!(done[0].flags, wire::FLAG_CANCELLED);
        assert!(!parks.cancel_task(1, 3), "a second cancel finds nothing");
    }

    #[test]
    fn a_cancel_ends_a_wait_only_where_the_thread_allows_it() {
        let mut parks = Parks::new();
        // The thread waits in a plain call, so the cancel stays for later.
        futex(&mut parks, 1, 3, 0x10, None);
        assert!(!parks.request_cancel(1, 3));
        assert!(!parks.request_cancel(1, 3));
        parks.futex_wake(1, 0x10, usize::MAX, ANY);
        // Its next cancellation point ends for it, and only that one.
        let first = futex(&mut parks, 1, 3, 0x10, None);
        assert!(parks.note_cancel_point(1, 3, first));
        assert!(parks.cancel_task(1, 3));
        let second = futex(&mut parks, 1, 3, 0x10, None);
        assert!(!parks.note_cancel_point(1, 3, second));
        assert!(!parks.request_cancel(1, 4), "another thread");
        assert!(parks.request_cancel(1, 3));
    }

    #[test]
    fn a_cancel_does_not_outlive_its_thread_or_the_wait_it_could_end() {
        let mut parks = Parks::new();
        let over = futex(&mut parks, 1, 3, 0x10, None);
        parks.note_cancel_point(1, 3, over);
        parks.futex_wake(1, 0x10, usize::MAX, ANY);
        futex(&mut parks, 1, 3, 0x10, None);
        assert!(!parks.request_cancel(1, 3), "that wait is over, and this one is a plain call");
        assert!(!parks.request_cancel(1, 4));
        parks.retire_task(1, 3);
        assert!(!parks.note_cancel_point(1, 3, 90));
        parks.retire_process(1);
        assert!(!parks.note_cancel_point(1, 4, 91));
    }

    #[test]
    fn a_freeze_ends_only_the_parks_whose_request_reads_its_request() {
        let mut parks = Parks::new();
        let reads = futex(&mut parks, 1, 3, 0x10, None);
        futex(&mut parks, 1, 4, 0x10, None);
        parks.accept_freeze(reads);
        assert_eq!(parks.interrupt_for_freeze(false), [(1, 3)]);
        let done = parks.take_completions();
        assert_eq!((done.len(), done[0].tid, done[0].value, done[0].flags), (1, 3, -(Errno::EINTR as i32), 0));
        assert_eq!(parks.interrupt_for_freeze(false), [], "a park is ended once");
        assert_eq!(parks.len(), 1);
    }

    #[test]
    fn a_turn_lets_the_held_call_of_its_thread_go_on_and_no_other() {
        let mut parks = Parks::new();
        let stopped = parks.hold(1, 1);
        let first = parks.hold_for_turn(1, 2);
        parks.hold_for_turn(2, 2);
        assert_eq!(parks.hold_for_turn(1, 2), first, "it waits once");
        assert_eq!(parks.held(), [(1, 1)]);
        parks.let_go(1);
        parks.thaw();
        let done = parks.take_completions();
        assert_eq!((done.len(), done[0].generation), (1, stopped), "neither a continue nor a thaw is a turn");

        parks.turn_came(1, 2);
        let done = parks.take_completions();
        assert_eq!((done.len(), done[0].generation, done[0].tid, done[0].flags), (1, first, 2, wire::FLAG_CONTINUED));
        parks.turn_came(1, 2);
        parks.retire_process(2);
        parks.turn_came(2, 2);
        assert_eq!(parks.take_completions(), [], "a call goes on once, and not that of a process that ended");
    }

    #[test]
    fn a_freeze_ends_the_wait_for_a_turn_of_a_request_that_reads_its_request() {
        let mut parks = Parks::new();
        let reads = parks.hold_for_turn(1, 3);
        parks.hold_for_turn(1, 4);
        parks.accept_freeze(reads);
        assert_eq!(parks.interrupt_for_freeze(true), [], "the log of a copy gives the turn");
        assert_eq!(parks.interrupt_for_freeze(false), [(1, 3)]);
        let done = parks.take_completions();
        assert_eq!((done.len(), done[0].generation, done[0].value, done[0].flags), (1, reads, -(Errno::EINTR as i32), 0));
        assert_eq!(parks.interrupt_for_freeze(false), [], "a wait is ended once");
        parks.turn_came(1, 3);
        parks.turn_came(1, 4);
        assert_eq!(parks.take_completions().len(), 1, "the other thread still waits for its turn");
    }

    #[test]
    fn a_thaw_answers_the_threads_a_freeze_holds_and_no_others() {
        let mut parks = Parks::new();
        let stopped = parks.hold(1, 1);
        let frozen = parks.hold_frozen(1, 2);
        assert_eq!(parks.hold_frozen(1, 2), frozen, "it waits once");
        assert_eq!(parks.held(), [(1, 1)]);
        parks.let_go(1);
        let done = parks.take_completions();
        assert_eq!((done.len(), done[0].generation), (1, stopped));
        parks.thaw();
        let done = parks.take_completions();
        assert_eq!((done.len(), done[0].generation, done[0].tid, done[0].flags), (1, frozen, 2, 0));
        parks.thaw();
        assert_eq!(parks.take_completions(), []);
    }

    #[test]
    fn retiring_a_process_drops_its_parks_and_decisions_silently() {
        let mut parks = Parks::new();
        futex(&mut parks, 1, 1, 0x10, None);
        futex(&mut parks, 1, 2, 0x10, None);
        futex(&mut parks, 2, 2, 0x10, None);
        parks.futex_wake(1, 0x10, 1, ANY);
        parks.retire_process(1);
        assert!(parks.take_completions().is_empty(), "no decision may reach a successor image");
        assert_eq!(parks.len(), 1);
        assert_eq!(parks.futex_wake(1, 0x10, usize::MAX, ANY), 0);
    }

    #[test]
    fn drained_records_use_the_wire_layout_and_keep_the_remainder() {
        let mut parks = Parks::new();
        let a = futex(&mut parks, 7, 8, 0x10, None);
        futex(&mut parks, 7, 9, 0x10, None);
        parks.futex_wake(7, 0x10, usize::MAX, ANY);
        let mut out = [0u8; wire::RECORD_BYTES];
        assert_eq!(parks.drain(&mut out, 8, 0, &|_| false, &mut |_, _, _| unreachable!()), 1, "only one record fits");
        assert_eq!(u64::from_le_bytes(out[0..8].try_into().unwrap()), a);
        assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(out[12..16].try_into().unwrap()), 8);
        assert_eq!(i32::from_le_bytes(out[16..20].try_into().unwrap()), 0);
        assert_eq!(parks.pending_completions(), 1, "the other record stays queued");
    }

    #[test]
    fn threads_of_a_stopped_process_wait_until_it_goes_on() {
        let mut parks = Parks::new();
        let held = parks.hold(1, 1);
        assert_eq!(parks.hold(1, 1), held, "it waits once");
        parks.hold(1, 2);
        parks.hold(1, 3);
        parks.hold(2, 2);
        parks.retire_task(1, 3);
        assert_eq!(parks.held(), [(1, 1), (1, 2), (2, 2)]);
        // What the kernel decides meanwhile waits too, but not for others.
        futex(&mut parks, 1, 4, 0x10, None);
        futex(&mut parks, 3, 3, 0x10, None);
        parks.futex_wake(1, 0x10, 1, ANY);
        parks.futex_wake(3, 0x10, 1, ANY);
        let mut out = [0u8; 8 * wire::RECORD_BYTES];
        let mut drain = |parks: &mut Parks, stopped: u32| {
            let count = parks.drain(&mut out, 8, 0, &|pid| pid == stopped, &mut |_, _, _| true) as usize;
            out[..count * wire::RECORD_BYTES].chunks(wire::RECORD_BYTES).map(|record| {
                let word = |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap());
                (word(wire::PID_OFFSET), word(wire::TID_OFFSET), word(wire::FLAGS_OFFSET))
            }).collect::<Vec<_>>()
        };
        assert_eq!(drain(&mut parks, 1), [(3, 3, 0)]);
        parks.let_go(1);
        assert_eq!(drain(&mut parks, 1), []);
        let continued = wire::FLAG_CONTINUED;
        assert_eq!(drain(&mut parks, 0), [(1, 4, 0), (1, 1, continued), (1, 2, continued)]);
        parks.retire_process(2);
        assert_eq!(parks.held(), []);
    }

    fn table_with_process() -> (ProcessTable, u32) {
        let mut table = ProcessTable::new();
        let pid = table.create_process().expect("process");
        (table, pid)
    }

    #[test]
    fn a_signal_for_the_parked_thread_interrupts_it() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        let generation = futex(&mut parks, pid, pid, 0x10, Some(i64::MAX));
        parks.sweep_signals(&table);
        assert!(parks.take_completions().is_empty(), "nothing pending yet");

        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        assert_eq!(
            parks.take_completions(),
            vec![Completion {
                generation,
                pid,
                tid: pid,
                value: -(Errno::EINTR as i32),
                flags: wire::FLAG_SUPPRESS_RESTART,
                remainder: None,
            }],
            "a timed futex must not be restarted by SA_RESTART"
        );
    }

    /// What `kernel_serve_call` (through `settle`) finds right after
    /// a park: a signal already pending for the parking thread decides the
    /// park at once, with no generation in between. The host must collect
    /// it now (the export answers -2); nothing else would drain it.
    #[test]
    fn a_park_made_with_its_signal_already_pending_is_decided_at_park() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        // No note_signal_generated: the signal predates the park.
        let generation = futex(&mut parks, pid, pid, 0x10, None);
        assert_eq!(parks.pending_completions(), 0, "parking alone decides nothing");
        parks.sweep_signals(&table);
        assert_eq!(parks.pending_completions(), 1, "the park's own sweep decides it");
        let completions = parks.take_completions();
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].generation, generation);
        assert_eq!(completions[0].value, -(Errno::EINTR as i32));
    }

    /// A pthread_cancel that was pending when the thread parked: the fresh
    /// park is cancelled before the follow-up, which must report the decision.
    #[test]
    fn a_park_cancelled_before_its_followup_is_decided_at_park() {
        let (table, pid) = table_with_process();
        let mut parks = Parks::new();
        let generation = futex(&mut parks, pid, pid, 0x10, None);
        assert!(parks.cancel_task(pid, pid));
        parks.sweep_signals(&table);
        assert_eq!(parks.pending_completions(), 1);
        let completions = parks.take_completions();
        assert_eq!(completions[0].generation, generation);
        assert_eq!(completions[0].flags & wire::FLAG_CANCELLED, wire::FLAG_CANCELLED);
    }

    /// The ordinary case the follow-up exists for: a fresh park with nothing
    /// pending is undecided, so the host only keeps its deadline timer.
    #[test]
    fn a_fresh_park_with_nothing_pending_is_undecided() {
        let (table, pid) = table_with_process();
        let mut parks = Parks::new();
        futex(&mut parks, pid, pid, 0x10, Some(5 * MS));
        parks.sweep_signals(&table);
        assert_eq!(parks.pending_completions(), 0);
        assert_eq!(parks.next_timeout_ns(0), Some(5 * MS));
    }

    #[test]
    fn a_blocked_signal_leaves_the_park_alone() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        futex(&mut parks, pid, pid, 0x10, None);
        let usr1 = wasm_posix_shared::signal::SIGUSR1;
        let proc = table.get_mut(pid).unwrap();
        proc.set_blocked_for(pid, crate::signal::sig_bit(usr1));
        proc.raise_signal(usr1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        assert!(parks.take_completions().is_empty());
        assert_eq!(parks.len(), 1);
    }

    #[test]
    fn only_its_answer_ends_the_wait_for_a_launch() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        let mut launch = |id| {
            parks.park(pid, pid, WaitKind::Launch, vec![WakeSource::Launch(id)], None, Resume::Launch(id)).unwrap()
        };
        let generation = launch(7);
        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        parks.finish_launch(8, 0);
        assert!(parks.take_completions().is_empty());
        assert_eq!(parks.launch_waiter(7), Some((pid, pid)));

        parks.finish_launch(7, -(Errno::ENOENT as i32));
        let [done] = &parks.take_completions()[..] else { panic!("one answer") };
        assert_eq!((done.generation, done.value, done.flags), (generation, -(Errno::ENOENT as i32), 0));
        assert_eq!(parks.launch_waiter(7), None);
        // The caller is gone, or was answered.
        parks.finish_launch(7, 0);
        assert!(parks.take_completions().is_empty());
    }

    #[test]
    fn an_ignored_signal_leaves_the_park_alone() {
        use crate::signal::{SignalAction, SignalHandler};
        use wasm_posix_shared::signal::{SIGCHLD, SIGCONT};
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        futex(&mut parks, pid, pid, 0x10, None);
        let proc = table.get_mut(pid).unwrap();
        // A process-directed default-ignored signal is discarded when it is
        // generated, but a default-continue SIGCONT stays pending, and so
        // does a thread-directed SIGCHLD. Neither would run anything.
        proc.raise_signal(SIGCONT);
        proc.main_thread_signals.raise(SIGCHLD);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        assert!(parks.take_completions().is_empty(), "nothing would run");

        // A handler makes the same pending SIGCONT a reason to return.
        table
            .get_mut(pid)
            .unwrap()
            .signals
            .set_action(SIGCONT, SignalAction { handler: SignalHandler::Handler(1), ..SignalAction::default() })
            .unwrap();
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        assert_eq!(parks.take_completions().len(), 1);
    }

    #[test]
    fn a_stopped_process_is_not_interrupted() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        futex(&mut parks, pid, pid, 0x10, None);
        let proc = table.get_mut(pid).unwrap();
        proc.state = ProcessState::Stopped;
        proc.raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        assert!(parks.take_completions().is_empty());
    }

    #[test]
    fn a_default_stop_leaves_all_threads_parked_through_continue() {
        use crate::process::ThreadInfo;
        use wasm_posix_shared::signal::{SIGCONT, SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU};

        for (signum, directed) in [
            (SIGTSTP, false),
            (SIGTSTP, true),
            (SIGSTOP, false),
            (SIGTTIN, false),
            (SIGTTOU, false),
        ] {
            let (mut table, pid) = table_with_process();
            let worker = 99;
            let proc = table.get_mut(pid).unwrap();
            proc.add_thread(ThreadInfo::new(worker, 0, 0, 0));
            let mut parks = Parks::new();
            futex(&mut parks, pid, pid, 0x10, None);
            futex(&mut parks, pid, worker, 0x20, None);
            let target = if directed {
                assert!(proc.raise_for_thread(worker, signum));
                worker
            } else {
                assert!(proc.raise_signal(signum));
                pid
            };
            parks.note_signal_generated();

            let stops = parks.sweep_signals(&table);
            assert_eq!(stops, vec![(pid, target, signum)]);
            assert!(apply_parked_stops(&mut table, &stops));
            assert_eq!(table.get(pid).unwrap().state, ProcessState::Stopped);
            assert_eq!(parks.len(), 2);
            assert!(parks.take_completions().is_empty());

            table.get_mut(pid).unwrap().raise_signal(SIGCONT);
            parks.note_signal_generated();
            assert!(parks.sweep_signals(&table).is_empty());
            assert_eq!(table.get(pid).unwrap().state, ProcessState::Running);
            assert_eq!(parks.len(), 2);
            assert!(parks.take_completions().is_empty());
        }
    }

    /// A caught stop signal is an ordinary interruption. Only the default
    /// action stays inside the call.
    #[test]
    fn a_caught_stop_still_interrupts_the_park() {
        use crate::signal::{SignalAction, SignalHandler};
        use wasm_posix_shared::signal::SIGTSTP;
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        futex(&mut parks, pid, pid, 0x10, None);
        table
            .get_mut(pid)
            .unwrap()
            .signals
            .set_action(
                SIGTSTP,
                SignalAction {
                    handler: SignalHandler::Handler(1),
                    ..SignalAction::default()
                },
            )
            .unwrap();
        table.get_mut(pid).unwrap().raise_signal(SIGTSTP);
        parks.note_signal_generated();
        assert!(parks.sweep_signals(&table).is_empty());
        assert_eq!(parks.take_completions().len(), 1);
        assert_eq!(table.get(pid).unwrap().state, ProcessState::Running);
    }

    #[test]
    fn a_park_of_a_vanished_process_is_retired_by_the_sweep() {
        let (table, _pid) = table_with_process();
        let mut parks = Parks::new();
        futex(&mut parks, 9_999, 9_999, 0x10, None);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        assert!(parks.take_completions().is_empty());
        assert!(parks.is_empty());
    }

    fn sleep(parks: &mut Parks, pid: u32, tid: u32, deadline: MonotonicNs, rem: Option<u64>) -> u64 {
        parks
            .park(
                pid,
                tid,
                WaitKind::Sleep,
                Vec::new(),
                Some(deadline),
                Resume::Sleep {
                    remainder: rem,
                    deadline,
                },
            )
            .expect("park")
    }

    #[test]
    fn a_sleep_that_runs_out_succeeds_and_owes_no_remainder() {
        let mut parks = Parks::new();
        let generation = sleep(&mut parks, 1, 1, 10 * MS, Some(0x40));
        parks.expire(10 * MS);
        assert_eq!(
            parks.take_completions(),
            vec![Completion { generation, pid: 1, tid: 1, value: 0, flags: 0, remainder: None }]
        );
    }

    #[test]
    fn an_interrupted_sleep_answers_eintr_and_writes_the_unslept_time() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        let generation = sleep(&mut parks, pid, pid, 3_250 * MS, Some(0x40));
        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);

        let mut writes = Vec::new();
        let mut out = [0u8; wire::RECORD_BYTES];
        let drained = parks.drain(&mut out, 1, 1_000 * MS, &|_| false, &mut |p, addr, bytes| {
            writes.push((p, addr, bytes.to_vec()));
            true
        });
        assert_eq!(drained, 1);
        assert_eq!(u64::from_le_bytes(out[0..8].try_into().unwrap()), generation);
        assert_eq!(
            i32::from_le_bytes(out[16..20].try_into().unwrap()),
            -(Errno::EINTR as i32)
        );
        assert_eq!(
            u32::from_le_bytes(out[20..24].try_into().unwrap()),
            wire::FLAG_SUPPRESS_RESTART,
            "SA_RESTART never restarts a sleep"
        );
        assert_eq!(writes.len(), 1);
        let (p, addr, bytes) = &writes[0];
        assert_eq!((*p, *addr), (pid, 0x40));
        assert_eq!(i64::from_le_bytes(bytes[0..8].try_into().unwrap()), 2);
        assert_eq!(i64::from_le_bytes(bytes[8..16].try_into().unwrap()), 250_000_000);
    }

    #[test]
    fn an_unwritable_remainder_turns_the_result_into_efault() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        sleep(&mut parks, pid, pid, 5 * MS, Some(0x40));
        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        let mut out = [0u8; wire::RECORD_BYTES];
        parks.drain(&mut out, 1, 0, &|_| false, &mut |_, _, _| false);
        assert_eq!(
            i32::from_le_bytes(out[16..20].try_into().unwrap()),
            -(Errno::EFAULT as i32)
        );
    }

    fn child_wait(parks: &mut Parks, pid: u32, tid: u32) -> u64 {
        let wait = crate::wait_child::ChildWait::wait4(-1, 0, 0, 0).unwrap();
        parks
            .park(
                pid,
                tid,
                WaitKind::ChildWait { options: 0 },
                vec![WakeSource::ChildEvent { parent: pid }],
                None,
                Resume::Child(wait),
            )
            .expect("park")
    }

    #[test]
    fn process_exit_is_reported_and_retires_its_child_waits_without_touching_live_waiters() {
        use crate::wait_child::{ChildWait, P_ALL};
        use wasm_posix_shared::{signal::{SIGKILL, SIGTERM}, wait::WEXITED};

        for signal in [None, Some(SIGTERM), Some(SIGKILL)] {
            for wait in [
                ChildWait::wait4(-1, 0, 0, 0).unwrap(),
                ChildWait::waitid(P_ALL, 0, WEXITED, 8, 0).unwrap(),
            ] {
                let live = with(|parks| {
                    *parks = Parks::new();
                    parks.park(42, 42, WaitKind::ChildWait { options: 0 },
                        vec![WakeSource::ChildEvent { parent: 42 }], None,
                        Resume::Child(wait)).unwrap();
                    child_wait(parks, 7, 7)
                });
                let mut process = Process::new(42);
                assert!(match signal {
                    Some(signal) => process.record_signal_exit(signal),
                    None => process.record_normal_exit(0),
                });
                with(|parks| {
                    assert_eq!(parks.len(), 1);
                    assert!(!parks.cancel_task(42, 42), "dead image has no wait");
                    assert!(parks.cancel_task(7, 7), "live waiter survives");
                    // The host learns of the end first, also of a process that
                    // is gone by then.
                    parks.retire_process(42);
                    let done = parks.take_completions();
                    assert_eq!(done.len(), 2);
                    let status = signal.map_or(0, |signal| 128 + signal as i32);
                    assert_eq!((done[0].flags, done[0].pid, done[0].value), (wire::FLAG_ENDED, 42, status));
                    assert_eq!((done[1].generation, done[1].pid), (live, 7));
                });
            }
        }
    }

    #[test]
    fn child_waiters_are_offered_only_after_a_child_change() {
        let mut parks = Parks::new();
        let generation = child_wait(&mut parks, 5, 5);
        futex(&mut parks, 5, 6, 0x10, None);
        assert_eq!(parks.take_dirty_child_waiters(), None, "nothing changed yet");
        parks.note_children_changed();
        let waiters = parks.take_dirty_child_waiters().expect("dirty");
        assert_eq!(waiters.len(), 1, "only the child wait is offered, not the futex");
        let (id, pid, tid, _) = waiters[0];
        assert_eq!((pid, tid), (5, 5));
        assert_eq!(parks.take_dirty_child_waiters(), None, "the flag is consumed");

        assert!(parks.finish_child_waiter(id, pid, 42));
        assert_eq!(
            parks.take_completions(),
            vec![Completion { generation, pid: 5, tid: 5, value: 42, flags: 0, remainder: None }]
        );
        assert!(!parks.finish_child_waiter(id, pid, 42), "a decided waiter is gone");
    }

    #[test]
    fn an_interrupted_child_wait_may_be_restarted() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        child_wait(&mut parks, pid, pid);
        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        let done = parks.take_completions();
        assert_eq!(done[0].value, -(Errno::EINTR as i32));
        assert_eq!(done[0].flags, 0, "SA_RESTART restarts wait4/waitid");
    }

    fn sigtimed(parks: &mut Parks, pid: u32, tid: u32, deadline: Option<MonotonicNs>) -> u64 {
        parks
            .park(
                pid,
                tid,
                WaitKind::SigTimedWait { mask: 1 },
                vec![WakeSource::Signal { pid, tid }],
                deadline,
                Resume::SigTimed(crate::wait_signal::SigWait {
                    mask: 1,
                    info: 0,
                    timeout_ns: deadline.map(|d| d as u64),
                }),
            )
            .expect("park")
    }

    #[test]
    fn a_sigtimedwait_that_runs_out_answers_eagain_and_credits_its_timeout() {
        let mut parks = Parks::new();
        let generation = sigtimed(&mut parks, 3, 3, Some(40 * MS));
        assert_eq!(parks.expire(40 * MS), vec![(3, 3, (40 * MS) as u64)]);
        assert_eq!(
            parks.take_completions(),
            vec![Completion {
                generation,
                pid: 3,
                tid: 3,
                value: -(Errno::EAGAIN as i32),
                flags: 0,
                remainder: None
            }]
        );
    }

    #[test]
    fn sigtimedwaiters_are_offered_signals_only_after_a_generation() {
        let mut parks = Parks::new();
        let generation = sigtimed(&mut parks, 3, 4, None);
        child_wait(&mut parks, 3, 5);
        parks.signals_dirty = false;
        assert!(parks.dirty_signal_waiters().is_empty(), "no generation yet");
        parks.note_signal_generated();
        let waiters = parks.dirty_signal_waiters();
        assert_eq!(waiters.len(), 1, "only the sigtimedwait is offered");
        let (id, pid, tid, wait) = waiters[0];
        assert_eq!((pid, tid, wait.mask), (3, 4, 1));
        assert!(parks.signals_dirty, "the sweep still runs after the offer");
        assert!(parks.finish_signal_waiter(id, pid, tid, 10));
        assert_eq!(parks.take_completions()[0], Completion {
            generation,
            pid: 3,
            tid: 4,
            value: 10,
            flags: 0,
            remainder: None
        });
    }

    #[test]
    fn interrupted_signal_waits_are_never_restarted() {
        let (mut table, pid) = table_with_process();
        let mut parks = Parks::new();
        parks
            .park(pid, pid, WaitKind::SigTimedWait { mask: 0 }, Vec::new(), None, Resume::Suspend)
            .unwrap();
        table.get_mut(pid).unwrap().raise_signal(wasm_posix_shared::signal::SIGUSR1);
        parks.note_signal_generated();
        parks.sweep_signals(&table);
        let done = parks.take_completions();
        assert_eq!(done[0].value, -(Errno::EINTR as i32));
        assert_eq!(done[0].flags, wire::FLAG_SUPPRESS_RESTART);
    }

    #[test]
    fn a_cancelled_sleep_owes_no_remainder() {
        let mut parks = Parks::new();
        sleep(&mut parks, 1, 1, 5 * MS, Some(0x40));
        assert!(parks.cancel_task(1, 1));
        assert_eq!(parks.take_completions()[0].remainder, None);
    }
}
