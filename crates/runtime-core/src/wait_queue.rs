//! Kernel-owned queue of sleeping tasks.
//!
//! # Why this exists
//!
//! Today the kernel has no concept of a sleeping task at all. Readiness,
//! would-block classification and the stable retry target are all computed
//! here in Rust, but the *wait itself* lives in the host: seven independent
//! parking mechanisms in `host/src/kernel-worker.ts`, each with its own
//! container, its own `setTimeout`, and its own wake routing. `ProcessState`
//! has no `Blocked` variant; every deadline in the machine is a JavaScript
//! `Date.now()` comparison.
//!
//! That multiplicity -- not the line count of any one handler -- is the cost.
//! Seven mechanisms means seven chances to lose a wakeup, and a lost wakeup
//! is a silent hang with no error message. This module is the single
//! mechanism that replaces them.
//!
//! # Status: LIVE as the deadline authority
//!
//! The queue now owns every finite timeout for `poll`, `ppoll`, `select`,
//! `pselect6`, `epoll_pwait` and `sigtimedwait`. The host arms a wait through
//! [`global::open_deadline`], asks [`global::remaining_ns`] whether it has
//! expired, and retires it through [`global::close`]. That replaces the
//! wall-clock `Date.now()` arithmetic those calls used to do, which invariant
//! 4 below explains is a real defect and not a stylistic difference.
//!
//! The first kernel-owned *parks* are live too: `futex` parks in a second
//! instance of this queue owned by [`crate::wait_park`], which decides each
//! parked task's result. The remaining parks are still host-owned: the
//! mechanisms in `kernel-worker.ts` still hold their timers and route their
//! wakeups (`docs/plans/2026-09-27-guest-waits-into-rust.md` orders the rest). Moving
//! those is the remaining work, and [`WaitQueue::next_deadline_ns`] is the
//! export they need. See [`crate::wait_shadow`] for the differential
//! comparison that increment is gated on.
//!
//! # The four invariants this queue must reproduce
//!
//! 1. **Execution-generation identity.** Most host containers are keyed on
//!    `ChannelInfo` *object identity* rather than on `(pid, channel_offset)`,
//!    because `exec` may reuse both the pid and the mailbox offset
//!    (`kernel-worker.ts:3086-3090`). A numeric key would let a timer armed
//!    before an `exec` complete a request issued after it. The Rust analogue
//!    is [`ChannelGeneration`]: a monotone, never-reused identity minted per
//!    channel registration and retired on exec or teardown -- the same device
//!    `OfdId` already uses for open file descriptions.
//!
//! 2. **A wake never redirects to a recycled object.** A retired generation
//!    matches nothing. Like a pinned SysV operation observing `IPC_RMID`, the
//!    correct outcome of "the thing you were waiting on is gone" is a
//!    truthful failure, never a silent reattachment to its successor.
//!
//! 3. **The retry target lives on the sleeper.** `BlockingRetryTarget` is
//!    deliberately non-`Clone` so that an exact release consumes it. While a
//!    task sleeps *in the kernel*, the pin can be held directly by its
//!    [`Sleeper`] -- there is no opaque token to hand out and no host-held
//!    key to take back. [`Sleeper::target`] is that home.
//!
//! 4. **A deadline is monotonic.** The host scheduler compares wall-clock
//!    `Date.now()`, so a system clock step can make a sleep return early or
//!    late. This queue takes `now_ns` from `CLOCK_MONOTONIC` and never reads
//!    a clock itself, which keeps it pure and makes the clock source the
//!    caller's explicit, reviewable choice.
//!
//! # What is deliberately *not* here
//!
//! No host import. The three irreducible host acts -- notice a request,
//! publish a completion and notify the guest's channel word, re-enter the
//! kernel at a deadline -- all already exist. [`WaitQueue::next_deadline_ns`]
//! is what lets one host timer for the whole machine replace the per-waiter
//! timers spread across eight containers.

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet, BinaryHeap};
use alloc::vec::Vec;
use core::cmp::Reverse;

use wasm_posix_shared::Errno;

use crate::blocked_retry::{BlockingRetryOperation, BlockingRetryTarget};

/// Nanoseconds on `CLOCK_MONOTONIC`.
///
/// Signed because the host boundary marshals `i64`, and because "no deadline"
/// is expressed as [`Option::None`] rather than as a sentinel value.
pub type MonotonicNs = i64;

/// A never-reused identity for one parked task.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct WaiterId(pub u64);

/// A never-reused identity for one channel *execution generation*.
///
/// See invariant 1 in the module docs. This is the Rust replacement for
/// keying a host `Map` on a `ChannelInfo` object.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct ChannelGeneration(pub u64);

/// What can end a wait, named rather than encoded.
///
/// The existing wake-event wire packs every kind into one `u32 idx` whose
/// meaning depends on the type byte: pipe indices are small, PCM streams
/// start at `0x2000_0000`, accept indices come from a separate counter, pids
/// reuse the same field, and two kinds always send zero. That is a
/// partitioned namespace, not a type. Making it an enum is the point: an
/// unhandled source becomes a compile error instead of a lost wakeup.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum WakeSource {
    /// A pipe became readable or writable. `idx` is the kernel pipe index.
    Pipe(u32),
    /// A listening socket's accept queue changed. `idx` is from
    /// `wakeup::alloc_accept_wake_idx`.
    Accept(u32),
    /// A PCM playback stream changed readiness.
    PcmStream(u32),
    /// Advisory-lock state changed somewhere in the machine.
    ///
    /// Broad today because the host cannot key it. A kernel-owned queue can
    /// narrow this later; it is kept as a distinct variant so that narrowing
    /// is a local change rather than a re-encoding.
    AdvisoryLock,
    /// AF_UNIX datagram send readiness changed somewhere in the machine.
    DatagramWritable,
    /// An epoll with a retained waiter received a readiness notification.
    Epoll,
    /// A child of this parent changed state (exit, stop, continue).
    ChildEvent { parent: u32 },
    /// A signal became deliverable to this task.
    Signal { pid: u32, tid: u32 },
    /// A futex word was woken. `addr` is a guest address.
    Futex { pid: u32, addr: u64 },
    /// A process entered the stopped state.
    ProcessStopped { pid: u32 },
    /// A stopped process was continued.
    ProcessContinued { pid: u32 },
    /// A kernel process-shared pthread object changed (`crate::pshared`):
    /// a mutex was released, a condition signaled, a barrier round
    /// completed. `id` is the object's table ID.
    PShared { id: u32 },
    /// A GPU context retired work up to `seqno`, or (with `u64::MAX`) can
    /// never retire more: it was lost or destroyed. A waiter on a sequence
    /// number at or below `seqno` is re-decided (`crate::dri::kgpu`).
    KgpuSeqno { device: u32, context: u32, seqno: u64 },
    /// An object in the address-independent process-shared table.
    PSync { token: u64 },
    /// The program with this number started, or will not start
    /// (`crate::program_control`).
    Launch(u64),
    /// The counter of the eventfd with this backing index changed.
    EventFd(u32),
    /// A POSIX message queue gained or lost a message. The number is its
    /// identity, not a descriptor.
    MessageQueue(u64),
    /// A System V message queue changed or is gone. The number is its
    /// generation, not its public ID, which may be used again.
    SysvQueue(u64),
    /// The same for a System V semaphore set.
    SemaphoreSet(u64),
    /// Something else that a descriptor can be ready for changed: a datagram
    /// queue, a terminal, a timer, a device, a file that is being fetched.
    Readiness,
}

impl WakeSource {
    /// Whether this source carries no identity and therefore matches every
    /// waiter registered for its kind.
    ///
    /// Two of the seven wire kinds are broad today. Reporting this explicitly
    /// is what lets a caller count broad wakes and drive the count to zero,
    /// rather than leaving an untargeted sweep as permanent background
    /// behaviour.
    pub fn is_broad(self) -> bool {
        matches!(self, Self::AdvisoryLock | Self::DatagramWritable | Self::Epoll | Self::Readiness)
    }
}

/// Why a task is asleep.
///
/// Deliberately `Copy` and `PartialEq`: shadow comparison and tests must be
/// able to describe an expected wait without owning one. The non-`Clone`
/// retry authority lives in [`Sleeper::target`] instead of inside this enum,
/// which is also where invariant 3 says it belongs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitKind {
    /// A data-transfer syscall that returned `EAGAIN` (or, for `connect`,
    /// `EINPROGRESS`/`EALREADY`) and holds a pinned target.
    Transfer { operation: BlockingRetryOperation },
    /// `poll` / `ppoll`.
    Poll,
    /// `select` / `pselect6`.
    Select,
    /// `epoll_wait` / `epoll_pwait`.
    EpollWait,
    /// `nanosleep` / `clock_nanosleep` / `usleep`: a deadline and nothing else.
    Sleep,
    /// `sigtimedwait` with the mask the task is waiting on.
    SigTimedWait { mask: u64 },
    /// `wait4` / `waitid` with the caller's options.
    ChildWait { options: u32 },
    /// `FUTEX_WAIT` / `FUTEX_WAIT_BITSET`.
    Futex,
    PSync,
    /// `fcntl(F_SETLKW)` / blocking `flock`.
    AdvisoryLock,
    /// A completed result withheld from a stopped process until `SIGCONT`.
    StoppedPublication,
    /// A `kandelo.kgpu.v2` wait for a sequence number to retire.
    Kgpu,
    /// `posix_spawn`, until its program starts.
    Launch,
}

/// One parked task.
///
/// Not `Clone`: it may own a [`BlockingRetryTarget`], whose whole purpose is
/// that exactly one release consumes it.
pub struct Sleeper {
    pub id: WaiterId,
    pub pid: u32,
    pub tid: u32,
    /// The execution generation that parked. Invariant 1.
    pub channel: ChannelGeneration,
    pub kind: WaitKind,
    /// Every source that may end this wait. Empty means deadline-only.
    pub sources: Vec<WakeSource>,
    /// `CLOCK_MONOTONIC` deadline; `None` means wait forever.
    pub deadline: Option<MonotonicNs>,
    /// The pinned resource authority for a transfer wait. Invariant 3.
    pub target: Option<BlockingRetryTarget>,
}

impl Sleeper {
    /// Whether this sleeper is ended by `source`.
    fn matches(&self, source: WakeSource) -> bool {
        self.sources.iter().any(|s| *s == source)
    }
}

/// A request to park, before an identity has been assigned.
pub struct ParkRequest {
    pub pid: u32,
    pub tid: u32,
    pub channel: ChannelGeneration,
    pub kind: WaitKind,
    pub sources: Vec<WakeSource>,
    pub deadline: Option<MonotonicNs>,
    pub target: Option<BlockingRetryTarget>,
}

/// Why a sleeper stopped sleeping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WakeReason {
    /// A readiness source fired.
    Source(WakeSource),
    /// The deadline passed.
    Deadline,
    /// A signal became deliverable, or the task was cancelled.
    Interrupted,
    /// The channel generation was retired (exec, exit, teardown).
    Retired,
}

/// One task that has been taken off the queue, with the reason.
pub struct Wakeup {
    pub id: WaiterId,
    pub pid: u32,
    pub tid: u32,
    pub channel: ChannelGeneration,
    pub kind: WaitKind,
    pub reason: WakeReason,
    /// The pin, handed back to the caller that will re-execute the syscall.
    pub target: Option<BlockingRetryTarget>,
}

/// Counters that make the queue's own health assertable.
///
/// A missed wakeup has no error message, so the only way to see one before a
/// user does is to count the things that stand in for it. `broad_wakes` and
/// `deadline_expiries_with_sources` are the two numbers that must trend to
/// zero as families cut over; a test can assert on them directly.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WaitQueueStats {
    /// Sleepers parked since construction.
    pub parked: u64,
    /// Sleepers woken by a precisely identified source.
    pub woken_by_source: u64,
    /// Sleepers woken because their deadline passed.
    pub woken_by_deadline: u64,
    /// Sleepers woken by a source carrying no identity.
    ///
    /// Every one of these is a wake the kernel could not target. This is the
    /// measure of how much untargeted sweeping remains.
    pub broad_wakes: u64,
    /// Deadline expiries for sleepers that *had* a readiness source.
    ///
    /// This is the fallback-timer counter. A transfer or poll waiter that
    /// times out having registered a real source either genuinely timed out
    /// or lost a wakeup, and the two are indistinguishable from inside. A
    /// nonzero value under a workload that should never time out is the
    /// signature of a lost wakeup.
    pub deadline_expiries_with_sources: u64,
    /// Sleepers dropped because their execution generation was retired.
    pub retired: u64,
    /// Sleepers cancelled explicitly (thread cancel, signal interrupt).
    pub cancelled: u64,
}

/// The single kernel-owned parking mechanism.
///
/// Ordering is insertion order throughout, matching the host `Map` iteration
/// the seven mechanisms rely on today. A `BTreeMap` keyed on the monotone
/// [`WaiterId`] gives that for free and keeps lookup logarithmic.
pub struct WaitQueue {
    /// Dormant until wiring lands. See the module docs.
    enabled: bool,
    next_waiter: u64,
    next_generation: u64,
    sleepers: BTreeMap<WaiterId, Sleeper>,
    /// Min-heap of deadlines, with lazy deletion.
    ///
    /// A sleeper woken by readiness before its deadline leaves a stale entry
    /// behind. Popping validates against `sleepers`, so a stale entry is a
    /// cheap discard rather than a correctness problem -- and because
    /// `WaiterId` is never reused, a stale entry can never match a later
    /// sleeper.
    deadlines: BinaryHeap<Reverse<(MonotonicNs, WaiterId)>>,
    /// Channel generations that are still live.
    live_channels: BTreeSet<ChannelGeneration>,
    stats: WaitQueueStats,
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            next_waiter: 1,
            next_generation: 1,
            sleepers: BTreeMap::new(),
            deadlines: BinaryHeap::new(),
            live_channels: BTreeSet::new(),
            stats: WaitQueueStats {
                parked: 0,
                woken_by_source: 0,
                woken_by_deadline: 0,
                broad_wakes: 0,
                deadline_expiries_with_sources: 0,
                retired: 0,
                cancelled: 0,
            },
        }
    }

    /// Forget a generation whose only sleeper has already left the queue.
    ///
    /// [`WaitQueue::retire_channel`] also scans for sleepers to drop; a caller
    /// that has just removed the one sleeper a generation carried (a
    /// kernel-owned park ending) needs only the live-set removal.
    pub fn release_channel(&mut self, channel: ChannelGeneration) {
        self.live_channels.remove(&channel);
    }

    /// Whether the kernel owns the wait. Dormant by default.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enable or disable kernel-owned waiting.
    ///
    /// Disabling does not silently discard sleepers: a caller that turns the
    /// queue off while tasks are parked would be dropping wakeups on the
    /// floor, which is the exact failure this module exists to prevent.
    /// [`WaitQueue::len`] is the caller's obligation to check.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn stats(&self) -> WaitQueueStats {
        self.stats
    }

    pub fn len(&self) -> usize {
        self.sleepers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sleepers.is_empty()
    }

    /// Mint a fresh execution generation for a newly registered channel.
    pub fn open_channel(&mut self) -> ChannelGeneration {
        let generation = ChannelGeneration(self.next_generation);
        self.next_generation = self
            .next_generation
            .checked_add(1)
            .expect("channel generation counter exhausted");
        self.live_channels.insert(generation);
        generation
    }

    pub fn is_channel_live(&self, channel: ChannelGeneration) -> bool {
        self.live_channels.contains(&channel)
    }

    /// Park a task.
    ///
    /// Fails with `ESRCH` if the channel generation is not live: a parked
    /// wait on a retired generation could only ever complete a request that
    /// no longer exists.
    pub fn park(&mut self, request: ParkRequest) -> Result<WaiterId, Errno> {
        if !self.live_channels.contains(&request.channel) {
            return Err(Errno::ESRCH);
        }
        if self.next_waiter > i64::MAX as u64 {
            return Err(Errno::EOVERFLOW);
        }
        let id = WaiterId(self.next_waiter);
        self.next_waiter += 1;

        if let Some(deadline) = request.deadline {
            self.deadlines.push(Reverse((deadline, id)));
        }
        self.sleepers.insert(
            id,
            Sleeper {
                id,
                pid: request.pid,
                tid: request.tid,
                channel: request.channel,
                kind: request.kind,
                sources: request.sources,
                deadline: request.deadline,
                target: request.target,
            },
        );
        self.stats.parked += 1;
        Ok(id)
    }

    /// The earliest deadline in the machine, or `None` if nothing is timed.
    ///
    /// This is what replaces N per-waiter host timers with one. Stale heap
    /// entries are discarded here so the answer is always a real deadline.
    pub fn next_deadline_ns(&mut self) -> Option<MonotonicNs> {
        loop {
            let Reverse((deadline, id)) = *self.deadlines.peek()?;
            match self.sleepers.get(&id) {
                Some(sleeper) if sleeper.deadline == Some(deadline) => return Some(deadline),
                _ => {
                    self.deadlines.pop();
                }
            }
        }
    }

    /// Wake every sleeper registered for `source`.
    ///
    /// `pid_filter` reproduces the host's optional pid narrowing: accepted
    /// TCP pipes omit it because fork children can inherit the same
    /// connection, while unshareable ownership passes it.
    ///
    /// A waiter that swapped its signal mask (`ppoll`, `pselect6`) wakes like
    /// any other: POSIX requires the swap and the wait to be atomic, not that
    /// a signal generated after readiness win over it, so no waiter is held
    /// back.
    ///
    /// # Why this cannot livelock
    ///
    /// The host equivalent iterates a `Map` while the retry it triggers can
    /// re-insert into that same `Map`; because JS `Map` iterators are not
    /// snapshots, a re-inserted entry appears at the tail and is yielded
    /// again, which livelocked wakeup/poll/poll-register inside one tick.
    /// Here the matching set is computed and removed before anything is
    /// returned, so a re-park during the caller's loop mints a new
    /// [`WaiterId`] that this call cannot observe. The fix is structural, not
    /// a snapshot-and-skip convention each call site must remember.
    pub fn wake(
        &mut self,
        source: WakeSource,
        pid_filter: Option<u32>,
    ) -> Vec<Wakeup> {
        let mut selected: Vec<WaiterId> = Vec::new();
        for (id, sleeper) in self.sleepers.iter() {
            if let Some(pid) = pid_filter {
                if sleeper.pid != pid {
                    continue;
                }
            }
            if !sleeper.matches(source) {
                continue;
            }
            selected.push(*id);
        }

        let broad = source.is_broad();
        let mut woken = Vec::with_capacity(selected.len());
        for id in selected {
            if let Some(sleeper) = self.sleepers.remove(&id) {
                if broad {
                    self.stats.broad_wakes += 1;
                } else {
                    self.stats.woken_by_source += 1;
                }
                woken.push(into_wakeup(sleeper, WakeReason::Source(source)));
            }
        }
        woken
    }

    /// Wake at most `max` sleepers registered for `source` that `accept`
    /// admits, oldest first.
    ///
    /// This is `FUTEX_WAKE`'s shape: a bounded, ordered wake, where the
    /// caller may narrow the match beyond the source (a futex bitset). Like
    /// [`WaitQueue::wake`], the woken set is removed before it is returned,
    /// so a re-park during the caller's loop cannot be observed.
    pub fn wake_limited(
        &mut self,
        source: WakeSource,
        max: usize,
        mut accept: impl FnMut(&Sleeper) -> bool,
    ) -> Vec<Wakeup> {
        let selected: Vec<WaiterId> = self
            .sleepers
            .iter()
            .filter(|(_, s)| s.matches(source) && accept(s))
            .map(|(id, _)| *id)
            .take(max)
            .collect();
        let broad = source.is_broad();
        let mut woken = Vec::with_capacity(selected.len());
        for id in selected {
            if let Some(sleeper) = self.sleepers.remove(&id) {
                if broad {
                    self.stats.broad_wakes += 1;
                } else {
                    self.stats.woken_by_source += 1;
                }
                woken.push(into_wakeup(sleeper, WakeReason::Source(source)));
            }
        }
        woken
    }

    /// Move at most `max` sleepers waiting on `from` so that they wait on
    /// `to` instead, oldest first. Returns how many moved.
    ///
    /// This is `FUTEX_REQUEUE`: the sleepers stay asleep, keep their identity
    /// and deadline, and change only what can wake them.
    pub fn retarget(&mut self, from: WakeSource, to: WakeSource, max: usize) -> usize {
        let mut moved = 0;
        for sleeper in self.sleepers.values_mut() {
            if moved == max {
                break;
            }
            let mut hit = false;
            for s in sleeper.sources.iter_mut() {
                if *s == from {
                    *s = to;
                    hit = true;
                }
            }
            if hit {
                moved += 1;
            }
        }
        moved
    }

    /// Transfer a condition park to its mutex without publishing a channel
    /// result. The original deadline no longer applies during reacquisition.
    pub(crate) fn retarget_psync(&mut self, id: WaiterId, token: u64) {
        let sleeper = self.sleepers.get_mut(&id).expect("live condition park");
        debug_assert!(matches!(sleeper.sources.as_slice(), [WakeSource::PSync { .. }]));
        sleeper.sources[0] = WakeSource::PSync { token };
        sleeper.deadline = None;
    }

    /// Take one sleeper off the queue with an explicit reason, without
    /// touching the counters' source/deadline buckets.
    ///
    /// A kernel-owned park ends this way when a signal interrupts it
    /// ([`WakeReason::Interrupted`]) or when its task vanished
    /// ([`WakeReason::Retired`]); both are decided by a caller that has
    /// already looked at the sleeper.
    pub fn remove_with_reason(&mut self, id: WaiterId, reason: WakeReason) -> Option<Wakeup> {
        let sleeper = self.sleepers.remove(&id)?;
        match reason {
            WakeReason::Retired => self.stats.retired += 1,
            _ => self.stats.cancelled += 1,
        }
        Some(into_wakeup(sleeper, reason))
    }

    /// Wake every sleeper whose deadline has passed.
    ///
    /// Returned in deadline order, earliest first, so a caller that publishes
    /// completions in order produces the ordering a single-threaded machine
    /// would have produced anyway.
    pub fn expire(&mut self, now_ns: MonotonicNs) -> Vec<Wakeup> {
        let mut expired = Vec::new();
        loop {
            let Some(&Reverse((deadline, id))) = self.deadlines.peek() else {
                break;
            };
            if deadline > now_ns {
                break;
            }
            self.deadlines.pop();
            let stale = match self.sleepers.get(&id) {
                Some(sleeper) => sleeper.deadline != Some(deadline),
                None => true,
            };
            if stale {
                continue;
            }
            let sleeper = self
                .sleepers
                .remove(&id)
                .expect("sleeper present in the check immediately above");
            self.stats.woken_by_deadline += 1;
            if !sleeper.sources.is_empty() {
                self.stats.deadline_expiries_with_sources += 1;
            }
            expired.push(into_wakeup(sleeper, WakeReason::Deadline));
        }
        expired
    }

    /// Cancel one sleeper by identity -- thread cancel, or a caught signal.
    pub fn cancel(&mut self, id: WaiterId) -> Option<Wakeup> {
        let sleeper = self.sleepers.remove(&id)?;
        self.stats.cancelled += 1;
        Some(into_wakeup(sleeper, WakeReason::Interrupted))
    }

    /// Cancel every sleeper belonging to one task.
    ///
    /// This is the whole of what `handleThreadCancel` needs from the
    /// scheduler: one call instead of a pre-enqueue race guard plus a walk of
    /// every container.
    pub fn cancel_task(&mut self, pid: u32, tid: u32) -> Vec<Wakeup> {
        let ids: Vec<WaiterId> = self
            .sleepers
            .iter()
            .filter(|(_, s)| s.pid == pid && s.tid == tid)
            .map(|(id, _)| *id)
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(sleeper) = self.sleepers.remove(&id) {
                self.stats.cancelled += 1;
                out.push(into_wakeup(sleeper, WakeReason::Interrupted));
            }
        }
        out
    }

    /// Retire an execution generation: exec, exit, or channel teardown.
    ///
    /// Invariant 2. After this, no wake can reach a sleeper that belonged to
    /// the old generation, and a fresh [`WaitQueue::open_channel`] for the
    /// same pid and mailbox offset produces an identity that matches nothing
    /// left behind.
    pub fn retire_channel(&mut self, channel: ChannelGeneration) -> Vec<Wakeup> {
        self.live_channels.remove(&channel);
        let ids: Vec<WaiterId> = self
            .sleepers
            .iter()
            .filter(|(_, s)| s.channel == channel)
            .map(|(id, _)| *id)
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(sleeper) = self.sleepers.remove(&id) {
                self.stats.retired += 1;
                out.push(into_wakeup(sleeper, WakeReason::Retired));
            }
        }
        out
    }

    /// Retire every generation belonging to a process.
    pub fn retire_process(&mut self, pid: u32) -> Vec<Wakeup> {
        let channels: Vec<ChannelGeneration> = self
            .sleepers
            .values()
            .filter(|s| s.pid == pid)
            .map(|s| s.channel)
            .collect();
        let mut out = Vec::new();
        for channel in channels {
            out.extend(self.retire_channel(channel));
        }
        out
    }

    /// Every sleeper currently parked, in insertion order. Diagnostics only.
    pub fn iter(&self) -> impl Iterator<Item = &Sleeper> {
        self.sleepers.values()
    }

    /// Look one sleeper up without disturbing it.
    pub fn get(&self, id: WaiterId) -> Option<&Sleeper> {
        self.sleepers.get(&id)
    }

    /// The sleeper parked on `channel`, if any.
    ///
    /// One execution generation carries at most one wait: the generation is
    /// minted when a blocking call parks and retired when it completes, so a
    /// second park on a live generation would mean the same call blocked
    /// twice without finishing.
    ///
    /// # Cost
    ///
    /// A linear walk, and [`WaitQueue::remaining_ns`] runs it on every retry
    /// of every blocked call. That is deliberate while the map holds only
    /// *deadline-armed* waits -- one per process currently blocked with a
    /// finite timeout, so tens on a busy machine, where a secondary index
    /// would buy nothing measurable and would add a fifth invariant for every
    /// removal path to maintain. When the parks move into this queue the map
    /// will also hold untimed waits and the population changes character; add
    /// a `ChannelGeneration -> WaiterId` index then, behind a single private
    /// removal helper so the index cannot drift from `sleepers`.
    pub fn sleeper_for_channel(&self, channel: ChannelGeneration) -> Option<&Sleeper> {
        self.sleepers.values().find(|s| s.channel == channel)
    }

    /// Nanoseconds left before `channel`'s deadline, saturating at zero.
    ///
    /// `Ok(None)` means the sleeper has no deadline and waits forever.
    /// `Err(ESRCH)` means there is no sleeper -- deliberately an error rather
    /// than "no deadline", because a caller that lost its handle must not
    /// silently inherit an infinite timeout.
    pub fn remaining_ns(
        &self,
        channel: ChannelGeneration,
        now_ns: MonotonicNs,
    ) -> Result<Option<MonotonicNs>, Errno> {
        let sleeper = self.sleeper_for_channel(channel).ok_or(Errno::ESRCH)?;
        Ok(sleeper.deadline.map(|d| d.saturating_sub(now_ns).max(0)))
    }
}

fn into_wakeup(sleeper: Sleeper, reason: WakeReason) -> Wakeup {
    Wakeup {
        id: sleeper.id,
        pid: sleeper.pid,
        tid: sleeper.tid,
        channel: sleeper.channel,
        kind: sleeper.kind,
        reason,
        target: sleeper.target,
    }
}

/// The one [`WaitQueue`] a running kernel owns.
///
/// # Why a global
///
/// The wait queue is machine state, not process state: a deadline armed by
/// one process must be visible to the single timer the host arms for the
/// whole machine. It follows the same shape as `tmpfs`'s and
/// `descriptor_backing`'s stores -- a spinlock around an `UnsafeCell`,
/// justified by Kandelo entering one kernel instance at a time.
///
/// # What this module deliberately does not do
///
/// It never reads a clock. Every entry point that needs "now" takes it as
/// `now_ns`, so the clock source stays the caller's explicit choice and the
/// queue stays testable without one. The kernel exports read
/// `CLOCK_MONOTONIC` through `host_clock_gettime` and pass it in.
pub mod global {
    use core::cell::UnsafeCell;
    use core::hint::spin_loop;
    use core::sync::atomic::{AtomicBool, Ordering};

    use alloc::vec::Vec;
    use wasm_posix_shared::Errno;

    use super::{
        ChannelGeneration, MonotonicNs, ParkRequest, WaitKind, WaitQueue, WaitQueueStats, Wakeup,
    };

    struct WaitQueueGlobal {
        locked: AtomicBool,
        state: UnsafeCell<Option<WaitQueue>>,
    }

    // SAFETY: identical invariant to `tmpfs`'s TmpfsGlobal -- `locked` is the
    // sole gate, and no reference escapes the closure.
    unsafe impl Sync for WaitQueueGlobal {}

    struct UnlockOnDrop<'a>(&'a AtomicBool);

    impl Drop for UnlockOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    impl WaitQueueGlobal {
        const fn new() -> Self {
            Self {
                locked: AtomicBool::new(false),
                state: UnsafeCell::new(None),
            }
        }

        fn with<R>(&'static self, f: impl FnOnce(&mut WaitQueue) -> R) -> R {
            while self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                spin_loop();
            }
            let _unlock = UnlockOnDrop(&self.locked);
            // SAFETY: `locked` serializes every access and no reference
            // escapes `f`.
            let slot = unsafe { &mut *self.state.get() };
            f(slot.get_or_insert_with(WaitQueue::new))
        }
    }

    #[cfg(not(test))]
    static QUEUE: WaitQueueGlobal = WaitQueueGlobal::new();

    // Native unit tests run in parallel; give each thread its own queue so one
    // test cannot observe another's sleepers. The Wasm kernel is serialized
    // and uses the single static above.
    #[cfg(test)]
    std::thread_local! {
        static TEST_QUEUE: core::cell::RefCell<WaitQueue> =
            core::cell::RefCell::new(WaitQueue::new());
    }

    fn with<R>(f: impl FnOnce(&mut WaitQueue) -> R) -> R {
        #[cfg(test)]
        {
            return TEST_QUEUE.with(|q| f(&mut q.borrow_mut()));
        }
        #[cfg(not(test))]
        QUEUE.with(f)
    }

    /// Enable or disable kernel-owned waiting. Returns the previous state.
    ///
    /// Turning the queue off while tasks are parked would drop their wakeups,
    /// so this refuses to do it: `Err(EBUSY)` carries the sleeper count the
    /// caller has to resolve first.
    pub fn set_enabled(enabled: bool) -> Result<bool, Errno> {
        with(|q| {
            let previous = q.is_enabled();
            if !enabled && previous && !q.is_empty() {
                return Err(Errno::EBUSY);
            }
            q.set_enabled(enabled);
            Ok(previous)
        })
    }

    pub fn is_enabled() -> bool {
        with(|q| q.is_enabled())
    }

    /// Open a wait: mint an execution generation and park a deadline-only
    /// sleeper on it. Returns the generation, which is the caller's handle.
    ///
    /// `timeout_ns` of `None` parks with no deadline.
    ///
    /// Refused with `ENOSYS` while the gate is off. The gate is what the host
    /// turns on at boot to hand deadline authority over; a kernel that has
    /// not been told to own waits must say so rather than quietly accepting
    /// one and then never being asked about it again.
    pub fn open_deadline(
        pid: u32,
        tid: u32,
        kind: WaitKind,
        now_ns: MonotonicNs,
        timeout_ns: Option<MonotonicNs>,
    ) -> Result<ChannelGeneration, Errno> {
        with(|q| {
            if !q.is_enabled() {
                return Err(Errno::ENOSYS);
            }
            let channel = q.open_channel();
            let deadline = match timeout_ns {
                Some(ns) => Some(now_ns.checked_add(ns).ok_or(Errno::EOVERFLOW)?),
                None => None,
            };
            let result = q.park(ParkRequest {
                pid,
                tid,
                channel,
                kind,
                sources: Vec::new(),
                deadline,
                target: None,
            });
            match result {
                Ok(_) => Ok(channel),
                Err(error) => {
                    q.retire_channel(channel);
                    Err(error)
                }
            }
        })
    }

    /// Nanoseconds left on `channel`, saturating at zero. `Ok(None)` means no
    /// deadline; `Err(ESRCH)` means the handle names no live wait.
    pub fn remaining_ns(
        channel: ChannelGeneration,
        now_ns: MonotonicNs,
    ) -> Result<Option<MonotonicNs>, Errno> {
        with(|q| q.remaining_ns(channel, now_ns))
    }

    /// A retained epoll continuation may skip host replay only before its own
    /// exact deadline. Another task/kind, a retired handle, or no finite
    /// deadline is not evidence that this wait remains blocked.
    pub fn epoll_deadline_pending(
        channel: ChannelGeneration,
        pid: u32,
        tid: u32,
        now_ns: MonotonicNs,
    ) -> bool {
        with(|q| {
            q.sleeper_for_channel(channel).is_some_and(|s| {
                s.pid == pid
                    && s.tid == tid
                    && s.kind == WaitKind::EpollWait
                    && s.deadline.is_some_and(|deadline| now_ns < deadline)
            })
        })
    }

    /// Retire a wait once its call has completed. Returns whether the handle
    /// named a live generation.
    pub fn close(channel: ChannelGeneration) -> bool {
        with(|q| {
            let live = q.is_channel_live(channel);
            q.retire_channel(channel);
            live
        })
    }

    /// Retire every wait belonging to `pid` -- process exit or teardown.
    pub fn retire_process(pid: u32) -> Vec<Wakeup> {
        with(|q| q.retire_process(pid))
    }

    /// The earliest deadline in the machine. This is what lets one host timer
    /// replace the per-waiter timers spread across the host containers.
    pub fn next_deadline_ns() -> Option<MonotonicNs> {
        with(|q| q.next_deadline_ns())
    }

    pub fn stats() -> WaitQueueStats {
        with(|q| q.stats())
    }

    pub fn len() -> usize {
        with(|q| q.len())
    }

    /// Drop every sleeper and reset the gate. Whole-machine teardown only.
    pub fn reset() {
        with(|q| *q = WaitQueue::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: MonotonicNs = 1_000_000;

    fn queue_with_channel() -> (WaitQueue, ChannelGeneration) {
        let mut q = WaitQueue::new();
        let c = q.open_channel();
        (q, c)
    }

    fn park(
        q: &mut WaitQueue,
        channel: ChannelGeneration,
        pid: u32,
        kind: WaitKind,
        sources: Vec<WakeSource>,
        deadline: Option<MonotonicNs>,
    ) -> WaiterId {
        q.park(ParkRequest {
            pid,
            tid: pid,
            channel,
            kind,
            sources,
            deadline,
            target: None,
        })
        .expect("park")
    }

    #[test]
    fn starts_dormant() {
        let q = WaitQueue::new();
        assert!(
            !q.is_enabled(),
            "the queue must be wired to nothing by default"
        );
        assert!(q.is_empty());
    }

    #[test]
    fn a_pipe_wake_reaches_only_its_own_index() {
        let (mut q, c) = queue_with_channel();
        let a = park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(7)], None);
        let _b = park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(8)], None);

        let woken = q.wake(WakeSource::Pipe(7), None);
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].id, a);
        assert_eq!(woken[0].reason, WakeReason::Source(WakeSource::Pipe(7)));
        assert_eq!(q.len(), 1, "the unrelated waiter must stay asleep");
        assert_eq!(q.stats().woken_by_source, 1);
        assert_eq!(q.stats().broad_wakes, 0);
    }

    #[test]
    fn a_waiter_on_several_sources_wakes_on_any_of_them() {
        let (mut q, c) = queue_with_channel();
        let id = park(
            &mut q,
            c,
            1,
            WaitKind::Poll,
            alloc::vec![WakeSource::Pipe(3), WakeSource::Accept(9)],
            None,
        );
        let woken = q.wake(WakeSource::Accept(9), None);
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].id, id);
    }

    #[test]
    fn pid_filter_narrows_a_wake() {
        let (mut q, c) = queue_with_channel();
        let mine = park(&mut q, c, 4, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);
        let _theirs = park(&mut q, c, 5, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);

        let woken = q.wake(WakeSource::Pipe(1), Some(4));
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].id, mine);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn broad_sources_are_counted_separately() {
        let (mut q, c) = queue_with_channel();
        park(
            &mut q,
            c,
            1,
            WaitKind::AdvisoryLock,
            alloc::vec![WakeSource::AdvisoryLock],
            None,
        );
        let woken = q.wake(WakeSource::AdvisoryLock, None);
        assert_eq!(woken.len(), 1);
        assert_eq!(
            q.stats().broad_wakes,
            1,
            "an untargeted wake must be visible in the counters"
        );
        assert_eq!(q.stats().woken_by_source, 0);
    }

    #[test]
    fn deadlines_expire_in_order_and_only_when_due() {
        let (mut q, c) = queue_with_channel();
        let late = park(&mut q, c, 1, WaitKind::Sleep, Vec::new(), Some(30 * MS));
        let early = park(&mut q, c, 2, WaitKind::Sleep, Vec::new(), Some(10 * MS));
        let never = park(&mut q, c, 3, WaitKind::Sleep, Vec::new(), None);

        assert_eq!(q.expire(5 * MS).len(), 0, "nothing is due yet");

        let due = q.expire(30 * MS);
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].id, early, "earliest deadline must come out first");
        assert_eq!(due[1].id, late);
        assert!(due.iter().all(|w| w.reason == WakeReason::Deadline));

        assert_eq!(q.len(), 1);
        assert!(q.get(never).is_some(), "an untimed waiter never expires");
        assert_eq!(q.stats().woken_by_deadline, 2);
        assert_eq!(
            q.stats().deadline_expiries_with_sources,
            0,
            "a pure sleep has no readiness source, so it is not a fallback expiry"
        );
    }

    #[test]
    fn a_timeout_on_a_waiter_that_had_a_source_is_counted_as_a_fallback() {
        let (mut q, c) = queue_with_channel();
        park(
            &mut q,
            c,
            1,
            WaitKind::Transfer {
                operation: BlockingRetryOperation::Read,
            },
            alloc::vec![WakeSource::Pipe(1)],
            Some(10 * MS),
        );
        assert_eq!(q.expire(11 * MS).len(), 1);
        assert_eq!(
            q.stats().deadline_expiries_with_sources,
            1,
            "a readiness waiter that timed out is indistinguishable from a lost \
             wakeup and must be counted"
        );
    }

    #[test]
    fn next_deadline_reports_the_earliest_live_deadline() {
        let (mut q, c) = queue_with_channel();
        park(&mut q, c, 1, WaitKind::Sleep, Vec::new(), Some(50 * MS));
        let early = park(
            &mut q,
            c,
            2,
            WaitKind::Poll,
            alloc::vec![WakeSource::Pipe(1)],
            Some(20 * MS),
        );

        assert_eq!(q.next_deadline_ns(), Some(20 * MS));

        // Waking the early waiter by readiness leaves a stale heap entry.
        let woken = q.wake(WakeSource::Pipe(1), None);
        assert_eq!(woken[0].id, early);
        assert_eq!(
            q.next_deadline_ns(),
            Some(50 * MS),
            "a stale heap entry must not arm the host timer early"
        );
    }

    #[test]
    fn next_deadline_is_none_when_nothing_is_timed() {
        let (mut q, c) = queue_with_channel();
        park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);
        assert_eq!(q.next_deadline_ns(), None);
    }

    #[test]
    fn a_retired_generation_matches_nothing() {
        let (mut q, c) = queue_with_channel();
        park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);

        let dropped = q.retire_channel(c);
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].reason, WakeReason::Retired);
        assert!(q.is_empty());

        let woken = q.wake(WakeSource::Pipe(1), None);
        assert!(woken.is_empty());
    }

    #[test]
    fn exec_reuse_of_pid_and_offset_cannot_complete_the_old_request() {
        // The invariant the host encodes as ChannelInfo object identity: exec
        // may reuse both pid and mailbox offset, so the same pid parking again
        // must be a different identity.
        let (mut q, before) = queue_with_channel();
        park(&mut q, before, 42, WaitKind::Poll, alloc::vec![WakeSource::Pipe(5)], None);

        q.retire_channel(before);
        let after = q.open_channel();
        assert_ne!(before, after, "a generation must never be reused");

        let fresh = park(&mut q, after, 42, WaitKind::Poll, alloc::vec![WakeSource::Pipe(5)], None);
        let woken = q.wake(WakeSource::Pipe(5), Some(42));
        assert_eq!(woken.len(), 1);
        assert_eq!(
            woken[0].id, fresh,
            "only the post-exec generation may be completed"
        );
    }

    #[test]
    fn parking_on_a_retired_generation_fails_truthfully() {
        let (mut q, c) = queue_with_channel();
        q.retire_channel(c);
        let err = q
            .park(ParkRequest {
                pid: 1,
                tid: 1,
                channel: c,
                kind: WaitKind::Poll,
                sources: Vec::new(),
                deadline: None,
                target: None,
            })
            .unwrap_err();
        assert_eq!(err, Errno::ESRCH);
    }

    #[test]
    fn cancel_task_takes_every_wait_that_task_holds() {
        let (mut q, c) = queue_with_channel();
        let d = q.open_channel();
        q.park(ParkRequest {
            pid: 3,
            tid: 9,
            channel: c,
            kind: WaitKind::Poll,
            sources: alloc::vec![WakeSource::Pipe(1)],
            deadline: Some(MS),
            target: None,
        })
        .expect("park");
        q.park(ParkRequest {
            pid: 3,
            tid: 9,
            channel: d,
            kind: WaitKind::Futex,
            sources: alloc::vec![WakeSource::Futex {
                pid: 3,
                addr: 0x1000
            }],
            deadline: None,
            target: None,
        })
        .expect("park");
        let other = park(&mut q, c, 4, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);

        let cancelled = q.cancel_task(3, 9);
        assert_eq!(cancelled.len(), 2);
        assert!(cancelled.iter().all(|w| w.reason == WakeReason::Interrupted));
        assert_eq!(q.len(), 1);
        assert!(q.get(other).is_some());
        assert_eq!(q.stats().cancelled, 2);
    }

    #[test]
    fn a_repark_during_a_wake_is_not_re_yielded() {
        // The host's Map-iterator livelock, made structurally impossible: the
        // set is chosen and removed before any wakeup is returned, so a
        // re-park mints an id this call cannot see.
        let (mut q, c) = queue_with_channel();
        park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);

        let woken = q.wake(WakeSource::Pipe(1), None);
        assert_eq!(woken.len(), 1);

        // The caller re-executes, still gets EAGAIN, and re-parks.
        let again = park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);
        assert_ne!(again, woken[0].id);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn waking_is_fifo_across_waiters_on_one_source() {
        let (mut q, c) = queue_with_channel();
        let first = park(&mut q, c, 1, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);
        let second = park(&mut q, c, 2, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);
        let third = park(&mut q, c, 3, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);

        let woken = q.wake(WakeSource::Pipe(1), None);
        let ids: Vec<WaiterId> = woken.iter().map(|w| w.id).collect();
        assert_eq!(ids, alloc::vec![first, second, third]);
    }

    #[test]
    fn a_transfer_wait_carries_its_kind_back_to_the_waker() {
        // The pin lives on the sleeper, not behind an opaque host-held token.
        let (mut q, c) = queue_with_channel();
        park(
            &mut q,
            c,
            1,
            WaitKind::Transfer {
                operation: BlockingRetryOperation::Recv,
            },
            alloc::vec![WakeSource::Pipe(2)],
            None,
        );
        let woken = q.wake(WakeSource::Pipe(2), None);
        assert_eq!(
            woken[0].kind,
            WaitKind::Transfer {
                operation: BlockingRetryOperation::Recv
            }
        );
    }

    #[test]
    fn retire_process_drops_every_generation_that_process_holds() {
        let mut q = WaitQueue::new();
        let a = q.open_channel();
        let b = q.open_channel();
        let other = q.open_channel();
        park(&mut q, a, 7, WaitKind::Poll, alloc::vec![WakeSource::Pipe(1)], None);
        park(&mut q, b, 7, WaitKind::Sleep, Vec::new(), Some(MS));
        park(&mut q, other, 8, WaitKind::Sleep, Vec::new(), Some(MS));

        let dropped = q.retire_process(7);
        assert_eq!(dropped.len(), 2);
        assert_eq!(q.len(), 1);
        assert!(!q.is_channel_live(a));
        assert!(!q.is_channel_live(b));
        assert!(q.is_channel_live(other));
    }

    #[test]
    fn child_and_signal_sources_are_keyed_not_broadcast() {
        let (mut q, c) = queue_with_channel();
        let parent = park(
            &mut q,
            c,
            1,
            WaitKind::ChildWait { options: 0 },
            alloc::vec![WakeSource::ChildEvent { parent: 1 }],
            None,
        );
        let _unrelated = park(
            &mut q,
            c,
            2,
            WaitKind::ChildWait { options: 0 },
            alloc::vec![WakeSource::ChildEvent { parent: 2 }],
            None,
        );
        let woken = q.wake(WakeSource::ChildEvent { parent: 1 }, None);
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].id, parent);

        let sig = park(
            &mut q,
            c,
            3,
            WaitKind::SigTimedWait { mask: 1 << 10 },
            alloc::vec![WakeSource::Signal { pid: 3, tid: 3 }],
            None,
        );
        let woken = q.wake(WakeSource::Signal { pid: 3, tid: 3 }, None);
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].id, sig);
    }

    #[test]
    fn expiring_the_same_deadline_twice_yields_nothing_the_second_time() {
        let (mut q, c) = queue_with_channel();
        park(&mut q, c, 1, WaitKind::Sleep, Vec::new(), Some(MS));
        assert_eq!(q.expire(2 * MS).len(), 1);
        assert_eq!(q.expire(2 * MS).len(), 0);
        assert_eq!(q.next_deadline_ns(), None);
    }
}

#[cfg(test)]
mod global_tests {
    use super::global;
    use super::{ChannelGeneration, WaitKind};
    use wasm_posix_shared::Errno;

    const MS: i64 = 1_000_000;

    fn fresh() {
        global::reset();
        // The gate is the host's boot-time handover of deadline authority.
        global::set_enabled(true).unwrap();
    }

    #[test]
    fn deadline_is_measured_from_the_now_the_caller_supplies() {
        fresh();
        // A wall clock that steps backwards mid-wait used to extend every
        // pending timeout. The queue never reads a clock, so the only time it
        // can see is the monotonic one its caller passes in.
        let h = global::open_deadline(7, 7, WaitKind::Poll, 1_000 * MS, Some(100 * MS)).unwrap();
        assert_eq!(global::remaining_ns(h, 1_000 * MS).unwrap(), Some(100 * MS));
        assert_eq!(global::remaining_ns(h, 1_050 * MS).unwrap(), Some(50 * MS));
        assert_eq!(global::remaining_ns(h, 1_100 * MS).unwrap(), Some(0));
        // Past the deadline saturates at zero rather than going negative.
        assert_eq!(global::remaining_ns(h, 9_999 * MS).unwrap(), Some(0));
    }

    #[test]
    fn a_wait_with_no_timeout_reports_no_deadline_not_zero() {
        fresh();
        let h = global::open_deadline(1, 1, WaitKind::Select, 0, None).unwrap();
        assert_eq!(global::remaining_ns(h, 500 * MS).unwrap(), None);
        assert_eq!(global::next_deadline_ns(), None);
    }

    #[test]
    fn a_closed_handle_is_esrch_and_never_no_deadline() {
        fresh();
        // The distinction is load-bearing: a host that read a lost handle as
        // "no deadline" would turn a finite timeout into an infinite one and
        // hang the caller with no error anywhere.
        let h = global::open_deadline(3, 3, WaitKind::EpollWait, 0, Some(10 * MS)).unwrap();
        assert!(global::close(h));
        assert_eq!(global::remaining_ns(h, 0).unwrap_err(), Errno::ESRCH);
        assert!(!global::close(h));
    }

    #[test]
    fn epoll_retry_deadline_requires_exact_live_finite_task_wait() {
        fresh();
        let h = global::open_deadline(7, 8, WaitKind::EpollWait, 10, Some(100)).unwrap();
        assert!(global::epoll_deadline_pending(h, 7, 8, 109));
        assert!(!global::epoll_deadline_pending(h, 7, 8, 110));
        assert!(!global::epoll_deadline_pending(h, 7, 9, 50));
        assert!(!global::epoll_deadline_pending(h, 9, 8, 50));
        let poll = global::open_deadline(7, 8, WaitKind::Poll, 10, Some(100)).unwrap();
        assert!(!global::epoll_deadline_pending(poll, 7, 8, 50));
        let infinite = global::open_deadline(7, 8, WaitKind::EpollWait, 10, None).unwrap();
        assert!(!global::epoll_deadline_pending(infinite, 7, 8, 50));
        global::close(h);
        assert!(!global::epoll_deadline_pending(h, 7, 8, 50));
        let next = global::open_deadline(7, 8, WaitKind::EpollWait, 10, Some(100)).unwrap();
        assert_ne!(next, h);
        assert!(global::epoll_deadline_pending(next, 7, 8, 50));
    }

    #[test]
    fn a_handle_is_never_reused_across_waits() {
        fresh();
        // Invariant 1: exec reuses both pid and mailbox offset, so a handle
        // that could be reissued would let a timer armed before the exec
        // complete a request issued after it.
        let first = global::open_deadline(5, 5, WaitKind::Poll, 0, Some(MS)).unwrap();
        global::close(first);
        let second = global::open_deadline(5, 5, WaitKind::Poll, 0, Some(MS)).unwrap();
        assert_ne!(first, second);
        assert_eq!(global::remaining_ns(first, 0).unwrap_err(), Errno::ESRCH);
        assert_eq!(global::remaining_ns(second, 0).unwrap(), Some(MS));
    }

    #[test]
    fn next_deadline_is_the_earliest_across_the_machine() {
        fresh();
        let late = global::open_deadline(1, 1, WaitKind::Poll, 0, Some(90 * MS)).unwrap();
        let early = global::open_deadline(2, 2, WaitKind::Select, 0, Some(10 * MS)).unwrap();
        assert_eq!(global::next_deadline_ns(), Some(10 * MS));
        global::close(early);
        assert_eq!(global::next_deadline_ns(), Some(90 * MS));
        global::close(late);
        assert_eq!(global::next_deadline_ns(), None);
    }

    #[test]
    fn process_teardown_retires_every_wait_that_process_owns() {
        fresh();
        let mine = global::open_deadline(11, 1, WaitKind::Poll, 0, Some(MS)).unwrap();
        let also_mine = global::open_deadline(11, 2, WaitKind::Select, 0, Some(MS)).unwrap();
        let theirs = global::open_deadline(12, 1, WaitKind::Poll, 0, Some(MS)).unwrap();
        assert_eq!(global::retire_process(11).len(), 2);
        assert_eq!(global::remaining_ns(mine, 0).unwrap_err(), Errno::ESRCH);
        assert_eq!(global::remaining_ns(also_mine, 0).unwrap_err(), Errno::ESRCH);
        assert!(global::remaining_ns(theirs, 0).is_ok());
    }

    #[test]
    fn an_unenabled_kernel_refuses_to_own_a_deadline() {
        global::reset();
        // A dormant gate must not quietly accept a wait it will never be
        // asked about again. The host turns the gate on at boot; a kernel
        // that has not been told to own waits says so.
        assert_eq!(
            global::open_deadline(1, 1, WaitKind::Poll, 0, Some(MS)).unwrap_err(),
            Errno::ENOSYS,
        );
    }

    #[test]
    fn disabling_the_gate_with_tasks_parked_is_refused() {
        fresh();
        // Turning the queue off under live sleepers would drop their
        // deadlines on the floor -- the silent hang this module exists to
        // prevent. It must fail loudly instead.
        let h = global::open_deadline(1, 1, WaitKind::Sleep, 0, Some(MS)).unwrap();
        assert_eq!(global::set_enabled(false).unwrap_err(), Errno::EBUSY);
        assert!(global::is_enabled());
        global::close(h);
        assert!(global::set_enabled(false).unwrap());
    }

    #[test]
    fn an_unopened_handle_is_esrch() {
        fresh();
        let bogus = ChannelGeneration(9_999);
        assert_eq!(global::remaining_ns(bogus, 0).unwrap_err(), Errno::ESRCH);
    }

    #[test]
    fn stats_count_what_the_queue_did() {
        fresh();
        let before = global::stats();
        let h = global::open_deadline(4, 4, WaitKind::Poll, 0, Some(MS)).unwrap();
        assert_eq!(global::stats().parked, before.parked + 1);
        global::close(h);
        assert_eq!(global::stats().retired, before.retired + 1);
    }
}
