//! The kernel GPU device behind `kandelo.kgpu.v2`.
//!
//! Ownership: the process table owns the one `KgpuDevice`. The kernel owns
//! GPU contexts, assigns submission sequence numbers, translates and pins the
//! guest ranges a submission names, queues encoded records for the host GPU
//! adapter to drain, consumes the adapter's completion records, and parks and
//! wakes guest threads waiting on a sequence number. The host only transports
//! records and runs the executor; every decision a guest can observe -- which
//! frames the device may touch and until when, what a wait returns and when
//! -- is made here, once, for every host.
//!
//! WHY the kernel and not the host: a submission names guest virtual ranges,
//! and only the memory-group storage owner knows which backing frames those
//! name and when the frames may be reused. Translation and pinning happen in
//! one synchronous kernel entry (`MemoryGroups::device_translate_and_pin`),
//! and only a `Retired` completion releases the pins, so the executor never
//! reads or writes a frame the guest has since given back.
//!
//! The kernel validates only a stream's header (magic and version), never its
//! records: the executor reads the stream once into its own memory and
//! treats it as hostile there.
//!
//! Grouped programs only: the executor reaches guest memory through the
//! group's shared backing, which a process outside a memory group does not
//! have, so every op from such a process fails with `EOPNOTSUPP`.
//!
//! # Fences (ruling G8)
//!
//! `KGPU2_OP_FENCE_EXPORT` turns a point of a context's work into a kernel
//! fence (`fence::Source::Kgpu`) in a `sync_file`, so a GPU completion can
//! cross into every explicit-synchronization interface: `poll`, merges,
//! sync objects, dma-buf implicit fences, KMS in-fences. Each kgpu context
//! has its own fence context, and a fence's seqno is its submission's.
//!
//! A kgpu fence is pending until its submission retires, which the executor
//! reports only once the GPU has completed it (protocol 2). D-17's
//! created-signaled rule for host GL fences does not apply. The device
//! keeps the exported fences that are still pending (`fences`) and signals
//! them from the completions: `retire` with 0, a loss or reset with `-EIO`.
//!
//! Only the executor is satisfied by ring order: a display record or later
//! submission queued behind a fence's submission in the one outbox runs
//! after it, so it never waits (`Fence::ring_ordered_for_kgpu`). Every
//! other consumer waits for retirement.
//!
//! A submission whose BOs carry pending fences of another source must wait
//! for them before it commits (`submit`). It parks rather than queueing because a committed submission
//! takes its place in the device's single FIFO outbox, and holding one back
//! there would stall every context and display record behind it. Why the
//! park cannot deadlock (review M6): the only pending fences of another
//! source are KMS out-fences. Sync objects attach only signaled stubs, and
//! no other GL exists since the Rust GPU switch removed the old stack. An
//! out-fence completes at a vblank, from the GPU worker or, while the
//! device is down, from the timer clock (G6, slice 5 Task 8a); neither
//! depends on any guest thread or on the device being up.
//!
//! # BOs (ruling G9)
//!
//! On a kgpu display machine (`display_attached`) a GPU BO is device
//! storage the executor holds. The device keeps the live ones (`bos`), so
//! a replacement executor is given each again (`restart_replay`); queues
//! `BoCreate` and `BoDestroy` as the DRM ioctls and the BO registry note
//! them; resolves a submission's BO entries; and holds each listed BO
//! until the submission retires, so its `BoDestroy` follows its last use
//! in the ring (review focus 5).
//!
//! # Display (slice 5 Task 8a)
//!
//! On a kgpu display machine the KMS commit engine's effects are display
//! records (`DisplayOp`) in this device's outbox, never the `host_kms_*`
//! imports. The engine notes each (`note_display`) with the next display
//! sequence, from 1, and the device queues it at its next entry, after
//! every submission already committed, so a flip never overtakes the
//! rendering it shows (G8). A record holds the kgpu BO it names until a
//! later record replacing it on its plane has been applied (review focus
//! 5): the GPU worker's `Vblank` completion reports the highest record it
//! applied, which releases those holds and latches the pending commit
//! (`dri::retire_kgpu_vblank`). While the device is down (a reset whose
//! replay has not run) nothing is queued and the host's timer vblanks
//! complete commits; the replay gives the new executor the live BOs and
//! then the current scanout, color stage and cursor (G6).

extern crate alloc;

mod context;
mod queue;
mod wait;

pub use queue::OUTBOX_CAPACITY;
pub use wait::{KgpuPark, is_kgpu_source};

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::mem::offset_of;

use kgpu_stream::{KGPU_STREAM_MAGIC, KGPU_STREAM_MIN_VERSION, KGPU_STREAM_VERSION, STREAM_HEADER_SIZE};
use wasm_posix_shared::Errno;
use wasm_posix_shared::kgpu::{
    self as abi, BufferSpec, Completion, CompletionKind, KgpuBufferV2, KgpuContextCreate,
    KgpuContextDestroy, KgpuSubmit, KgpuWait, SubmissionHeader, SubmissionKind,
};
use wasm_posix_shared::memory_group::ReceiptRecord;

use crate::dri::fence::{Fence, Source as FenceSource};
use crate::dri::{BoId, BoTier};
use crate::io_owner::IoArc;
use crate::memory_group::object::SharedPages;
use crate::process::Process;
use crate::memory_group::MemoryGroups;
use crate::memory_group::storage::{DevicePinId, DeviceRange};
use crate::process::HostIO;
use crate::process_table::ProcessTable;
use crate::syscalls::ParkOutcome;
use crate::wait_park::Resume;
use crate::wait_queue::{WaitKind, WakeSource};

use context::Contexts;
use queue::{DisplayTag, Outbox, Record};

/// The one device's identity in wake sources.
const DEVICE: u32 = 0;

/// At most this many device resets in `RESTART_WINDOW_NS` restart the
/// device (ruling G6); past it the device stays down until the embedder
/// restarts it, so a crash-looping renderer cannot churn.
pub const RESTART_LIMIT: usize = 3;
/// The trailing window of host monotonic time `RESTART_LIMIT` counts in.
pub const RESTART_WINDOW_NS: u64 = 60_000_000_000;
/// How long after a reset the host starts the new GPU worker.
pub const RESTART_DELAY_MS: i32 = 100;
/// How long after a reset its restart may take to serve (slice 7 Task 3,
/// ruling T1): a replacement executor that has not reported ready by then
/// declares the device down, and every context create still waiting for
/// it answers `ENODEV`. A context create waits for a restart (`create`),
/// so without a bound a restart the host never completes (a GPU worker
/// whose init never finishes) would park every creator forever. The bound
/// is the hang watchdog's, `GPU_HANG_TIMEOUT_NS`: the time a submission
/// may take to make progress is also ample for a new GPU worker to start
/// (it starts in well under a second when it starts at all), and the reset
/// spec's 10 s recovery bar fits inside it with the 100 ms delay.
pub const RESTART_SERVE_TIMEOUT_NS: u64 = GPU_HANG_TIMEOUT_NS;
/// The watchdog's answer when a restart has not served within
/// `RESTART_SERVE_TIMEOUT_NS` (`KgpuDevice::watchdog`): the kernel has
/// declared the device down, and the host stops the restart it started.
pub const RESTART_TIMED_OUT: i64 = -2;
/// A reset's answer when no memory group has the GPU: there is no backing
/// for a GPU worker to address, so no restart is scheduled and none is
/// counted against `RESTART_LIMIT`. The restart begins when a group with
/// the GPU attribute gets its backing (`KgpuDevice::follow_backing`), and
/// the host starts the worker then.
pub const RESTART_AWAITS_BACKING: i32 = -3;

/// The GPU hang watchdog's timeout (ruling F17): the device is hung when
/// its oldest forwarded submission has made no progress for this long, and
/// it is reset through the ordinary path. Linux's DRM scheduler does the
/// same: a job that does not complete within its timeout triggers a GPU
/// reset (amdgpu's `lockup_timeout` is 10 s for graphics rings), and the
/// timer restarts whenever a job completes, so a slow but progressing ring
/// never trips it. Measured from the later of the submission's forwarding
/// and the device's last retirement, for the same reason.
pub const GPU_HANG_TIMEOUT_NS: u64 = 10_000_000_000;

/// How late past the time the watchdog asked to be called again a call
/// may come and still judge the GPU (Task 6 review I1). Later than that,
/// the host itself was stalled (system sleep, a frozen tab, a debugger, a
/// long kernel entry): the GPU worker may have completed work whose
/// completions the kernel has not been handed yet, so the time says
/// nothing about the GPU, and the timeout restarts instead.
pub const WATCHDOG_STALL_SLACK_NS: u64 = 2_000_000_000;

/// A submission the executor has not retired: its frames stay pinned,
/// and the BOs it lists stay alive (review focus 5).
struct InFlight {
    context: u32,
    /// The memory group whose storage issued `pin`.
    group: u32,
    pin: DevicePinId,
    /// A kernel reference to each kgpu BO the submission lists, so a
    /// `GEM_CLOSE` or exit while it runs cannot end the BO: its
    /// `BoDestroy` follows the retirement.
    bos: Vec<BoId>,
    /// When the host drained the submission (host monotonic ns), or `None`
    /// while it is still queued: the hang watchdog's start.
    forwarded_ns: Option<u64>,
    /// The storage of each CPU BO the submission lists by extents. Holding
    /// it keeps those frames from being swept back into the pool; it is
    /// held, never read.
    #[allow(dead_code)]
    cpu: Vec<IoArc<SharedPages>>,
}

impl InFlight {
    /// Release everything the submission held.
    fn release(self, groups: &mut MemoryGroups) {
        groups.device_unpin(self.group, self.pin);
        if !self.bos.is_empty() {
            crate::dri::with_registry(|registry| {
                for bo in &self.bos {
                    registry.release_device_hold(*bo);
                }
            });
        }
    }
}

/// A live kgpu BO as the device knows it (ruling G9): what its executor
/// storage is, so a replacement executor can be given it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeviceBo {
    width: u32,
    height: u32,
    fourcc: u32,
}

/// Which part of the display a record sets: a later record of the same
/// plane replaces it (Task 8a).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayPlane {
    Primary,
    Cursor,
    Gamma,
    /// Not a plane: whether the GPU worker's vblank clock must run
    /// (`DisplayOp::Clock`), which a later record replaces the same way.
    Clock,
}

impl DisplayPlane {
    const COUNT: usize = 4;

    fn index(self) -> usize {
        match self {
            DisplayPlane::Primary => 0,
            DisplayPlane::Cursor => 1,
            DisplayPlane::Gamma => 2,
            DisplayPlane::Clock => 3,
        }
    }
}

/// The BO a display record shows: a kgpu BO, by name (the note took a
/// kernel reference on it), or a CPU BO, by the extents of its group
/// storage when the record is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplaySource {
    Kgpu(BoId),
    Cpu(BoId),
}

/// A display record noted by the commit engine, not yet queued.
#[derive(Clone, Copy, Debug)]
struct DisplayEvent {
    seq: u64,
    plane: DisplayPlane,
    op: abi::DisplayOp,
    source: Option<DisplaySource>,
}

/// What a queued display record keeps alive: its kgpu BO's kernel
/// reference, or its CPU BO's storage, until `until`, the record that
/// replaced it on its plane, has been applied (review focus 5).
struct DisplayHold {
    plane: DisplayPlane,
    /// The display sequence of the record that holds.
    seq: u64,
    bo: Option<BoId>,
    /// A drop guard: the CPU BO's storage stays mapped while it is held.
    _pages: Option<IoArc<SharedPages>>,
    until: Option<u64>,
}

impl DisplayHold {
    fn release(self) {
        if let Some(bo) = self.bo {
            crate::dri::with_registry(|registry| registry.release_device_hold(bo));
        }
    }
}

/// A change to the set of live kgpu BOs, noted where the device is not in
/// hand (the DRM ioctl and the BO registry) and applied at its next entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoEvent {
    Created { bo: BoId, bo_info: DeviceBo },
    Released(BoId),
}

pub struct KgpuDevice {
    renderer_available: bool,
    /// A reset's restart is scheduled (the kernel answered it a delay) and
    /// no replacement executor serves yet. A context create waits for it
    /// rather than failing (`create`).
    restarting: bool,
    /// While `restarting`: the host monotonic time the restart's
    /// `RESTART_SERVE_TIMEOUT_NS` counts from (the reset, or the call that
    /// found the host stalled), which the watchdog watches (ruling T1).
    restart_since_ns: u64,
    /// The backing the executor addresses: the storage resource of the
    /// group the GPU serves, as the ledger last named it
    /// (`follow_backing`). `None` while no group has the GPU.
    backing: Option<u64>,
    /// While `restarting`: no group has the GPU, so the restart cannot
    /// begin and its bound does not run.
    awaiting_backing: bool,
    /// The backing the executor addressed ended and the host has not yet
    /// reported that executor gone. The reset that reports it is the end of
    /// a handoff, not a fault: it is not counted against `RESTART_LIMIT`.
    backing_handoff: bool,
    contexts: Contexts,
    queue: Outbox,
    /// Every committed, unretired submission by sequence number, whether
    /// still queued or already drained.
    in_flight: BTreeMap<u64, InFlight>,
    next_seqno: u64,
    /// The host monotonic times of the last `RESTART_LIMIT` resets,
    /// oldest first: the restart policy's memory.
    resets: Vec<u64>,
    /// A reset has happened and the replacement executor has not yet
    /// been given the device state (`restart_replay`).
    replay_pending: bool,
    /// What the last `DisplayOp::Clock` queued told the executor (false
    /// for a new one): whether the kernel needs vblanks.
    clock_on: bool,
    /// Exported fences still pending, by (context, seqno): each signals
    /// when a completion decides its point (ruling G8). Only points above
    /// their context's `last_retired` are here.
    fences: BTreeMap<(u32, u64), Fence>,
    /// Every live kgpu BO (ruling G9), whose executor storage the device
    /// has asked for, or will at the restart replay.
    bos: BTreeMap<BoId, DeviceBo>,
    /// When a submission last retired (host monotonic ns): progress, which
    /// restarts the hang watchdog's timeout (ruling F17).
    last_progress_ns: u64,
    /// The watchdog has reported a hang; it reports nothing more until
    /// the device is reset.
    hung: bool,
    /// When the watchdog last asked the host to call it again
    /// (`watchdog`), while it watches: a call well past it is a host
    /// stall, not a hang.
    watch_due_ns: Option<u64>,
    /// The last host monotonic time read for a completion: the stamp of
    /// fences a completion signals when the clock cannot be read, so a
    /// failed read never stamps 0 (Task 5 review M8).
    last_clock_ns: i64,
    /// What the queued and applied display records keep alive (Task 8a).
    display_holds: Vec<DisplayHold>,
    /// The vblanks the last `complete` accepted, as (applied display
    /// sequence, age in microseconds), for the process table to retire.
    vblanks: Vec<(u64, u64)>,
}

impl Default for KgpuDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl KgpuDevice {
    pub const fn new() -> Self {
        Self {
            renderer_available: false,
            restarting: false,
            restart_since_ns: 0,
            backing: None,
            awaiting_backing: false,
            backing_handoff: false,
            contexts: Contexts::new(),
            queue: Outbox::new(),
            in_flight: BTreeMap::new(),
            next_seqno: 1,
            resets: Vec::new(),
            replay_pending: false,
            clock_on: false,
            fences: BTreeMap::new(),
            bos: BTreeMap::new(),
            last_progress_ns: 0,
            hung: false,
            watch_due_ns: None,
            last_clock_ns: 0,
            display_holds: Vec::new(),
            vblanks: Vec::new(),
        }
    }

    /// The time to stamp completions with: `reading`, or, if the clock
    /// could not be read, the last time that was, which is never later
    /// than the truth (fences are stamped when the kernel learned of the
    /// completion, Known gaps).
    fn completion_time(&mut self, reading: Result<i64, Errno>) -> i64 {
        if let Ok(now) = reading {
            self.last_clock_ns = self.last_clock_ns.max(now);
        }
        self.last_clock_ns
    }

    /// The GPU hang watchdog (ruling F17), at host monotonic time
    /// `now_ns`: -1 when no forwarded submission is pending (nothing to
    /// watch), 0 when the oldest one has made no progress for
    /// `GPU_HANG_TIMEOUT_NS` (reported once; the host then resets the
    /// device through the ordinary path, failing its GPU worker and calling
    /// `kernel_kgpu_reset`), else the ns until it would.
    ///
    /// A hang is declared only by a call that comes when the watchdog
    /// asked for it, within `WATCHDOG_STALL_SLACK_NS`. A later call (or a
    /// first one already past the timeout) means the host was stalled, so
    /// the timeout restarts from `now_ns` (Task 6 review I1). So a hang is
    /// found late, never early: the host pumps completions before it asks.
    ///
    /// While a restart is scheduled it watches the restart instead
    /// (`restart_watch`).
    pub fn watchdog(&mut self, now_ns: u64) -> i64 {
        if self.restarting {
            // No group has the GPU: there is no restart to bound yet.
            if self.awaiting_backing {
                self.watch_due_ns = None;
                return -1;
            }
            return self.restart_watch(now_ns);
        }
        if self.hung {
            return -1;
        }
        let Some(forwarded) = self.in_flight.values().find_map(|work| work.forwarded_ns) else {
            self.watch_due_ns = None;
            return -1;
        };
        let start = forwarded.max(self.last_progress_ns);
        let mut due = start.saturating_add(GPU_HANG_TIMEOUT_NS);
        if now_ns >= due {
            let asked = self.watch_due_ns.is_some_and(|asked| now_ns <= asked.saturating_add(WATCHDOG_STALL_SLACK_NS));
            if asked {
                self.hung = true;
                self.watch_due_ns = None;
                return 0;
            }
            self.last_progress_ns = now_ns;
            due = now_ns.saturating_add(GPU_HANG_TIMEOUT_NS);
        }
        self.watch_due_ns = Some(due);
        i64::try_from(due - now_ns).unwrap_or(i64::MAX)
    }

    /// The restart's bound (slice 7 Task 3, ruling T1), at host monotonic
    /// time `now_ns`: the ns until the restart must have served, or
    /// `RESTART_TIMED_OUT` once `RESTART_SERVE_TIMEOUT_NS` has passed since
    /// the reset with no replacement executor ready. The device is then
    /// down, as at the restart limit: the renderer stays unavailable, a
    /// waiting create re-executes and answers `ENODEV`, and the device
    /// stays down until the embedder restarts it. Reported once.
    ///
    /// As for a hang, only a call that comes when the watchdog asked for
    /// it, within `WATCHDOG_STALL_SLACK_NS`, may declare it: a later one
    /// means the host was stalled (a frozen or throttled tab cannot start
    /// a worker either), so the bound starts again from `now_ns`.
    fn restart_watch(&mut self, now_ns: u64) -> i64 {
        let mut due = self.restart_since_ns.saturating_add(RESTART_SERVE_TIMEOUT_NS);
        if now_ns >= due {
            let asked = self.watch_due_ns.is_some_and(|asked| now_ns <= asked.saturating_add(WATCHDOG_STALL_SLACK_NS));
            if asked {
                self.restarting = false;
                self.watch_due_ns = None;
                // Every create waiting for the restart re-executes and
                // meets the missing renderer.
                crate::wakeup::push_kgpu_outbox_changed();
                return RESTART_TIMED_OUT;
            }
            self.restart_since_ns = now_ns;
            due = now_ns.saturating_add(RESTART_SERVE_TIMEOUT_NS);
        }
        self.watch_due_ns = Some(due);
        i64::try_from(due - now_ns).unwrap_or(i64::MAX)
    }

    /// The oldest forwarded submission the watchdog is watching, as
    /// (context, seqno), for its diagnostic.
    fn oldest_forwarded(&self) -> Option<(u32, u64)> {
        self.in_flight
            .iter()
            .find(|(_, work)| work.forwarded_ns.is_some())
            .map(|(seqno, work)| (work.context, *seqno))
    }

    /// Whether the host can render. Without a renderer, context creation
    /// fails with `ENODEV` rather than appearing to succeed, except while a
    /// restart is scheduled, when it waits (`create`).
    ///
    /// The host sets it after starting a GPU worker; after a reset, that
    /// is the replacement executor, which first gets the device state
    /// (`restart_replay`).
    pub fn set_renderer_available(&mut self, available: bool) {
        self.renderer_available = available;
        if available {
            self.executor_ready();
        }
    }

    /// A GPU worker's executor is running, with or without a renderer (a
    /// display machine on a host with no WebGL 2 runs one for display,
    /// ruling G13): after a reset it first gets the device state
    /// (`restart_replay`).
    pub fn executor_ready(&mut self) {
        // An executor serves the current backing: no handoff is pending.
        self.backing_handoff = false;
        self.awaiting_backing = false;
        // The restart is over, with or without a renderer: a create the
        // host is retrying re-executes and meets the answer.
        if core::mem::replace(&mut self.restarting, false) {
            self.watch_due_ns = None;
            crate::wakeup::push_kgpu_outbox_changed();
        }
        if self.replay_pending {
            self.replay_pending = false;
            with_shared(|shared| shared.down = false);
            self.restart_replay();
        }
    }

    /// Queue what a replacement executor needs of the device state before
    /// any new work (ruling G6).
    ///
    /// - Contexts: nothing. Every context of the dead executor is lost and
    ///   detached (`reset`), and a guest that wants one again creates it,
    ///   learning of the reset through `GL_EXT_robustness`.
    /// - BOs: a `BoCreate` for every live kgpu BO, in id order. The new
    ///   executor's storage starts zeroed, as VRAM does after a Linux GPU
    ///   reset: the contents are lost, the buffer is not.
    ///
    /// Hook: Task 8a then queues the current display state.
    fn restart_replay(&mut self) {
        debug_assert!(
            self.contexts.ids().into_iter().all(|id| self.contexts.get(id).is_some_and(|c| c.detached)),
            "only contexts of the dead executor exist before the restart"
        );
        // BOs created or released while the device was down change the set
        // first, so the replay names exactly the live ones; display records
        // noted meanwhile are dropped, since the replay sends what is
        // current.
        self.drop_display_events();
        self.apply_bo_events();
        let live: Vec<(BoId, DeviceBo)> = self.bos.iter().map(|(bo, info)| (*bo, *info)).collect();
        for (bo, info) in live {
            // Cleanup-like: it has no caller to retry, so it may wait in
            // the backlog. Out of memory leaves the BO unknown to the
            // executor, and a submission naming it faults the device.
            let _ = self.queue_bo_create(bo, info);
        }
        // Then the current display state (Task 8a): the scanout (or dark),
        // the color stage and the cursor, after the BOs they name.
        if display_attached() {
            crate::dri::atomic::note_display_state();
            self.apply_display_events();
        }
    }

    /// Queue the display records noted since the last entry, in order;
    /// while the device is down, drop them (and their holds) instead.
    ///
    /// A record that cannot be queued for want of memory stays noted and
    /// is tried again at the next entry, with every record after it, so
    /// display order holds; its commit stays pending meanwhile. Nothing
    /// here allocates without a fallible reservation (Task 8a review M3).
    fn apply_display_events(&mut self) {
        self.queue_display_events();
        // Under the kernel lock, where every note is made: the dispatch
        // boundary's flag now says exactly whether a record is still noted
        // (one kept for want of memory is tried again at the next dispatch).
        store_display_noted_flag(display_noted());
    }

    fn queue_display_events(&mut self) {
        self.note_clock();
        let mut events = with_shared(|shared| core::mem::replace(&mut shared.display_events, [None; DisplayPlane::COUNT]));
        // One per plane; queue them in display order.
        events.sort_unstable_by_key(|event| event.map_or(u64::MAX, |e| e.seq));
        for (at, event) in events.iter().enumerate() {
            let Some(event) = *event else { break };
            if self.replay_pending {
                if let Some(DisplaySource::Kgpu(bo)) = event.source {
                    crate::dri::with_registry(|registry| registry.release_device_hold(bo));
                }
                continue;
            }
            if self.queue_display(event).is_err() {
                with_shared(|shared| {
                    for event in events[at..].iter().flatten() {
                        shared.display_events[event.plane.index()] = Some(*event);
                    }
                });
                return;
            }
        }
    }

    /// Tell the executor when the kernel starts or stops needing vblanks
    /// (Task 8a review M4): while the CRTC is lit, since Linux's vblank
    /// counter and `WAIT_VBLANK` run only then, or while a commit is
    /// pending, which only a vblank completes. The executor's clock runs
    /// while it is told so or a record waits to be applied, so a display
    /// machine whose CRTC is dark (a GL-only program) pays no executor
    /// call, doorbell or kernel entry per frame.
    fn note_clock(&mut self) {
        if self.replay_pending || !display_attached() {
            return;
        }
        let want = crate::dri::kms::crtc_active() || crate::dri::kms::flip_pending();
        if want != self.clock_on {
            self.clock_on = want;
            note_display(DisplayPlane::Clock, abi::DisplayOp::Clock { crtc: crate::dri::kms::CRTC_ID, on: want }, None);
        }
    }

    fn drop_display_events(&mut self) {
        let replay = core::mem::replace(&mut self.replay_pending, true);
        self.apply_display_events();
        self.replay_pending = replay;
    }

    /// Queue one display record. It has no caller to send back, so it may
    /// wait in the backlog, as cleanup records do. Nothing paces legacy
    /// commits (SETCRTC, SETGAMMA, `MODE_CURSOR` apply at once), so a
    /// record replaces every undrained record of its plane, which the
    /// executor would only have overwritten at its next vblank: at most
    /// one record per plane waits, however fast the master calls (Task 8a
    /// review M3). The replaced record's holds pass to this one. A CPU BO
    /// whose storage the GPU worker cannot reach (no group storage) is
    /// named by no buffer, and scans out black. Only a grouped process's
    /// dumb buffer it has not mapped yet gets here, whose zeros are black:
    /// an ordinary process's dumb buffer is refused at `MODE_CREATE_DUMB`
    /// and `mmap` (`refuse_ordinary_dumb`).
    ///
    /// `ENOMEM` leaves everything as it was, for `apply_display_events`
    /// to try again.
    fn queue_display(&mut self, event: DisplayEvent) -> Result<(), Errno> {
        let mut op = event.op;
        let mut extents: Vec<abi::Extent> = Vec::new();
        let mut hold = DisplayHold { plane: event.plane, seq: event.seq, bo: None, _pages: None, until: None };
        let mut spec: Option<(u32, BoId)> = None;
        match event.source {
            Some(DisplaySource::Kgpu(bo)) => {
                hold.bo = Some(bo);
                spec = Some((abi::KGPU_ACCESS_BO | abi::KGPU_ACCESS_READ, bo));
            }
            Some(DisplaySource::Cpu(bo)) => {
                let group = crate::dri::with_registry(|r| r.group_storage(bo).map(|s| s.group()));
                match group.map(|group| bo_entry(bo, abi::KGPU_ACCESS_READ, group)) {
                    Some(Ok(Entry::Cpu { extents: e, pages, .. })) => {
                        extents = e;
                        hold._pages = Some(pages);
                        spec = Some((abi::KGPU_ACCESS_READ, bo));
                    }
                    Some(Err(Errno::ENOMEM)) => return Err(Errno::ENOMEM),
                    _ => set_display_buffer(&mut op, abi::DISPLAY_BUFFER_NONE),
                }
            }
            None => {}
        }
        let mut payload = [0u8; abi::DISPLAY_OP_MAX_SIZE];
        let len = op.encode(&mut payload);
        let spec = spec.map(|(access, bo)| BufferSpec { access, bo, extents: &extents });
        let specs = spec.as_slice();
        let size = abi::SUBMISSION_HEADER_SIZE
            + specs.iter().map(|b| abi::BUFFER_HEADER_SIZE + b.extents.len() * abi::EXTENT_SIZE).sum::<usize>()
            + len.next_multiple_of(4);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| Errno::ENOMEM)?;
        bytes.resize(size, 0);
        let header = SubmissionHeader { kind: SubmissionKind::Display, context: 0, seqno: event.seq };
        let written = abi::encode_submission(&mut bytes, &header, &[], specs, &payload[..len])
            .expect("fatal kgpu fault: a display record the kernel built does not encode");
        bytes.truncate(written);
        self.queue.reserve()?;
        let keeps = hold.bo.is_some() || hold._pages.is_some();
        if keeps {
            self.display_holds.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        }
        // Nothing below allocates. Undrained records of this plane are
        // replaced: their own holds end now (the executor never saw them),
        // and the holds they were to end pass to this record.
        let plane = event.plane.index() as u8;
        let holds = &mut self.display_holds;
        self.queue.drop_displays(plane, |dropped| {
            let mut at = 0;
            while at < holds.len() {
                if holds[at].seq == dropped && holds[at].plane == event.plane {
                    holds.swap_remove(at).release();
                    continue;
                }
                if holds[at].until == Some(dropped) {
                    holds[at].until = Some(event.seq);
                }
                at += 1;
            }
        });
        // The holds this record replaces end once it has been applied.
        for held in self.display_holds.iter_mut().filter(|h| h.plane == event.plane && h.until.is_none()) {
            held.until = Some(event.seq);
        }
        if keeps {
            self.display_holds.push(hold);
        }
        self.queue.push(Record {
            bytes,
            context: 0,
            submit: None,
            display: Some(DisplayTag { seq: event.seq, plane }),
        });
        Ok(())
    }

    /// The executor has applied every display record through `applied`:
    /// release what the records it replaced held.
    fn release_display_holds(&mut self, applied: u64) {
        let mut at = 0;
        while at < self.display_holds.len() {
            if self.display_holds[at].until.is_some_and(|until| until <= applied) {
                self.display_holds.swap_remove(at).release();
            } else {
                at += 1;
            }
        }
    }

    /// Apply the BO creations and releases noted since the last entry
    /// (`note_bo_created`, `note_bo_released`), in order. While the device
    /// is down (a reset whose replay has not run) only the table changes:
    /// no executor knows the dead BOs, and the replay creates the live
    /// ones. A `BoDestroy` is queued only after every record that names
    /// the BO, since in-flight work and (Task 8a) scanouts hold it.
    fn apply_bo_events(&mut self) {
        // Read in place and then cleared, so the events' reserved room
        // (`reserve_bo_events`) survives: a release never allocates.
        let count = with_shared(|shared| shared.bo_events.len());
        for at in 0..count {
            let event = with_shared(|shared| shared.bo_events[at]);
            match event {
                BoEvent::Created { bo, bo_info } => {
                    self.bos.insert(bo, bo_info);
                    if !self.replay_pending {
                        let _ = self.queue_bo_create(bo, bo_info);
                    }
                }
                BoEvent::Released(bo) => {
                    if self.bos.remove(&bo).is_some() && !self.replay_pending {
                        let _ = self.queue_bo_record(
                            SubmissionKind::BoDestroy,
                            &abi::BoDestroyPayload { bo, pad: 0 }.encode(),
                        );
                    }
                }
            }
        }
        with_shared(|shared| shared.bo_events.drain(..count).for_each(drop));
    }

    fn queue_bo_create(&mut self, bo: BoId, info: DeviceBo) -> Result<(), Errno> {
        let payload = abi::BoCreatePayload {
            bo,
            width: info.width,
            height: info.height,
            fourcc: info.fourcc,
        };
        self.queue_bo_record(SubmissionKind::BoCreate, &payload.encode())
    }

    /// Queue a device BO record. It has no caller to send back, so it may
    /// wait in the backlog, like exit cleanup; the BO registry's memory
    /// budget bounds how many there can be.
    fn queue_bo_record(&mut self, kind: SubmissionKind, payload: &[u8]) -> Result<(), Errno> {
        let size = abi::SUBMISSION_HEADER_SIZE + payload.len();
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| Errno::ENOMEM)?;
        bytes.resize(size, 0);
        abi::encode_submission(
            &mut bytes,
            &SubmissionHeader {
                kind,
                context: 0,
                seqno: 0,
            },
            &[],
            &[],
            payload,
        )
        .map_err(|_| Errno::EINVAL)?;
        self.queue.reserve()?;
        self.queue.push(Record {
            bytes,
            context: 0,
            submit: None,
            display: None,
        });
        Ok(())
    }

    /// The restart policy (ruling G6), decided at a reset at host
    /// monotonic time `now_ns`: `RESTART_DELAY_MS` if this is at most the
    /// `RESTART_LIMIT`th reset in the trailing `RESTART_WINDOW_NS`, else
    /// -1 (stay down). Every reset is remembered, a refused one too.
    fn restart_delay(&mut self, now_ns: u64) -> i32 {
        let recent = self
            .resets
            .iter()
            .filter(|&&at| now_ns.saturating_sub(at) < RESTART_WINDOW_NS)
            .count();
        if self.resets.len() == RESTART_LIMIT {
            self.resets.remove(0);
        }
        self.resets.push(now_ns);
        if recent < RESTART_LIMIT { RESTART_DELAY_MS } else { -1 }
    }

    /// Copy whole queued records into `out`; returns the bytes written. A
    /// buffer of `OUTBOX_CAPACITY` bytes always takes at least one record.
    /// Freed room is announced with the hosts' broad retry, so a request the
    /// host is retrying after `EAGAIN` re-executes.
    ///
    /// Each drained submission is stamped with `now_ns` (host monotonic
    /// time), when the hang watchdog starts watching it.
    /// `drain_outbox` at the clock `reading`: a failed read stamps the
    /// forwarding with the last time read, never 0, which would trip the
    /// watchdog at once (Task 6 review M2).
    pub fn drain_outbox_at(&mut self, out: &mut [u8], reading: Result<i64, Errno>) -> usize {
        let now = u64::try_from(self.completion_time(reading)).unwrap_or(0);
        self.drain_outbox(out, now)
    }

    pub fn drain_outbox(&mut self, out: &mut [u8], now_ns: u64) -> usize {
        let in_flight = &mut self.in_flight;
        let written = self.queue.drain(out, |seqno| {
            if let Some(work) = in_flight.get_mut(&seqno) {
                work.forwarded_ns = Some(now_ns);
            }
        });
        if written != 0 {
            crate::wakeup::push_kgpu_outbox_changed();
        }
        written
    }

    /// Apply the executor's completion records (`wasm_posix_shared::kgpu`
    /// completion wire), whole or not at all: every record is decoded and
    /// checked before any applies, so no record of a malformed batch applies.
    /// A malformed batch (`EINVAL`) means the host adapter and the kernel no
    /// longer agree on what the device holds, so it faults the device: every
    /// context is lost, as though the executor had reported each one.
    ///
    /// - `Retired` retires every submission of its context at or below its
    ///   sequence number (an executor runs a context's work in order),
    ///   releases their pins and advances the context's `last_retired`.
    /// - `ContextLost` marks the context lost and releases it (Ruling R16):
    ///   the executor promises never to touch a lost context's memory, so
    ///   every in-flight submission of the context, drained or not, is
    ///   dropped and unpinned, and any later completion for the context is
    ///   ignored. Work retired before the loss still answers success.
    /// - `ContextReady` acknowledges a create and changes nothing (R4).
    /// - `Vblank` (a display machine's, slice 5 Task 8a) releases what the
    ///   display records it reports applied replaced, and is kept for the
    ///   process table to latch the pending commit (`vblanks`). One for
    ///   another CRTC, or claiming a record never queued or not drained
    ///   yet, is malformed.
    ///
    /// A `Retired` arrives when the GPU has completed the work (protocol 2:
    /// the executor fences each batch), so a wait, and with it `glFinish`,
    /// waits for completion rather than for issue. `aux` and `time_us` are
    /// the host's and change nothing decided here.
    ///
    /// The seqno-0 `Retired` that answers a lost context's destroy, and the
    /// one of context 0 that answers a device BO record, name no
    /// submission, so they are accepted and change nothing.
    ///
    /// Each wakes the parked waiters it concerns through the parking
    /// owner's dirty-source set; `ProcessTable::kgpu_settle` decides them.
    /// The exported fences a record decides signal at `now_ns` (host
    /// `CLOCK_MONOTONIC`), when the kernel learned of the completion.
    pub fn complete(&mut self, groups: &mut MemoryGroups, records: &[u8], now_ns: i64) -> Result<(), Errno> {
        let batch = match self.parse_completions(records) {
            Ok(batch) => batch,
            Err(Errno::EINVAL) => {
                self.fault(groups, now_ns);
                return Err(Errno::EINVAL);
            }
            Err(error) => return Err(error),
        };
        for record in batch {
            if self
                .contexts
                .get(record.context)
                .is_some_and(|context| context.released)
            {
                continue;
            }
            match record.kind {
                CompletionKind::Retired => self.retire(groups, record, now_ns),
                CompletionKind::ContextLost => {
                    self.lose(groups, record.context, true, record.status, now_ns)
                }
                CompletionKind::ContextReady => {}
                CompletionKind::Vblank => {
                    self.release_display_holds(record.seqno);
                    self.vblanks.push((record.seqno, record.time_us));
                }
            }
        }
        Ok(())
    }

    /// The host's GPU worker is gone (Ruling R15; the host calls this only
    /// once the worker is proven gone, so nothing can still touch a frame).
    /// In one step: every context is lost, and detached from the dead
    /// executor; every in-flight submission is dropped and unpinned without
    /// counting as retired, so its waiters answer `EIO`; the outbox and its
    /// backlog are discarded, since they were addressed to that executor;
    /// and the renderer is unavailable until the host has started a new
    /// worker and sets it again.
    ///
    /// Returns the restart delay in ms the host obeys, -1 to stay down
    /// (`restart_delay`), or `RESTART_AWAITS_BACKING` when no group has the
    /// GPU, decided at host monotonic time `now_ns`.
    pub fn reset(&mut self, groups: &mut MemoryGroups, now_ns: u64) -> i32 {
        self.detach_executor(groups, now_ns);
        let handoff = core::mem::replace(&mut self.backing_handoff, false);
        let delay = if self.backing.is_none() {
            RESTART_AWAITS_BACKING
        } else if handoff {
            // The executor of an ended backing is gone and another group
            // already has the GPU: start its executor now.
            0
        } else {
            self.restart_delay(now_ns)
        };
        self.restarting = delay != -1;
        self.awaiting_backing = delay == RESTART_AWAITS_BACKING;
        self.restart_since_ns = now_ns;
        delay
    }

    /// Follow the backing the ledger names for the GPU (`current`: the
    /// storage resource of the group with the GPU attribute, if it has
    /// one), at host monotonic time `now_ns`.
    ///
    /// The executor addresses one backing. When that backing ends, its
    /// group has no member, image or object left, so nothing of the device
    /// still names its memory: the device detaches from the executor at
    /// once, as a reset does, and a restart is pending from then on. So a
    /// context create by the next GPU group's first member waits for the
    /// new executor instead of reaching the old one. The restart's bound
    /// starts when a new backing appears.
    ///
    /// A device that a reset has already detached keeps the restart state
    /// that reset decided: a scheduled restart now waits for a backing, and
    /// a device kept down stays down until the embedder restarts it. The
    /// kernel cannot see whether the host had begun that restart, so the
    /// next reset is taken as the end of this handoff in either case. If
    /// the host had not, one failed start goes uncounted.
    ///
    /// Returns whether the executor was detached, so the caller applies
    /// retirements.
    pub fn follow_backing(&mut self, groups: &mut MemoryGroups, current: Option<u64>, now_ns: u64) -> bool {
        if self.backing == current {
            return false;
        }
        let mut detached = false;
        if self.backing.is_some() {
            if !self.replay_pending {
                self.detach_executor(groups, now_ns);
                self.restarting = true;
                detached = true;
            }
            // Also when no executor served this backing yet: the host may
            // be starting one, which it now stops. Its end is not a fault.
            self.backing_handoff = self.restarting;
            self.awaiting_backing = self.restarting;
        }
        self.backing = current;
        if current.is_some() && self.awaiting_backing {
            self.awaiting_backing = false;
            self.restart_since_ns = now_ns;
            self.watch_due_ns = None;
        }
        detached
    }

    /// The kernel half of losing the executor: everything `reset` documents
    /// except the restart decision.
    fn detach_executor(&mut self, groups: &mut MemoryGroups, now_ns: u64) {
        for (_, work) in core::mem::take(&mut self.in_flight) {
            work.release(groups);
        }
        self.queue = Outbox::new();
        self.renderer_available = false;
        self.replay_pending = true;
        // Nothing is presented while the device is down: no record holds a
        // BO, and the replay takes new holds for the current state.
        for hold in core::mem::take(&mut self.display_holds) {
            hold.release();
        }
        self.vblanks.clear();
        // A replacement executor starts with its clock off; the replay
        // tells it again.
        self.clock_on = false;
        with_shared(|shared| shared.down = true);
        self.hung = false;
        self.watch_due_ns = None;
        for id in self.contexts.ids() {
            if let Some(context) = self.contexts.get_mut(id) {
                context.lost = true;
                context.released = true;
                context.detached = true;
                context.note_loss(-(Errno::EIO as i32));
            }
            note(WakeSource::KgpuSeqno {
                device: DEVICE,
                context: id,
                seqno: u64::MAX,
            });
        }
        // No submission of the dead executor will retire.
        let now = i64::try_from(now_ns).unwrap_or(i64::MAX);
        for (_, fence) in core::mem::take(&mut self.fences) {
            fence.signal(-(Errno::EIO as i32), now);
        }
        // A request the host is retrying now fails for good, or (a create)
        // waits for the restart, or meets the missing renderer if the
        // device stays down.
        crate::wakeup::push_kgpu_outbox_changed();
    }

    /// Decode and check a completion batch without applying any of it.
    fn parse_completions(&self, records: &[u8]) -> Result<Vec<Completion>, Errno> {
        if records.len() % abi::COMPLETION_SIZE != 0 {
            return Err(Errno::EINVAL);
        }
        let mut batch = Vec::new();
        batch
            .try_reserve(records.len() / abi::COMPLETION_SIZE)
            .map_err(|_| Errno::ENOMEM)?;
        for bytes in records.chunks_exact(abi::COMPLETION_SIZE) {
            let record = abi::decode_completion(bytes).map_err(|_| Errno::EINVAL)?;
            if record.kind == CompletionKind::Vblank
                && (!display_attached()
                    || record.context != crate::dri::kms::CRTC_ID
                    || record.seqno > display_seq()
                    || self.queue.holds_display_through(record.seqno))
            {
                // A vblank answers display records: only a display
                // machine sends them, on its one CRTC, and the executor
                // can report applied only records it was given.
                return Err(Errno::EINVAL);
            }
            if record.kind == CompletionKind::Retired
                && (record.seqno >= self.next_seqno
                    || self
                        .queue
                        .holds_submit_through(record.context, record.seqno))
            {
                // A sequence number never assigned, or work the host has
                // not drained: the host cannot have retired it.
                return Err(Errno::EINVAL);
            }
            batch.push(record);
        }
        Ok(batch)
    }

    /// Lose every context: the device can no longer be trusted. This is the
    /// kernel's conclusion, not the executor's report, so nothing promises
    /// the executor has stopped touching drained work: those pins stay until
    /// a `Retired` covers them or the host resets the device.
    fn fault(&mut self, groups: &mut MemoryGroups, now_ns: i64) {
        for id in self.contexts.ids() {
            self.lose(groups, id, false, -(Errno::EIO as i32), now_ns);
        }
    }

    /// Signal (with `error`) every pending exported fence of `context` at
    /// or below `through`.
    fn signal_fences(&mut self, context: u32, through: u64, error: i32, now_ns: i64) {
        let due: Vec<(u32, u64)> = self
            .fences
            .range((context, 0)..=(context, through))
            .map(|(key, _)| *key)
            .collect();
        for key in due {
            if let Some(fence) = self.fences.remove(&key) {
                fence.signal(error, now_ns);
            }
        }
    }

    fn retire(&mut self, groups: &mut MemoryGroups, record: Completion, now_ns: i64) {
        let retired: Vec<u64> = self
            .in_flight
            .range(..=record.seqno)
            .filter(|(_, work)| work.context == record.context)
            .map(|(seqno, _)| *seqno)
            .collect();
        let progressed = !retired.is_empty();
        for seqno in retired {
            if let Some(work) = self.in_flight.remove(&seqno) {
                work.release(groups);
            }
        }
        if progressed {
            self.last_progress_ns = self.last_progress_ns.max(u64::try_from(now_ns).unwrap_or(0));
        }
        // The context may be gone (destroyed, or its process exited); its
        // pins still had to be released above.
        if let Some(context) = self.contexts.get_mut(record.context) {
            context.last_retired = context.last_retired.max(record.seqno);
        }
        self.signal_fences(record.context, record.seqno, 0, now_ns);
        note(WakeSource::KgpuSeqno {
            device: DEVICE,
            context: record.context,
            seqno: record.seqno,
        });
    }

    /// Mark context `id` lost. Undrained submissions are dropped and unpinned
    /// either way, since the executor never saw them. With `release` (the
    /// executor's own report), drained ones are too, even when the context
    /// is already gone from the table (its process exited with work in
    /// flight): the executor promises not to touch them. `status` is the
    /// loss's errno (the executor's, or `-EIO` for the kernel's own
    /// conclusion), kept for `KGPU2_OP_CONTEXT_STATUS`. The context's
    /// pending exported fences fail with `-EIO` at `now_ns`, as its waits
    /// do: its work will never be reported retired.
    fn lose(&mut self, groups: &mut MemoryGroups, id: u32, release: bool, status: i32, now_ns: i64) {
        let mut dropped = self.queue.drop_submits(id);
        if release {
            dropped.extend(
                self.in_flight
                    .iter()
                    .filter(|(_, work)| work.context == id)
                    .map(|(seqno, _)| *seqno),
            );
        }
        for seqno in dropped {
            if let Some(work) = self.in_flight.remove(&seqno) {
                work.release(groups);
            }
        }
        self.signal_fences(id, u64::MAX, -(Errno::EIO as i32), now_ns);
        let Some(context) = self.contexts.get_mut(id) else {
            return;
        };
        context.lost = true;
        context.released |= release;
        context.note_loss(status);
        note(WakeSource::KgpuSeqno {
            device: DEVICE,
            context: id,
            seqno: u64::MAX,
        });
        // A request the host is retrying on this context now fails for good.
        crate::wakeup::push_kgpu_outbox_changed();
    }

    /// What a wait for `seqno` on context `id` answers now, or `None` while
    /// it is still pending. Work that retired before a loss still succeeds.
    fn decide_wait(&self, id: u32, seqno: u64) -> Option<Result<(), Errno>> {
        let Some(context) = self.contexts.get(id) else {
            return Some(Err(Errno::ENOENT));
        };
        if seqno <= context.last_retired {
            return Some(Ok(()));
        }
        if context.lost {
            return Some(Err(Errno::EIO));
        }
        // Retirement only advances through this context's own submissions;
        // a number above all of them would never be reached.
        if !self
            .in_flight
            .range(seqno..)
            .any(|(_, work)| work.context == id)
        {
            return Some(Err(Errno::EINVAL));
        }
        None
    }

    /// Refuse a guest op whose record would not go straight to the outbox:
    /// it commits nothing and the host re-executes it (R13).
    fn require_room(&self, len: usize) -> Result<(), Errno> {
        if self.queue.fits(len) {
            Ok(())
        } else {
            Err(Errno::EAGAIN)
        }
    }

    /// Queue a control record (create or destroy) for `context`. A guest's
    /// own create or destroy has checked for room; exit and exec cleanup may
    /// wait in the backlog.
    fn queue_control(&mut self, kind: SubmissionKind, context: u32) -> Result<(), Errno> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(abi::SUBMISSION_HEADER_SIZE)
            .map_err(|_| Errno::ENOMEM)?;
        bytes.resize(abi::SUBMISSION_HEADER_SIZE, 0);
        abi::encode_submission(
            &mut bytes,
            &SubmissionHeader {
                kind,
                context,
                seqno: 0,
            },
            &[],
            &[],
            &[],
        )
        .map_err(|_| Errno::EINVAL)?;
        self.queue.reserve()?;
        self.queue.push(Record {
            bytes,
            context,
            submit: None,
            display: None,
        });
        Ok(())
    }

    /// Destroy every context `pid` owns: its image is gone.
    fn retire_process(&mut self, pid: u32) -> Result<(), Errno> {
        for id in self.contexts.owned_by(pid) {
            if !self
                .contexts
                .get(id)
                .is_some_and(|context| context.detached)
            {
                self.queue_control(SubmissionKind::ContextDestroy, id)?;
            }
            self.contexts.remove(id);
            note(WakeSource::KgpuSeqno {
                device: DEVICE,
                context: id,
                seqno: u64::MAX,
            });
        }
        Ok(())
    }

    fn create(&mut self, pid: u32, arg: &mut [u8]) -> Result<ParkOutcome, Errno> {
        if u32_at(arg, offset_of!(KgpuContextCreate, flags)) != 0 {
            return Err(Errno::EINVAL);
        }
        if !self.renderer_available {
            // While a restart is scheduled the machine has a renderer that
            // is coming back: the create waits for the replacement executor
            // (EAGAIN, which the host retries; a signal ends it with EINTR),
            // as context creation waits out a recoverable Linux GPU reset.
            // ENODEV would tell the caller there is no renderer at all, and
            // wlroots, which makes its new renderer as soon as it reads the
            // reset, would give up for good (slice 7 Task 3). Only a device
            // that stays down (the restart limit, or a restart that did
            // not serve within `RESTART_SERVE_TIMEOUT_NS`) or never had a
            // renderer answers ENODEV.
            return Err(if self.restarting { Errno::EAGAIN } else { Errno::ENODEV });
        }
        self.require_room(abi::SUBMISSION_HEADER_SIZE)?;
        let id = self.contexts.create(pid)?;
        if let Err(error) = self.queue_control(SubmissionKind::ContextCreate, id) {
            self.contexts.remove(id);
            return Err(error);
        }
        put_u32(arg, offset_of!(KgpuContextCreate, context), id);
        Ok(ParkOutcome::Done(0))
    }

    /// Valid only for the owner. The destroy record follows the context's
    /// queued work, so the executor runs that work first. A sibling thread
    /// waiting on the context is answered `ENOENT`.
    fn destroy(&mut self, pid: u32, arg: &[u8]) -> Result<ParkOutcome, Errno> {
        let id = u32_at(arg, offset_of!(KgpuContextDestroy, context));
        if u32_at(arg, offset_of!(KgpuContextDestroy, pad)) != 0 {
            return Err(Errno::EINVAL);
        }
        // A context detached by a reset is unknown to the current executor.
        if !self.contexts.owned(id, pid)?.detached {
            self.require_room(abi::SUBMISSION_HEADER_SIZE)?;
            self.queue_control(SubmissionKind::ContextDestroy, id)?;
        }
        self.contexts.remove(id);
        note(WakeSource::KgpuSeqno {
            device: DEVICE,
            context: id,
            seqno: u64::MAX,
        });
        Ok(ParkOutcome::Done(0))
    }

    /// Commit one submission, or nothing.
    ///
    /// Without room in the outbox the call answers `EAGAIN` having pinned,
    /// numbered and queued nothing (Ruling R13): the host re-executes the
    /// whole request once a drain frees room, and the execution that commits
    /// writes `seqno` through the request's ordinary output path. Parking a
    /// committed submission instead would strand its `seqno` in a staged
    /// argument no completion record can carry back to the guest.
    ///
    /// `buffers_addr` names `KgpuBufferV2` entries. An entry may name a BO
    /// instead of guest memory (ruling G9), as a Linux execbuffer lists its BOs: by a
    /// DRM file's GEM handle, or by a PRIME file (`resolve_bo`). A kgpu BO
    /// becomes a record entry with no extents; a CPU BO with group storage
    /// becomes the extents of that storage. Either is held until the
    /// submission retires (review focus 5).
    ///
    /// Implicit fences (ruling G8): before it commits, a submission waits
    /// for the pending fences of its BOs that ring order does not already
    /// satisfy (writers for a READ entry, every fence for a WRITE one).
    /// The calling thread parks (`EAGAIN`, re-executed when a fence
    /// signals); only it waits, and it waits interruptibly (Task 6 review
    /// I2, ruled 2026-11-30), as a Linux driver's CPU wait on a
    /// reservation does (`dma_resv_wait_timeout(intr=true)`, which ends
    /// the ioctl with `-ERESTARTSYS`). Nothing commits before the park,
    /// so an interrupted call has no effect: the kernel answers `EINTR`
    /// while a caught signal is pending for the caller
    /// (`ProcessTable::interrupt_host_park`), and the driver delivers it
    /// and re-issues the request, as libdrm's `drmIoctl` does. Once it
    /// commits, each WRITE entry gets the submission's kgpu fence as its
    /// exclusive writer, and each READ entry as a reader.
    ///
    /// With `KGPU_SUBMIT_NONBLOCK` neither wait parks: the same `EAGAIN`,
    /// equally uncommitted, is the caller's answer
    /// (`ProcessTable::kgpu_request`).
    fn submit(
        &mut self,
        groups: &mut MemoryGroups,
        host: &mut dyn HostIO,
        caller: ReceiptRecord,
        pid: u32,
        proc: Option<&Process>,
        arg: &mut [u8],
    ) -> Result<ParkOutcome, Errno> {
        let id = u32_at(arg, offset_of!(KgpuSubmit, context));
        let stream_addr = u64_at(arg, offset_of!(KgpuSubmit, stream_addr));
        let stream_len = u32_at(arg, offset_of!(KgpuSubmit, stream_len));
        let buffer_count = u32_at(arg, offset_of!(KgpuSubmit, buffer_count));
        let buffers_addr = u64_at(arg, offset_of!(KgpuSubmit, buffers_addr));
        if u32_at(arg, offset_of!(KgpuSubmit, flags)) & !abi::KGPU_SUBMIT_FLAGS != 0 {
            return Err(Errno::EINVAL);
        }
        if self.contexts.owned(id, pid)?.lost {
            return Err(Errno::EIO);
        }
        if (stream_len as usize) < STREAM_HEADER_SIZE
            || stream_len > abi::KGPU_MAX_STREAM
            || buffer_count > abi::KGPU_MAX_BUFFERS
        {
            return Err(Errno::EINVAL);
        }
        // The smallest possible record: a full outbox refuses before any
        // guest memory is read.
        self.require_room(abi::SUBMISSION_HEADER_SIZE + abi::EXTENT_SIZE)?;

        // Read once: the header and the buffer table are copied into kernel
        // memory and only those copies are checked and used.
        let mut header = [0u8; STREAM_HEADER_SIZE];
        groups.device_read(caller, stream_addr, &mut header, host)?;
        // Every version the executor decodes: a GL program links the
        // driver statically, so programs linked before a version bump keep
        // submitting their older streams.
        if u32_at(&header, 0) != KGPU_STREAM_MAGIC
            || !(KGPU_STREAM_MIN_VERSION..=KGPU_STREAM_VERSION).contains(&u16::from_le_bytes([header[4], header[5]]))
        {
            return Err(Errno::EINVAL);
        }
        let entry_size = core::mem::size_of::<KgpuBufferV2>();
        let mut table = Vec::new();
        table
            .try_reserve_exact(buffer_count as usize * entry_size)
            .map_err(|_| Errno::ENOMEM)?;
        table.resize(buffer_count as usize * entry_size, 0);
        if buffer_count != 0 {
            groups.device_read(caller, buffers_addr, &mut table, host)?;
        }
        let mut entries: Vec<Entry> = Vec::new();
        entries
            .try_reserve_exact(buffer_count as usize)
            .map_err(|_| Errno::ENOMEM)?;
        for entry in table.chunks_exact(entry_size) {
            let mode = u32_at(entry, offset_of!(KgpuBufferV2, access));
            let addr = u64_at(entry, offset_of!(KgpuBufferV2, addr));
            let len = u32_at(entry, offset_of!(KgpuBufferV2, len));
            const RW: u32 = abi::KGPU_ACCESS_READ | abi::KGPU_ACCESS_WRITE;
            if mode & !(RW | abi::KGPU_ACCESS_BO) != 0 {
                return Err(Errno::EINVAL);
            }
            let fd = u32_at(entry, offset_of!(KgpuBufferV2, fd)) as i32;
            let handle = u32_at(entry, offset_of!(KgpuBufferV2, handle));
            if mode & abi::KGPU_ACCESS_BO != 0 {
                if mode & RW == 0 || addr != 0 || len != 0 {
                    return Err(Errno::EINVAL);
                }
                let bo = resolve_bo(proc.ok_or(Errno::ESRCH)?, fd, handle)?;
                entries.push(bo_entry(bo, mode & RW, caller.group)?);
                continue;
            }
            // A memory entry names no BO.
            if fd != -1 || handle != 0 {
                return Err(Errno::EINVAL);
            }
            if mode == 0 || mode & !RW != 0 {
                return Err(Errno::EINVAL);
            }
            entries.push(Entry::Memory(DeviceRange {
                addr,
                len,
                write: mode & abi::KGPU_ACCESS_WRITE != 0,
            }, mode));
        }

        // Implicit fences, before anything is committed (ruling G8).
        if self.wait_for_foreign_fences(&entries) {
            return Err(Errno::EAGAIN);
        }

        let seqno = self.next_seqno;
        let next = seqno.checked_add(1).ok_or(Errno::EOVERFLOW)?;

        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(1 + entries.len())
            .map_err(|_| Errno::ENOMEM)?;
        ranges.push(DeviceRange {
            addr: stream_addr,
            len: stream_len,
            write: false,
        });
        ranges.extend(entries.iter().filter_map(|entry| match entry {
            Entry::Memory(range, _) => Some(*range),
            _ => None,
        }));

        // The exact record size is known only once the ranges are
        // translated; the storage owner lets the room check run between
        // translation and pinning, so a refusal pins nothing.
        let queue = &self.queue;
        let entries_ref = &entries;
        let mut all: Vec<Vec<abi::Extent>> = Vec::new();
        let all_ref = &mut all;
        let (_, pin) = groups.device_translate_and_pin(caller, &ranges, host, |translated| {
            *all_ref = layout_extents(translated, entries_ref)?;
            let size = record_size(all_ref)?;
            if size > OUTBOX_CAPACITY {
                // It could never be drained.
                return Err(Errno::E2BIG);
            }
            if queue.fits(size) {
                Ok(())
            } else {
                Err(Errno::EAGAIN)
            }
        })?;
        // Everything after the pin either commits or releases it; the room
        // checked above is still there, since this entry is the only writer.
        let holds = match take_bo_holds(&entries) {
            Ok(holds) => holds,
            Err(error) => {
                groups.device_unpin(caller.group, pin);
                return Err(error);
            }
        };
        let work = InFlight {
            context: id,
            group: caller.group,
            pin,
            forwarded_ns: None,
            bos: holds,
            cpu: entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Cpu { pages, .. } => Some(pages.clone()),
                    _ => None,
                })
                .collect(),
        };
        if let Err(error) = self.encode_and_queue(id, seqno, &all, &entries) {
            work.release(groups);
            return Err(error);
        }
        self.in_flight.insert(seqno, work);
        self.next_seqno = next;
        self.fence_bos(id, seqno, &entries);
        put_u64(arg, offset_of!(KgpuSubmit, seqno), seqno);
        Ok(ParkOutcome::Done(0))
    }

    /// Whether task `(pid, tid)` must wait before committing a submission
    /// of `entries`: some BO it lists has a pending fence that ring order
    /// does not satisfy (ruling G8). If so each such fence has signaling
    /// enabled, so its completion wakes the host's retry. The task's
    /// signals are not held (Task 6 review I2).
    fn wait_for_foreign_fences(&self, entries: &[Entry]) -> bool {
        let mut pending: Vec<Fence> = Vec::new();
        if crate::dri::fence::implicit_fences_exist() {
            crate::dri::with_registry(|registry| {
                for entry in entries {
                    let (bo, write) = match entry {
                        Entry::Kgpu { bo, access } | Entry::Cpu { bo, access, .. } => {
                            (*bo, access & abi::KGPU_ACCESS_WRITE != 0)
                        }
                        Entry::Memory(..) => continue,
                    };
                    if let Some(bo) = registry.get_mut(bo) {
                        pending.extend(
                            bo.reservation
                                .wait_set(write)
                                .into_iter()
                                .filter(|fence| !fence.ring_ordered_for_kgpu()),
                        );
                    }
                }
            });
        }
        if pending.is_empty() {
            return false;
        }
        for fence in &pending {
            fence.enable_signaling();
        }
        true
    }

    /// The kgpu fence of point `seqno` of `context`, pending until a
    /// completion decides it: one fence per point, shared by every export
    /// and BO reservation of it.
    fn point_fence(&mut self, context: u32, seqno: u64) -> Option<Fence> {
        let (fence_context, timeline) = {
            let c = self.contexts.get(context)?;
            (c.fence_context, c.timeline.clone())
        };
        Some(
            self.fences
                .entry((context, seqno))
                .or_insert_with(|| {
                    Fence::pending(
                        fence_context,
                        seqno,
                        "kgpu",
                        crate::dri::fence::Timeline::Named(timeline),
                        FenceSource::Kgpu { context, seqno },
                    )
                })
                .clone(),
        )
    }

    /// A committed submission's implicit fences (ruling G8): its point
    /// becomes each WRITE entry's exclusive writer and each READ entry's
    /// reader.
    fn fence_bos(&mut self, context: u32, seqno: u64, entries: &[Entry]) {
        let listed: Vec<(BoId, bool)> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Kgpu { bo, access } | Entry::Cpu { bo, access, .. } => {
                    Some((*bo, access & abi::KGPU_ACCESS_WRITE != 0))
                }
                Entry::Memory(..) => None,
            })
            .collect();
        if listed.is_empty() {
            return;
        }
        let Some(fence) = self.point_fence(context, seqno) else {
            return;
        };
        crate::dri::with_registry(|registry| {
            for (bo, write) in listed {
                if let Some(bo) = registry.get_mut(bo) {
                    let usage = if write {
                        crate::dri::fence::Usage::Write
                    } else {
                        crate::dri::fence::Usage::Read
                    };
                    bo.reservation.add(&fence, usage);
                }
            }
        });
    }

    /// Encode a submit record and queue it in the outbox, which the caller
    /// has proved has room for it. `extents` is the stream's, then each
    /// entry's (none for a kgpu BO).
    fn encode_and_queue(
        &mut self,
        context: u32,
        seqno: u64,
        extents: &[Vec<abi::Extent>],
        entries: &[Entry],
    ) -> Result<(), Errno> {
        let size = record_size(extents)?;
        let (stream, buffers) = extents.split_first().ok_or(Errno::EINVAL)?;
        let mut specs = Vec::new();
        specs
            .try_reserve_exact(buffers.len())
            .map_err(|_| Errno::ENOMEM)?;
        for (extents, entry) in buffers.iter().zip(entries) {
            let (access, bo) = match entry {
                Entry::Memory(_, access) => (*access, 0),
                Entry::Kgpu { bo, access } => (access | abi::KGPU_ACCESS_BO, *bo),
                Entry::Cpu { bo, access, .. } => (*access, *bo),
            };
            specs.push(BufferSpec { access, bo, extents });
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| Errno::ENOMEM)?;
        bytes.resize(size, 0);
        let header = SubmissionHeader {
            kind: SubmissionKind::Submit,
            context,
            seqno,
        };
        abi::encode_submission(&mut bytes, &header, stream, &specs, &[]).map_err(
            |error| match error {
                abi::RecordError::TooMany => Errno::E2BIG,
                _ => Errno::EINVAL,
            },
        )?;
        self.queue.reserve()?;
        let admitted = self.queue.push(Record {
            bytes,
            context,
            submit: Some(seqno),
            display: None,
        });
        debug_assert!(admitted, "room was checked in this entry");
        Ok(())
    }

    /// `KGPU2_OP_CONTEXT_STATUS`: the context's loss status, from what the
    /// kernel stored (ruling G6). Valid only for the owner; a context
    /// destroyed or never created is `ENOENT`.
    fn status(&self, pid: u32, arg: &mut [u8]) -> Result<ParkOutcome, Errno> {
        let id = u32_at(arg, offset_of!(abi::KgpuContextStatus, context));
        if u32_at(arg, offset_of!(abi::KgpuContextStatus, flags)) != 0 {
            return Err(Errno::EINVAL);
        }
        let context = self.contexts.owned(id, pid)?;
        let (status, reset) = if context.lost {
            (context.lost_status, context.reset)
        } else {
            (0, abi::KGPU_RESET_NONE)
        };
        put_u32(arg, offset_of!(abi::KgpuContextStatus, status), status as u32);
        put_u32(arg, offset_of!(abi::KgpuContextStatus, reset), reset);
        Ok(ParkOutcome::Done(0))
    }

    /// `KGPU2_OP_FENCE_EXPORT`'s fence: point `seqno` of the caller's own
    /// context, decided as a wait on it would be. A point that has retired
    /// (or seqno 0, which names no work) is a signaled stub; one of a lost
    /// context that had not retired is a fence failed with `-EIO`; a seqno
    /// never assigned, or one the context will never reach, is `EINVAL`.
    /// A pending point's fence is kept, so every export of it shares one
    /// fence, until a completion decides it.
    fn export_fence(&mut self, pid: u32, arg: &[u8], now_ns: i64) -> Result<Fence, Errno> {
        let id = u32_at(arg, offset_of!(abi::KgpuFenceExport, context));
        let seqno = u64_at(arg, offset_of!(abi::KgpuFenceExport, seqno));
        if u32_at(arg, offset_of!(abi::KgpuFenceExport, flags)) != 0
            || u32_at(arg, offset_of!(abi::KgpuFenceExport, pad)) != 0
        {
            return Err(Errno::EINVAL);
        }
        let context = self.contexts.owned(id, pid)?;
        if seqno >= self.next_seqno {
            return Err(Errno::EINVAL);
        }
        let (fence_context, timeline) = (context.fence_context, context.timeline.clone());
        match self.decide_wait(id, seqno) {
            Some(Ok(())) => Ok(Fence::stub(now_ns)),
            Some(Err(Errno::EIO)) => {
                let fence = Fence::pending(
                    fence_context,
                    seqno,
                    "kgpu",
                    crate::dri::fence::Timeline::Named(timeline),
                    FenceSource::Kgpu { context: id, seqno },
                );
                fence.signal(-(Errno::EIO as i32), now_ns);
                Ok(fence)
            }
            Some(Err(error)) => Err(error),
            None => self.point_fence(id, seqno).ok_or(Errno::ENOENT),
        }
    }

    fn wait(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        tid: u32,
        arg: &[u8],
    ) -> Result<ParkOutcome, Errno> {
        let id = u32_at(arg, offset_of!(KgpuWait, context));
        let seqno = u64_at(arg, offset_of!(KgpuWait, seqno));
        let timeout_ns = u64_at(arg, offset_of!(KgpuWait, timeout_ns)) as i64;
        if u32_at(arg, offset_of!(KgpuWait, flags)) != 0 {
            return Err(Errno::EINVAL);
        }
        self.contexts.owned(id, pid)?;
        if let Some(decided) = self.decide_wait(id, seqno) {
            return decided.map(|()| ParkOutcome::Done(0));
        }
        if timeout_ns == 0 {
            return Err(Errno::ETIME);
        }
        let deadline = if timeout_ns < 0 {
            None
        } else {
            Some(crate::wait_park::now_ns(host)?.saturating_add(timeout_ns))
        };
        let park = KgpuPark {
            device: DEVICE,
            context: id,
            seqno,
        };
        let generation = crate::wait_park::with(|parks| {
            parks.park(
                pid,
                tid,
                WaitKind::Kgpu,
                alloc::vec![park.source()],
                deadline,
                Resume::Kgpu(park),
            )
        })?;
        Ok(ParkOutcome::Parked(generation))
    }
}

/// One buffer-table entry of a submission, resolved (ruling G9).
enum Entry {
    /// Guest memory, with its `KGPU_ACCESS_*` mode.
    Memory(DeviceRange, u32),
    /// A kgpu BO: device storage, listed with READ and/or WRITE.
    Kgpu { bo: BoId, access: u32 },
    /// A CPU BO with group storage: the extents of that storage.
    Cpu {
        bo: BoId,
        access: u32,
        extents: Vec<abi::Extent>,
        pages: IoArc<SharedPages>,
    },
}

/// The BO a v2 BO entry names for process `proc`: GEM handle `handle` of
/// DRM file `fd`, or the BO of PRIME file `fd` with `handle` 0. An fd that
/// is neither is `EBADF`; a handle the file does not hold, or a PRIME file
/// whose BO is gone, is `ENOENT`.
fn resolve_bo(proc: &Process, fd: i32, handle: u32) -> Result<BoId, Errno> {
    let index = proc.fd_table.get(fd)?.ofd_ref.0;
    let ofd = proc.ofd_table.get(index).ok_or(Errno::EBADF)?;
    if let Some(dri) = ofd.dri() {
        return dri.gem.borrow().handles.get(&handle).copied().ok_or(Errno::ENOENT);
    }
    if let Some(prime) = ofd.prime_bo() {
        if handle != 0 {
            return Err(Errno::EINVAL);
        }
        let cookie = crate::dri::with_registry(|r| r.get(prime.bo_id).and_then(|bo| bo.prime_cookie));
        return if cookie == Some(prime.cookie) { Ok(prime.bo_id) } else { Err(Errno::ENOENT) };
    }
    Err(Errno::EBADF)
}

/// The record entry BO `bo` becomes, listed with `access` by a caller of
/// memory group `group`: a kgpu BO by name, a CPU BO by the extents of its
/// group storage (in the caller's group, `EACCES` otherwise). A CPU BO
/// without group storage has nothing the executor can reach: `EINVAL`.
fn bo_entry(bo: BoId, access: u32, group: u32) -> Result<Entry, Errno> {
    crate::dri::with_registry(|registry| {
        let tier = registry.get(bo).ok_or(Errno::ENOENT)?.tier;
        let size = registry.get(bo).map_or(0, |b| b.size);
        match tier {
            BoTier::Kgpu => Ok(Entry::Kgpu { bo, access }),
            BoTier::CpuShared => {
                let storage = registry.group_storage(bo).ok_or(Errno::EINVAL)?;
                if storage.group() != group {
                    return Err(Errno::EACCES);
                }
                let pages = storage.physical().map_err(|_| Errno::EINVAL)?;
                let page = u64::from(wasm_posix_shared::program_extensions::memory_group_v3::PAGE_BYTES);
                let extents = pages.with_pages(|_, frames| -> Result<Vec<abi::Extent>, Errno> {
                    let mut out: Vec<abi::Extent> = Vec::new();
                    let mut at = 0u64;
                    while at < size {
                        let frame = *frames.get((at / page) as usize).ok_or(Errno::EINVAL)?;
                        let offset = u64::from(frame) * page;
                        let len = page.min(size - at) as u32;
                        match out.last_mut() {
                            Some(last) if last.offset + u64::from(last.len) == offset => last.len += len,
                            _ => {
                                out.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
                                out.push(abi::Extent { offset, len, pad: 0 });
                            }
                        }
                        at += u64::from(len);
                    }
                    Ok(out)
                })??;
                if extents.is_empty() {
                    return Err(Errno::EINVAL);
                }
                Ok(Entry::Cpu { bo, access, extents, pages })
            }
        }
    })
}

/// Every record buffer's extents in table order: `translated` holds the
/// stream's and then each memory entry's, in order; a kgpu BO has none and
/// a CPU BO its own.
fn layout_extents(translated: &[Vec<abi::Extent>], entries: &[Entry]) -> Result<Vec<Vec<abi::Extent>>, Errno> {
    let mut out = Vec::new();
    out.try_reserve_exact(1 + entries.len()).map_err(|_| Errno::ENOMEM)?;
    let mut memory = translated.iter();
    out.push(memory.next().ok_or(Errno::EINVAL)?.clone());
    for entry in entries {
        out.push(match entry {
            Entry::Memory(..) => memory.next().ok_or(Errno::EINVAL)?.clone(),
            Entry::Kgpu { .. } => Vec::new(),
            Entry::Cpu { extents, .. } => extents.clone(),
        });
    }
    Ok(out)
}

/// A kernel reference to each kgpu BO `entries` list, for the submission's
/// life (review focus 5); all or none.
fn take_bo_holds(entries: &[Entry]) -> Result<Vec<BoId>, Errno> {
    let mut holds = Vec::new();
    holds.try_reserve_exact(entries.len()).map_err(|_| Errno::ENOMEM)?;
    crate::dri::with_registry(|registry| {
        for entry in entries {
            if let Entry::Kgpu { bo, .. } = entry {
                if registry.incref(*bo).is_none() {
                    for held in &holds {
                        registry.release_device_hold(*held);
                    }
                    return Err(Errno::EOVERFLOW);
                }
                holds.push(*bo);
            }
        }
        Ok(holds)
    })
}

/// State the device shares with code that has no process table in hand:
/// whether this is a kgpu display machine (ruling G1), the BO changes the
/// DRM ioctls and the BO registry note for the device's next entry, and
/// which processes have had the old-stack GL refusal or the ordinary dumb
/// buffer refusal reported.
struct Shared {
    display: bool,
    bo_events: Vec<BoEvent>,
    gl_refused: Vec<u32>,
    dumb_refused: Vec<u32>,
    /// The last display sequence assigned (Task 8a), and the records
    /// noted with it and not yet queued.
    display_seq: u64,
    /// One slot per plane (`DisplayPlane::index`): a later note of a
    /// plane replaces an unqueued one, so noting never allocates.
    display_events: [Option<DisplayEvent>; DisplayPlane::COUNT],
    /// The device is down: a reset whose replay has not run.
    down: bool,
}

#[cfg(not(test))]
struct SharedGlobal(core::cell::UnsafeCell<Shared>);

#[cfg(not(test))]
// SAFETY: as `RetiredGlobal`.
unsafe impl Sync for SharedGlobal {}

#[cfg(not(test))]
static SHARED: SharedGlobal = SharedGlobal(core::cell::UnsafeCell::new(Shared {
    display: false,
    bo_events: Vec::new(),
    gl_refused: Vec::new(),
    dumb_refused: Vec::new(),
    display_seq: 0,
    display_events: [None; DisplayPlane::COUNT],
    down: false,
}));

#[cfg(test)]
std::thread_local! {
    static TEST_SHARED: core::cell::RefCell<Shared> = const { core::cell::RefCell::new(Shared {
        display: false,
        bo_events: Vec::new(),
        gl_refused: Vec::new(),
        dumb_refused: Vec::new(),
        display_seq: 0,
        display_events: [None; DisplayPlane::COUNT],
        down: false,
    }) };
}

fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    #[cfg(test)]
    {
        return TEST_SHARED.with(|shared| f(&mut shared.borrow_mut()));
    }
    #[cfg(not(test))]
    f(unsafe { &mut *SHARED.0.get() })
}

/// Whether this is a kgpu display machine (ruling G1,
/// `kernel_kgpu_set_display`): GPU BOs are kgpu BOs; without one a GPU BO
/// is `ENODEV`.
pub fn display_attached() -> bool {
    with_shared(|shared| shared.display)
}

/// Note a display record for the device's next entry (Task 8a), with the
/// next display sequence, which it returns. A kgpu BO it shows gets a
/// kernel reference now, so nothing between the note and the queueing can
/// end it.
pub(crate) fn note_display(plane: DisplayPlane, op: abi::DisplayOp, source: Option<DisplaySource>) -> u64 {
    if let Some(DisplaySource::Kgpu(bo)) = source {
        assert!(crate::dri::with_registry(|r| r.incref(bo)).is_some(),
            "fatal kgpu fault: a display record names BO {bo}, which is gone");
    }
    let replaced = with_shared(|shared| {
        shared.display_seq += 1;
        let seq = shared.display_seq;
        let replaced = shared.display_events[plane.index()].replace(DisplayEvent { seq, plane, op, source });
        (seq, replaced)
    });
    set_display_noted_flag();
    // A note not yet queued is simply replaced; the BO it named is held
    // no longer.
    if let Some(DisplayEvent { source: Some(DisplaySource::Kgpu(bo)), .. }) = replaced.1 {
        crate::dri::with_registry(|registry| registry.release_device_hold(bo));
    }
    replaced.0
}

/// The last display sequence assigned: what a commit whose effects were
/// just noted waits to see applied.
pub(crate) fn display_seq() -> u64 {
    with_shared(|shared| shared.display_seq)
}

/// Whether a display record is noted and not yet queued (or kept for
/// want of memory): one read per plane, under the kernel lock.
fn display_noted() -> bool {
    with_shared(|shared| shared.display_events.iter().any(Option::is_some))
}

/// Set by every `note_display`, taken by the kernel's channel dispatch
/// boundary (`take_display_noted`) without the kernel lock.
///
/// WHY: the boundary runs after every system call, so it must not take
/// the kernel lock or read the planes when nothing was noted (Rust GPU
/// slice 7 Task 3, follow-up R1). A record is noted only under the kernel
/// lock, by the entry that will reach the boundary next, so the noting
/// entry always sees its own flag. A flag set by an entry that reaches no
/// boundary (a vblank, a restart replay) is queued by that entry, which
/// lowers the flag again under the lock (`apply_display_events`); at worst
/// a dispatch racing it takes the lock once and finds nothing. Relaxed
/// ordering suffices: the flag only says whether to take the lock, and
/// the lock orders the records.
#[cfg(not(test))]
static DISPLAY_NOTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
std::thread_local! {
    static TEST_DISPLAY_NOTED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

fn set_display_noted_flag() {
    store_display_noted_flag(true);
}

fn store_display_noted_flag(noted: bool) {
    #[cfg(test)]
    TEST_DISPLAY_NOTED.with(|flag| flag.set(noted));
    #[cfg(not(test))]
    DISPLAY_NOTED.store(noted, core::sync::atomic::Ordering::Relaxed);
}

/// Take the "a display record was noted" flag: one relaxed load (a swap
/// only when it is set), no lock. The kernel's channel dispatch boundary
/// calls `ProcessTable::kgpu_queue_noted_display` only when this answers
/// `true`.
pub fn take_display_noted() -> bool {
    #[cfg(test)]
    {
        return TEST_DISPLAY_NOTED.with(|flag| flag.replace(false));
    }
    #[cfg(not(test))]
    {
        use core::sync::atomic::Ordering::Relaxed;
        DISPLAY_NOTED.load(Relaxed) && DISPLAY_NOTED.swap(false, Relaxed)
    }
}

/// Whether the kgpu device is down (reset, not yet replayed).
pub fn device_down() -> bool {
    with_shared(|shared| shared.down)
}

/// Point a display op at buffer `buffer` of its record.
fn set_display_buffer(op: &mut abi::DisplayOp, buffer: u32) {
    match op {
        abi::DisplayOp::Scanout { source: abi::ScanoutSource::Cpu { buffer: b, .. }, .. }
        | abi::DisplayOp::Cursor { buffer: b, .. } => *b = buffer,
        _ => {}
    }
}

/// A kgpu BO was allocated (`WPK_CREATE_GPU_BO` on a display machine); the
/// device asks the executor for its storage at its next entry.
pub(crate) fn note_bo_created(bo: BoId, width: u32, height: u32, fourcc: u32) -> Result<(), Errno> {
    with_shared(|shared| {
        shared.bo_events.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        shared.bo_events.push(BoEvent::Created {
            bo,
            bo_info: DeviceBo { width, height, fourcc },
        });
        Ok(())
    })
}

/// A kgpu BO's last kernel reference is gone (`BoRegistry::decref`).
pub(crate) fn note_bo_released(bo: BoId) {
    // Reserved at allocation (`reserve_bo_events`), so this never
    // allocates (Task 6 review M1).
    with_shared(|shared| shared.bo_events.push(BoEvent::Released(bo)));
}

/// Room for `live` releases beside the events already noted, plus one
/// creation (`BoRegistry::try_alloc_kgpu`, with `live` counting the BO
/// being made): a release is then never refused room.
pub(crate) fn reserve_bo_events(live: usize) -> Result<(), Errno> {
    with_shared(|shared| shared.bo_events.try_reserve(live + 1).map_err(|_| Errno::ENOMEM))
}


/// Record that process `pid` was refused an old-stack GL request
/// (`dri::old_gl`): `true` the first time, so it is reported once.
pub(crate) fn note_old_gl_refused(pid: u32) -> bool {
    with_shared(|shared| {
        if shared.gl_refused.contains(&pid) {
            return false;
        }
        shared.gl_refused.push(pid);
        true
    })
}

/// The answer to a dumb buffer asked of a process outside a memory group
/// on a kgpu display machine (slice 7 Task 3, Gate 7 ruling): `EOPNOTSUPP`,
/// with one named diagnostic per process that says how to start the
/// program grouped, as the driver's `eglInitialize` refusal does.
///
/// WHY refuse rather than serve: on a display machine the GPU worker scans
/// a CPU BO out of its memory-group storage, the only storage it can reach.
/// An ordinary process's dumb buffer has none, so every frame it drew would
/// scan out black while its commits succeeded. `MODE_CREATE_DUMB` decides,
/// because it is where the buffer's owner is first known; `mmap` refuses
/// as well for a dumb buffer an ordinary process maps from elsewhere (a
/// PRIME import), which would otherwise get ordinary storage. A grouped
/// process's dumb buffer it has not mapped yet holds zeros, so its black
/// scanout is its true content.
/// Refuse a GPU request from a member of a group the GPU does not serve.
/// One kernel-log line per process names the way in; the driver reports the
/// refusal as it reports one from a process outside every group.
pub(crate) fn refuse_outside_gpu_group(host: &mut dyn HostIO, pid: u32) -> Errno {
    let first = with_shared(|shared| {
        if shared.dumb_refused.contains(&pid) {
            return false;
        }
        shared.dumb_refused.push(pid);
        true
    });
    if first {
        crate::kmsg::klog(
            host,
            crate::kmsg::KlogSite::HostCapabilityUnavailable,
            format_args!(
                "kandelo: the GPU serves one memory group, and pid {pid} is in another;                  start the program in the GPU's group with `kandelo-memgroup -n NAME -- COMMAND`                  (`kandelo-memgroup --list` shows which group has the GPU)"
            ),
        );
    }
    Errno::EOPNOTSUPP
}

pub(crate) fn refuse_ordinary_dumb(host: &mut dyn HostIO, pid: u32) -> Errno {
    let first = with_shared(|shared| {
        if shared.dumb_refused.contains(&pid) {
            return false;
        }
        shared.dumb_refused.push(pid);
        true
    });
    if first {
        crate::kmsg::klog(
            host,
            crate::kmsg::KlogSite::HostCapabilityUnavailable,
            format_args!(
                "kandelo: a dumb buffer on a kgpu display machine needs a process in the GPU's memory group (pid {pid}); \
                 start the program from the dock, with `kandelo-page-terminal --display=kms COMMAND`, \
                 or with `kandelo-memgroup` in the group that has the GPU"
            ),
        );
    }
    Errno::EOPNOTSUPP
}

/// Tests: this thread is a kgpu display machine until the guard drops.
#[cfg(test)]
pub(crate) struct DisplayGuard;

#[cfg(test)]
impl DisplayGuard {
    pub(crate) fn on() -> Self {
        with_shared(|shared| {
            shared.display = true;
            shared.bo_events.clear();
            shared.gl_refused.clear();
            shared.dumb_refused.clear();
            shared.display_seq = 0;
            shared.display_events = [None; DisplayPlane::COUNT];
            shared.down = false;
        });
        DisplayGuard
    }
}

#[cfg(test)]
impl Drop for DisplayGuard {
    fn drop(&mut self) {
        with_shared(|shared| {
            shared.display = false;
            shared.bo_events.clear();
            shared.gl_refused.clear();
            shared.dumb_refused.clear();
            shared.display_seq = 0;
            shared.display_events = [None; DisplayPlane::COUNT];
            shared.down = false;
        });
    }
}

/// Tests: the BO ids noted created (`true`) or released, in order, not yet
/// applied by a device.
#[cfg(test)]
pub(crate) fn pending_bo_events() -> Vec<(BoId, bool)> {
    with_shared(|shared| {
        shared
            .bo_events
            .iter()
            .map(|event| match *event {
                BoEvent::Created { bo, .. } => (bo, true),
                BoEvent::Released(bo) => (bo, false),
            })
            .collect()
    })
}

/// The encoded size of a submit record whose stream is `extents[0]` and
/// whose buffers are the rest.
fn record_size(extents: &[Vec<abi::Extent>]) -> Result<usize, Errno> {
    let (stream, buffers) = extents.split_first().ok_or(Errno::EINVAL)?;
    Ok(abi::SUBMISSION_HEADER_SIZE
        + stream.len() * abi::EXTENT_SIZE
        + buffers
            .iter()
            .map(|b| abi::BUFFER_HEADER_SIZE + b.len() * abi::EXTENT_SIZE)
            .sum::<usize>())
}

fn note(source: WakeSource) {
    crate::wait_park::with(|parks| parks.note_source_ready(source));
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

impl ProcessTable {
    /// `kandelo.kgpu.v2`: one op from task `(pid, tid)` with its staged
    /// argument struct, which the op may update in place.
    ///
    /// The argument size must be exactly the op's struct size (R11): the
    /// kernel's check is authoritative whatever the import prechecked.
    ///
    /// An op that would park its caller on the host's blocking retry
    /// (`EAGAIN`: a submission waiting for another source's fence, ruling
    /// G8, or for outbox room, R13; a create waiting out a device restart,
    /// T1) answers `EINTR` instead while a caught signal is pending for the
    /// caller (`interrupt_host_park`). A submit with
    /// `KGPU_SUBMIT_NONBLOCK` never parks: its `EAGAIN` is the caller's
    /// answer, marked final for the host (`wait_park::note_eagain_final`),
    /// so the host completes it instead of re-executing it, as a
    /// non-blocking descriptor answers `EAGAIN` rather than an `EINTR`.
    pub fn kgpu_request(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        tid: u32,
        op: i32,
        arg: &mut [u8],
    ) -> Result<ParkOutcome, Errno> {
        if abi::op_arg_size_v2(op) != Some(arg.len()) {
            return Err(Errno::EINVAL);
        }
        let nonblock = op == abi::KGPU2_OP_SUBMIT
            && u32_at(arg, offset_of!(KgpuSubmit, flags)) & abi::KGPU_SUBMIT_NONBLOCK != 0;
        let was_empty = self.kgpu_parts().0.queue.is_empty();
        let result = self.kgpu_dispatch(host, pid, tid, op, arg);
        self.kgpu_kick_if_filled(&*host, was_empty);
        match result {
            Err(Errno::EAGAIN) if nonblock => {
                crate::wait_park::note_eagain_final();
                Err(Errno::EAGAIN)
            }
            other => self.interrupt_host_park(pid, tid, other),
        }
    }

    /// Decide, in the kernel, whether a caught signal ends a kgpu call the
    /// host would otherwise keep retrying (ruling F18, defect D1).
    ///
    /// The `kandelo.kgpu.*` imports are completed by the process worker's
    /// JavaScript, not by libc's syscall trampoline, so their requests
    /// carry `REQUEST_FLAG_DEFER_SIGNAL_DELIVERY`: neither the host nor
    /// the grouped completion path dequeues a caught signal for them. The
    /// host's blocking retry, which ends an ordinary syscall's `EAGAIN`
    /// park with `EINTR` only once it has dequeued a handler for it,
    /// therefore never ended a parked kgpu submission: it re-executed it
    /// until the fence signaled, or forever. The kernel decides instead,
    /// with the targeting every kernel-owned park uses
    /// (`wait_park::signal_targets_task`): an `EAGAIN` answer becomes
    /// `EINTR` when a pending, unblocked, non-ignored signal targets the
    /// caller. Every `EAGAIN` kgpu answer has committed nothing (R13, G8),
    /// so the interrupted call has no effect.
    ///
    /// The signal stays pending. The guest caller delivers it through
    /// libc (any ordinary channel request) before it re-issues the
    /// call, as the driver does (`kandelo-gl` `kgpu::raw`); without that,
    /// a re-issued call would meet the same signal and answer `EINTR`
    /// again. No `SA_RESTART` restart is possible here: the import has no
    /// libc restart path, so the caller re-issues, as libdrm's `drmIoctl`
    /// re-issues every interrupted DRM ioctl.
    fn interrupt_host_park(
        &self,
        pid: u32,
        tid: u32,
        result: Result<ParkOutcome, Errno>,
    ) -> Result<ParkOutcome, Errno> {
        match result {
            Err(Errno::EAGAIN)
                if self
                    .get(pid)
                    .is_some_and(|proc| crate::wait_park::signal_targets_task(proc, tid)) =>
            {
                Err(Errno::EINTR)
            }
            other => other,
        }
    }

    fn kgpu_dispatch(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        tid: u32,
        op: i32,
        arg: &mut [u8],
    ) -> Result<ParkOutcome, Errno> {
        self.kgpu_apply_retirements();
        let caller = self
            .memory_group_task(pid, tid)?
            .ok_or(Errno::EOPNOTSUPP)?
            .record();
        // The device addresses one backing, so it serves one group: the one
        // created with the GPU attribute. A member of any other group is
        // refused as a process outside every group is.
        let group = self.memory_groups_ref().resolve_group(caller.group)?;
        if !self.memory_groups_ref().serves_gpu(group)? {
            return Err(refuse_outside_gpu_group(host, pid));
        }
        let (device, groups, proc) = self.kgpu_parts_for(pid);
        match op {
            abi::KGPU2_OP_CONTEXT_CREATE => device.create(pid, arg),
            abi::KGPU2_OP_CONTEXT_DESTROY => device.destroy(pid, arg),
            abi::KGPU2_OP_SUBMIT => device.submit(groups, host, caller, pid, proc, arg),
            abi::KGPU2_OP_WAIT => device.wait(host, pid, tid, arg),
            abi::KGPU2_OP_CONTEXT_STATUS => device.status(pid, arg),
            abi::KGPU2_OP_FENCE_EXPORT => {
                let now = crate::dri::sync_file::monotonic_now(host)?;
                let fence = device.export_fence(pid, arg, now)?;
                let proc = self.get_mut(pid).ok_or(Errno::ESRCH)?;
                let file = crate::dri::sync_file::SyncFile::new(fence);
                let fd = crate::dri::sync_file::install_fd(proc, file, true)?;
                put_u32(arg, offset_of!(abi::KgpuFenceExport, fd), fd as u32);
                Ok(ParkOutcome::Done(0))
            }
            _ => Err(Errno::EINVAL),
        }
    }

    /// Apply completion records the host GPU adapter delivered. The fences
    /// they decide are stamped with the host's `CLOCK_MONOTONIC` now.
    pub fn kgpu_complete(&mut self, host: &mut dyn HostIO, records: &[u8]) -> Result<(), Errno> {
        let was_empty = self.kgpu_parts().0.queue.is_empty();
        self.kgpu_apply_retirements();
        let reading = crate::dri::sync_file::monotonic_now(host);
        let (device, groups) = self.kgpu_parts();
        let now = device.completion_time(reading);
        let result = device.complete(groups, records, now);
        // Each vblank latches the pending commit and retires every
        // process's flips, events and waits (Task 8a). Its time is its age
        // when the host delivered it, before now.
        let vblanks = core::mem::take(&mut self.kgpu_parts().0.vblanks);
        let now_us = u64::try_from(now).unwrap_or(0) / 1000;
        for (applied, age_us) in vblanks {
            let (sec, usec) = crate::dri::vblank_time_elapsed(now_us, u32::try_from(age_us).unwrap_or(u32::MAX));
            crate::dri::retire_kgpu_vblank(host, applied, sec, usec, |visit| self.for_each_process_mut(visit));
        }
        // A retirement may have dropped a BO's last reference, and a latch
        // may have noted display records.
        self.kgpu_apply_bo_events();
        self.kgpu_kick_if_filled(&*host, was_empty);
        result
    }

    /// Copy whole queued records into `out` for the host GPU adapter;
    /// returns the bytes written, 0 once the outbox is empty. The host calls
    /// this until it returns 0, so a drain never kicks.
    pub fn kgpu_drain(&mut self, out: &mut [u8], reading: Result<i64, Errno>) -> usize {
        self.kgpu_parts().0.drain_outbox_at(out, reading)
    }

    /// The GPU hang watchdog at host monotonic time `now_ns`
    /// (`KgpuDevice::watchdog`): -1 idle, 0 hung, `RESTART_TIMED_OUT` when
    /// a restart did not serve in time, else ns until it would be. A hang
    /// is written to the kernel log once, naming the submission, and so is
    /// a restart that timed out.
    pub fn kgpu_watchdog(&mut self, host: &mut dyn HostIO, now_ns: u64) -> i64 {
        let device = self.kgpu_parts().0;
        let oldest = device.oldest_forwarded();
        let answer = device.watchdog(now_ns);
        if answer == RESTART_TIMED_OUT {
            crate::kmsg::klog(
                host,
                crate::kmsg::KlogSite::HostCapabilityUnavailable,
                format_args!(
                    "kgpu: the device restart did not serve within {} s of the reset; the device is down until it is restarted",
                    RESTART_SERVE_TIMEOUT_NS / 1_000_000_000
                ),
            );
        } else if answer == 0 {
            let (context, seqno) = oldest.unwrap_or((0, 0));
            crate::kmsg::klog(
                host,
                crate::kmsg::KlogSite::HostCapabilityUnavailable,
                format_args!(
                    "kgpu: GPU hang: context {context} seqno {seqno} made no progress for {} s; resetting the device",
                    GPU_HANG_TIMEOUT_NS / 1_000_000_000
                ),
            );
        }
        answer
    }

    /// The host's GPU worker is proven gone: lose and release everything
    /// (`KgpuDevice::reset`). Contexts of processes retired since the last
    /// entry are removed after the reset has detached them, so they send
    /// nothing: no executor knows them now.
    ///
    /// Retirement queues nothing for detached contexts, so the outbox stays
    /// empty and there is nothing to kick.
    ///
    /// Returns the restart delay in ms, or -1 to stay down (ruling G6), at
    /// host monotonic time `now_ns`; the host obeys it.
    pub fn kgpu_reset(&mut self, now_ns: u64) -> i32 {
        self.kgpu_follow_backing(now_ns);
        let (device, groups) = self.kgpu_parts();
        let delay = device.reset(groups, now_ns);
        self.kgpu_apply_retirements();
        delay
    }

    /// Tell the GPU device which backing the ledger names for it now
    /// (`KgpuDevice::follow_backing`). Called wherever a group's backing is
    /// created or dropped.
    pub fn kgpu_follow_backing(&mut self, now_ns: u64) {
        let (device, groups) = self.kgpu_parts();
        let current = groups.gpu_storage_resource();
        if device.follow_backing(groups, current, now_ns) {
            self.kgpu_apply_retirements();
        }
    }

    /// Run the memory-group lifetime pass, then let the GPU device follow a
    /// backing the pass dropped.
    pub fn settle_memory_group_lifetimes(&mut self, host: &mut dyn HostIO) {
        self.memory_groups().settle_lifetimes(host);
        let now = crate::wait_park::now_ns(host).ok().and_then(|ns| u64::try_from(ns).ok()).unwrap_or(0);
        self.kgpu_follow_backing(now);
    }

    /// Apply the BO changes, then the display records, noted since the
    /// last entry: BO creations come before the records that show them.
    fn kgpu_apply_bo_events(&mut self) {
        let device = self.kgpu_parts().0;
        device.apply_bo_events();
        device.apply_display_events();
    }

    /// Queue the display records a system call noted, and kick the host,
    /// before the kernel entry that ran the call returns (Rust GPU slice 7
    /// Task 2, blocker B1). The kernel runs this after a channel dispatch
    /// whose entry noted a record (`take_display_noted`, a lock-free flag),
    /// so an ordinary system call pays one relaxed load and no lock.
    ///
    /// WHY: a KMS commit notes its records for "the device's next entry",
    /// which is usually the wake-event drain the host runs after the call
    /// completes. A blocking atomic commit does not complete: it parks its
    /// caller (EAGAIN, `atomic::CommitWait`) until the vblank that
    /// completes its flip, and the host runs no drain for a parked call.
    /// On a display machine that vblank is the GPU worker's, and the GPU
    /// worker starts on the first kick. A program whose only GPU work is
    /// its KMS commits (wlroots' pixman renderer lights the CRTC with a
    /// blocking modeset of a dumb buffer) would then wait for a vblank
    /// that nothing can send. With a running worker the records would wait
    /// for the next completion's entry, one vblank late.
    pub fn kgpu_queue_noted_display(&mut self, host: &dyn HostIO) {
        if !display_noted() {
            return;
        }
        let was_empty = self.kgpu_parts().0.queue.is_empty();
        self.kgpu_apply_bo_events();
        self.kgpu_kick_if_filled(host, was_empty);
    }

    /// A GPU worker's executor is running (`KgpuDevice::executor_ready`).
    /// Kicks the host if that queued the device state for a replacement
    /// executor.
    pub fn kgpu_executor_ready(&mut self, host: &dyn HostIO) {
        let was_empty = self.kgpu_parts().0.queue.is_empty();
        self.kgpu_parts().0.executor_ready();
        self.kgpu_kick_if_filled(host, was_empty);
    }

    /// Whether the host can render (`KgpuDevice::set_renderer_available`).
    /// Kicks as `kgpu_executor_ready` does, which a renderer implies.
    pub fn kgpu_set_renderer(&mut self, host: &dyn HostIO, available: bool) {
        let was_empty = self.kgpu_parts().0.queue.is_empty();
        self.kgpu_parts().0.set_renderer_available(available);
        self.kgpu_kick_if_filled(host, was_empty);
    }

    /// Distinct group-memory frames device pins hold, over every group:
    /// inspection's count of frames a device may still be touching.
    pub fn device_pinned_frames(&mut self) -> usize {
        self.kgpu_parts().1.device_pinned_frames_total()
    }

    /// The host learns of queued records only through this kick, and only
    /// on the empty-to-non-empty edge: until a drain empties the outbox, the
    /// host already owes it a drain.
    fn kgpu_kick_if_filled(&mut self, host: &dyn HostIO, was_empty: bool) {
        if was_empty && !self.kgpu_parts().0.queue.is_empty() {
            host.kgpu_kick();
        }
    }

    /// Re-decide the parked kgpu calls a fired kgpu source concerns, and
    /// destroy the contexts of processes whose image is gone. The kernel
    /// runs this with its other settle passes; decisions reach the guest
    /// through the parking owner's ordinary completion queue, which grouped
    /// tasks publish through `group_completion` like every other park.
    pub fn kgpu_settle(&mut self, host: &dyn HostIO) {
        let was_empty = self.kgpu_parts().0.queue.is_empty();
        self.kgpu_apply_retirements();
        self.kgpu_kick_if_filled(host, was_empty);
        let waiters = crate::wait_park::with(|parks| parks.take_dirty_kgpu_waiters());
        let device = self.kgpu_parts().0;
        for (id, _pid, _tid, park) in waiters {
            if let Some(decided) = device.decide_wait(park.context, park.seqno) {
                let value = decided.map_or_else(|error| -(error as i32), |()| 0);
                crate::wait_park::with(|parks| parks.finish_kgpu_waiter(id, park, value));
            }
        }
    }

    /// Whether this is a kgpu display machine (ruling G1).
    pub fn kgpu_display_attached(&self) -> bool {
        display_attached()
    }

    /// Make this a kgpu display machine, or not (ruling G1). The host sets
    /// it once at init (`kernel_kgpu_set_display`), before any process can
    /// make a GPU BO or a GL context.
    pub fn kgpu_set_display(&mut self, attached: bool) {
        with_shared(|shared| shared.display = attached);
    }

    /// Destroy the contexts of retired processes, and apply the BO changes
    /// noted since the last entry; both queue records, so every kgpu entry
    /// runs this first.
    fn kgpu_apply_retirements(&mut self) {
        self.kgpu_apply_bo_events();
        let pids = take_retired_processes();
        let mut pending = pids.iter();
        while let Some(&pid) = pending.next() {
            if self.kgpu_parts().0.retire_process(pid).is_err() {
                // Out of memory for a destroy record: keep the rest for the
                // next entry rather than losing a destroy.
                for &pid in core::iter::once(&pid).chain(pending) {
                    note_process_retired(pid);
                }
                return;
            }
        }
    }
}

/// The process image `pid` is gone (exit, exec, removal). Called from
/// `wait_park::retire_process`, next to the DRM cleanup, where no process
/// table is in hand; the device destroys that process's contexts at its next
/// entry (every kgpu op and every settle), so no new context of a successor
/// image can be created first.
pub(crate) fn note_process_retired(pid: u32) {
    with_retired(|pids| {
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    });
    // A later image of the pid gets its own refusal diagnostics.
    with_shared(|shared| {
        shared.gl_refused.retain(|&p| p != pid);
        shared.dumb_refused.retain(|&p| p != pid);
    });
}

fn take_retired_processes() -> Vec<u32> {
    with_retired(|pids| {
        if pids.is_empty() {
            Vec::new()
        } else {
            core::mem::take(pids)
        }
    })
}

#[cfg(not(test))]
struct RetiredGlobal(core::cell::UnsafeCell<Vec<u32>>);

#[cfg(not(test))]
// SAFETY: the kernel is entered by one host thread at a time (the same
// serialization `wait_park` relies on), and no reference escapes
// `with_retired`.
unsafe impl Sync for RetiredGlobal {}

#[cfg(not(test))]
static RETIRED: RetiredGlobal = RetiredGlobal(core::cell::UnsafeCell::new(Vec::new()));

// Native unit tests run in parallel; give each its own list, as `wait_park`
// does for its parks.
#[cfg(test)]
std::thread_local! {
    static TEST_RETIRED: core::cell::RefCell<Vec<u32>> = const { core::cell::RefCell::new(Vec::new()) };
}

fn with_retired<R>(f: impl FnOnce(&mut Vec<u32>) -> R) -> R {
    #[cfg(test)]
    {
        return TEST_RETIRED.with(|pids| f(&mut pids.borrow_mut()));
    }
    #[cfg(not(test))]
    f(unsafe { &mut *RETIRED.0.get() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_group::physical::{HostMemory, PhysicalMemory};
    use crate::memory_group::{ImageLayout, MemoryGroupId, MemoryGroupLimits};
    use crate::wait_park::Completion as Decision;
    use alloc::vec;
    use wasm_posix_shared::kgpu::{
        Extent, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, KGPU2_OP_CONTEXT_CREATE as CREATE,
        KGPU2_OP_CONTEXT_DESTROY as DESTROY, KGPU2_OP_SUBMIT as SUBMIT, KGPU2_OP_WAIT as WAIT,
        decode_submission, encode_completion,
    };
    use wasm_posix_shared::memory_group::{ReceiptRecord, TaskAction};
    use wasm_posix_shared::program_extensions::memory_group_v3 as layout;

    mod stream {
        pub use kgpu_stream::{KGPU_STREAM_MAGIC as MAGIC, KGPU_STREAM_MIN_VERSION as MIN_VERSION, KGPU_STREAM_VERSION as VERSION};
    }

    // `bo_tests.rs` uses this module's fixture.
    mod bo_tests {
        include!("bo_tests.rs");

        // `display_tests.rs` uses `bo_tests`'s helpers too.
        mod display_tests {
            include!("display_tests.rs");
        }
    }

    const PAGE: u32 = layout::PAGE_BYTES;
    const STREAM: u32 = PAGE + 0x100;
    const TABLE: u32 = PAGE + 0x1000;
    const DATA: u32 = 2 * PAGE + 0x40;
    /// Where a guest keeps a request's argument struct.
    const ARG: u32 = PAGE + 0x2000;

    #[derive(Debug, PartialEq, Eq)]
    enum HostCall {
        Done(i32),
        Parked,
        Retry,
    }

    struct Fixture<H: HostIO> {
        table: ProcessTable,
        host: H,
        group: MemoryGroupId,
        pid: u32,
        record: ReceiptRecord,
    }

    fn admit<H: HostIO>(
        table: &mut ProcessTable,
        host: &mut H,
        group: MemoryGroupId,
        pid: u32,
    ) -> ReceiptRecord {
        // As a root the host starts in the group: its exec memory group
        // names the group its first image is admitted to.
        let hold = table.memory_groups().hold(group).unwrap();
        table.get_mut(pid).unwrap().exec_memory_group = Some(hold);
        let admission = table.prepare_process_memory_group(group, pid).unwrap();
        table
            .memory_groups()
            .prepare_storage_image(
                admission,
                ImageLayout {
                    initial_pages: 4,
                    maximum_pages: 16,
                    scratch_bytes: PAGE,
                },
                host,
            )
            .unwrap();
        table
            .memory_group_task_action(admission.record(), TaskAction::Start)
            .unwrap();
        table.memory_groups().publish_storage(admission).unwrap();
        admission.record()
    }

    fn grouped() -> Fixture<impl HostIO> {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        table.memory_groups().configure(64, 1).unwrap();
        // The device serves the group created with the GPU attribute.
        let group = table
            .memory_groups()
            .create_owned(crate::memory_group::MemoryGroupAttributes {
                memory_bytes: 64 * crate::memory_group::GRANULE_BYTES,
                maximum_processes: 4,
                maximum_tasks: 8,
                flags: wasm_posix_shared::memgroup::MEMGROUP_GPU,
                mode: 0o700,
                uid: 0,
                gid: 0,
                name: [0; wasm_posix_shared::memgroup::MEMGROUP_NAME_BYTES],
            })
            .unwrap();
        let mut host = crate::exec_control::tests::storage_host();
        table
            .memory_groups()
            .create_storage(group, 1, &mut host)
            .unwrap();
        table.kgpu_follow_backing(0);
        let record = admit(&mut table, &mut host, group, pid);
        table.kgpu_parts().0.set_renderer_available(true);
        let mut f = Fixture {
            table,
            host,
            group,
            pid,
            record,
        };
        f.write_stream(stream::MAGIC, stream::VERSION);
        f
    }

    impl<H: HostIO> Fixture<H> {
        fn request(&mut self, op: i32, arg: &mut [u8]) -> Result<ParkOutcome, Errno> {
            self.table
                .kgpu_request(&mut self.host, self.pid, self.pid, op, arg)
        }

        fn peek(&mut self, addr: u32, len: usize) -> Vec<u8> {
            let (store, admission) = self
                .table
                .memory_groups()
                .storage_owner(self.record)
                .unwrap();
            let memory = HostMemory {
                resource: store.resource(),
                host: &mut self.host,
            };
            let mut out = Vec::new();
            for i in 0..len.div_ceil(4) {
                let word = store
                    .execution_word(&memory, admission, addr + 4 * i as u32)
                    .unwrap();
                out.extend_from_slice(&word.to_le_bytes());
            }
            out.truncate(len);
            out
        }

        fn poke_arg(&mut self, arg: &[u8]) {
            self.poke(ARG, arg);
        }

        fn guest_seqno(&mut self) -> u64 {
            u64::from_le_bytes(self.peek(ARG + 32, 8).try_into().unwrap())
        }

        /// One request 605 as the host transports it: stage the guest's own
        /// argument bytes, dispatch, and on any final answer copy the InOut
        /// argument back to the guest (a failed InOut request is copied back
        /// too). `EAGAIN` is not final: the host keeps the request and
        /// re-executes it from scratch later, publishing nothing.
        fn host_call(&mut self, op: i32) -> HostCall {
            let size = abi::op_arg_size_v2(op).unwrap();
            let mut staged = self.peek(ARG, size);
            match self.request(op, &mut staged) {
                Err(Errno::EAGAIN) => HostCall::Retry,
                Ok(ParkOutcome::Parked(_)) => HostCall::Parked,
                result => {
                    self.poke(ARG, &staged);
                    HostCall::Done(match result {
                        Ok(ParkOutcome::Done(value)) => value,
                        Err(error) => -(error as i32),
                        Ok(ParkOutcome::Parked(_)) => unreachable!(),
                    })
                }
            }
        }

        fn poke(&mut self, addr: u32, bytes: &[u8]) {
            let (store, admission) = self
                .table
                .memory_groups()
                .storage_owner(self.record)
                .unwrap();
            let mut memory = HostMemory {
                resource: store.resource(),
                host: &mut self.host,
            };
            for (i, chunk) in bytes.chunks(4).enumerate() {
                let mut word = [0u8; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                store
                    .write_execution_word(
                        &mut memory,
                        admission,
                        addr + 4 * i as u32,
                        u32::from_le_bytes(word),
                    )
                    .unwrap();
            }
        }

        fn write_stream(&mut self, magic: u32, version: u16) {
            let mut header = [0u8; 16];
            header[0..4].copy_from_slice(&magic.to_le_bytes());
            header[4..6].copy_from_slice(&version.to_le_bytes());
            self.poke(STREAM, &header);
        }

        fn write_buffers(&mut self, buffers: &[abi::KgpuBufferV2]) {
            let mut bytes = Vec::new();
            for b in buffers {
                bytes.extend_from_slice(&b.addr.to_le_bytes());
                bytes.extend_from_slice(&b.len.to_le_bytes());
                bytes.extend_from_slice(&b.access.to_le_bytes());
                bytes.extend_from_slice(&b.fd.to_le_bytes());
                bytes.extend_from_slice(&b.handle.to_le_bytes());
            }
            self.poke(TABLE, &bytes);
        }

        /// Translation computed independently of the device, from the
        /// image's own page table.
        fn extents(&mut self, addr: u32, len: u32) -> Vec<Extent> {
            let (store, admission) = self
                .table
                .memory_groups()
                .storage_owner(self.record)
                .unwrap();
            let root = store.descriptor(admission).unwrap().root;
            let memory = HostMemory {
                resource: store.resource(),
                host: &mut self.host,
            };
            let mut out: Vec<Extent> = Vec::new();
            let mut cursor = addr;
            while cursor < addr + len {
                let within = cursor % PAGE;
                let span = (PAGE - within).min(addr + len - cursor);
                let pte = memory
                    .atomic_load(root + layout::ROOT_HEADER_BYTES + cursor / PAGE * 4)
                    .unwrap();
                let offset = u64::from(pte & 0xffff_0000) + u64::from(within);
                match out.last_mut() {
                    Some(last) if last.offset + u64::from(last.len) == offset => last.len += span,
                    _ => out.push(Extent {
                        offset,
                        len: span,
                        pad: 0,
                    }),
                }
                cursor += span;
            }
            out
        }

        fn pinned(&mut self) -> usize {
            self.table
                .memory_groups()
                .device_pinned_frames(self.group)
                .unwrap()
        }

        fn drain(&mut self) -> Vec<u8> {
            self.drain_at(0)
        }

        /// Drain as the host does at host monotonic time `now_ns`.
        fn drain_at(&mut self, now_ns: u64) -> Vec<u8> {
            let mut out = vec![0u8; OUTBOX_CAPACITY];
            let n = self.table.kgpu_parts().0.drain_outbox(&mut out, now_ns);
            out.truncate(n);
            out
        }

        fn create(&mut self) -> u32 {
            let mut arg = create_arg();
            assert_eq!(self.request(CREATE, &mut arg), Ok(ParkOutcome::Done(0)));
            u32::from_le_bytes(arg[4..8].try_into().unwrap())
        }

        fn submit(&mut self, context: u32, buffers: u32) -> (Result<ParkOutcome, Errno>, u64) {
            let mut arg = submit_arg(context, 16, buffers);
            let result = self.request(SUBMIT, &mut arg);
            (result, u64::from_le_bytes(arg[32..40].try_into().unwrap()))
        }

        fn complete(
            &mut self,
            kind: CompletionKind,
            context: u32,
            seqno: u64,
        ) -> Result<(), Errno> {
            let mut bytes = [0u8; abi::COMPLETION_SIZE];
            encode_completion(
                &mut bytes,
                &Completion {
                    kind,
                    context,
                    seqno,
                    status: 0,
                    aux: 0,
                    time_us: 0,
                },
            )
            .unwrap();
            let result = self.table.kgpu_complete(&mut self.host, &bytes);
            self.table.kgpu_settle(&self.host);
            result
        }
    }

    fn create_arg() -> Vec<u8> {
        vec![0u8; core::mem::size_of::<KgpuContextCreate>()]
    }

    fn submit_arg(context: u32, stream_len: u32, buffers: u32) -> Vec<u8> {
        let mut arg = vec![0u8; core::mem::size_of::<KgpuSubmit>()];
        arg[0..4].copy_from_slice(&context.to_le_bytes());
        arg[8..16].copy_from_slice(&u64::from(STREAM).to_le_bytes());
        arg[16..20].copy_from_slice(&stream_len.to_le_bytes());
        arg[20..24].copy_from_slice(&buffers.to_le_bytes());
        arg[24..32].copy_from_slice(&u64::from(TABLE).to_le_bytes());
        arg
    }

    fn wait_arg(context: u32, seqno: u64, timeout_ns: i64) -> Vec<u8> {
        let mut arg = vec![0u8; core::mem::size_of::<KgpuWait>()];
        arg[0..4].copy_from_slice(&context.to_le_bytes());
        arg[8..16].copy_from_slice(&seqno.to_le_bytes());
        arg[16..24].copy_from_slice(&timeout_ns.to_le_bytes());
        arg
    }

    fn destroy_arg(context: u32) -> Vec<u8> {
        let mut arg = vec![0u8; core::mem::size_of::<KgpuContextDestroy>()];
        arg[0..4].copy_from_slice(&context.to_le_bytes());
        arg
    }

    /// Take the queued wake records; returns how many there were.
    fn wake_events() -> u32 {
        let mut out = [0u8; 256];
        crate::wakeup::drain(&mut out, 32)
    }

    fn decisions() -> Vec<Decision> {
        crate::wait_park::with(|parks| parks.take_completions())
    }

    fn parked(result: Result<ParkOutcome, Errno>) -> u64 {
        match result {
            Ok(ParkOutcome::Parked(generation)) => generation,
            other => panic!("expected a park, got {other:?}"),
        }
    }

    /// Every record in `bytes`, in order, as (kind, context, seqno).
    fn records(bytes: &[u8]) -> Vec<(SubmissionKind, u32, u64)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let view = decode_submission(&bytes[at..]).unwrap();
            out.push((view.header.kind, view.header.context, view.header.seqno));
            at += view.encoded_len;
        }
        out
    }

    #[test]
    fn argument_layouts_match_the_parsers() {
        assert_eq!(offset_of!(KgpuContextCreate, context), 4);
        assert_eq!(offset_of!(KgpuSubmit, stream_addr), 8);
        assert_eq!(offset_of!(KgpuSubmit, buffers_addr), 24);
        assert_eq!(offset_of!(KgpuSubmit, seqno), 32);
        assert_eq!(offset_of!(KgpuWait, timeout_ns), 16);
    }

    #[test]
    fn bad_op_or_size_is_einval() {
        let mut f = grouped();
        let mut arg = create_arg();
        assert_eq!(f.request(0, &mut arg), Err(Errno::EINVAL));
        assert_eq!(f.request(5, &mut arg), Err(Errno::EINVAL));
        assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EINVAL));
        let mut long = vec![0u8; 9];
        assert_eq!(f.request(CREATE, &mut long), Err(Errno::EINVAL));
        assert_eq!(f.request(7, &mut vec![0u8; 16]), Err(Errno::EINVAL));
        // v2's status struct is 16 bytes.
        assert_eq!(f.request(abi::KGPU2_OP_CONTEXT_STATUS, &mut vec![0u8; 8]), Err(Errno::EINVAL));
    }

    #[test]
    fn create_without_renderer_is_enodev() {
        let mut f = grouped();
        f.table.kgpu_parts().0.set_renderer_available(false);
        let mut arg = create_arg();
        assert_eq!(f.request(CREATE, &mut arg), Err(Errno::ENODEV));
        assert!(f.drain().is_empty());
    }

    #[test]
    fn ungrouped_caller_is_eopnotsupp() {
        let mut f = grouped();
        let loner = f.table.create_process().unwrap();
        for (op, mut arg) in [
            (CREATE, create_arg()),
            (DESTROY, destroy_arg(1)),
            (SUBMIT, submit_arg(1, 16, 0)),
            (WAIT, wait_arg(1, 1, 0)),
        ] {
            assert_eq!(
                f.table
                    .kgpu_request(&mut f.host, loner, loner, op, &mut arg),
                Err(Errno::EOPNOTSUPP)
            );
        }
    }

    #[test]
    fn submit_queues_record_with_extents_and_pins() {
        let mut f = grouped();
        let context = f.create();
        f.write_buffers(&[
            abi::KgpuBufferV2::memory(u64::from(DATA), PAGE, KGPU_ACCESS_WRITE),
            abi::KgpuBufferV2::memory(u64::from(STREAM), 64, KGPU_ACCESS_READ),
        ]);
        let (result, first) = f.submit(context, 2);
        assert_eq!(result, Ok(ParkOutcome::Done(0)));
        assert_eq!(first, 1);
        let (result, second) = f.submit(context, 0);
        assert_eq!(result, Ok(ParkOutcome::Done(0)));
        assert_eq!(second, 2);
        // The stream page, and the two pages the data buffer spans.
        assert_eq!(f.pinned(), 3);

        let bytes = f.drain();
        let create = decode_submission(&bytes).unwrap();
        assert_eq!(create.header.kind, SubmissionKind::ContextCreate);
        assert_eq!(create.header.context, context);
        let view = decode_submission(&bytes[create.encoded_len..]).unwrap();
        assert_eq!(
            view.header,
            SubmissionHeader {
                kind: SubmissionKind::Submit,
                context,
                seqno: 1
            }
        );
        let stream = f.extents(STREAM, 16);
        assert_eq!(view.stream_extent_count() as usize, stream.len());
        assert_eq!(view.stream_extent(0), Some(stream[0]));
        assert_eq!(view.buffer_count(), 2);
        let data = view.buffer(0).unwrap();
        assert_eq!(data.access, KGPU_ACCESS_WRITE);
        let expected = f.extents(DATA, PAGE);
        assert_eq!(data.extent_count() as usize, expected.len());
        for (i, extent) in expected.iter().enumerate() {
            assert_eq!(data.extent(i as u32), Some(*extent));
        }
        assert_eq!(data.bo, 0, "guest memory names no BO");
        let read = view.buffer(1).unwrap();
        assert_eq!(read.access, KGPU_ACCESS_READ);
        assert_eq!(read.extent(0), Some(f.extents(STREAM, 64)[0]));
        let rest = &bytes[create.encoded_len + view.encoded_len..];
        assert_eq!(records(rest), vec![(SubmissionKind::Submit, context, 2)]);
        assert!(f.drain().is_empty(), "drained records are gone");
    }

    #[test]
    fn submit_accepts_every_decodable_stream_version() {
        // Programs linked before the last stream version bump still run.
        let mut f = grouped();
        let context = f.create();
        f.drain();
        for version in stream::MIN_VERSION..=stream::VERSION {
            f.write_stream(stream::MAGIC, version);
            assert!(f.submit(context, 0).0.is_ok(), "version {version}");
        }
    }

    #[test]
    fn submit_bad_magic_is_einval() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        f.write_stream(stream::MAGIC ^ 1, stream::VERSION);
        assert_eq!(f.submit(context, 0).0, Err(Errno::EINVAL));
        f.write_stream(stream::MAGIC, stream::VERSION + 1);
        assert_eq!(f.submit(context, 0).0, Err(Errno::EINVAL));
        f.write_stream(stream::MAGIC, stream::MIN_VERSION - 1);
        assert_eq!(f.submit(context, 0).0, Err(Errno::EINVAL));
        // A stream shorter than its header cannot carry one.
        let mut arg = submit_arg(context, 15, 0);
        assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EINVAL));
        assert!(f.drain().is_empty());
        assert_eq!(f.pinned(), 0);
    }

    #[test]
    fn submit_unmapped_buffer_is_efault_and_nothing_queued() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        // Past the image's four initial pages.
        f.write_buffers(&[
            abi::KgpuBufferV2::memory(u64::from(DATA), 64, KGPU_ACCESS_READ),
            abi::KgpuBufferV2::memory(u64::from(8 * PAGE), 64, KGPU_ACCESS_WRITE),
        ]);
        assert_eq!(f.submit(context, 2).0, Err(Errno::EFAULT));
        assert!(f.drain().is_empty());
        assert_eq!(f.pinned(), 0);
        // The failed submission consumed no sequence number.
        assert_eq!(f.submit(context, 1), (Ok(ParkOutcome::Done(0)), 1));
    }

    #[test]
    fn wait_returns_after_retired_completion() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        let generation = parked(f.request(WAIT, &mut wait_arg(context, seqno, -1)));
        assert!(decisions().is_empty());
        assert_eq!(f.pinned(), 1);
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        let done = decisions();
        assert_eq!(done.len(), 1);
        assert_eq!(
            (done[0].generation, done[0].pid, done[0].value),
            (generation, f.pid, 0)
        );
        assert_eq!(f.pinned(), 0, "retirement released the pins");
        // Already retired: answered at once.
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, seqno, -1)),
            Ok(ParkOutcome::Done(0))
        );
    }

    #[test]
    fn wait_zero_timeout_pending_is_etime() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, seqno, 0)),
            Err(Errno::ETIME)
        );
        // A sequence number never submitted on this context can never retire.
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, seqno + 1, -1)),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn a_timed_wait_that_runs_out_is_etime() {
        let mut parks = crate::wait_park::Parks::new();
        let park = KgpuPark {
            device: DEVICE,
            context: 1,
            seqno: 1,
        };
        let generation = parks
            .park(
                1,
                1,
                WaitKind::Kgpu,
                vec![park.source()],
                Some(50),
                Resume::Kgpu(park),
            )
            .unwrap();
        parks.expire(50);
        let done = parks.take_completions();
        assert_eq!(
            (done[0].generation, done[0].value),
            (generation, -(Errno::ETIME as i32))
        );
    }

    #[test]
    fn wait_interrupted_by_signal_is_eintr() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        let generation = parked(f.request(WAIT, &mut wait_arg(context, seqno, -1)));
        f.table
            .get_mut(f.pid)
            .unwrap()
            .raise_signal(wasm_posix_shared::signal::SIGUSR1);
        crate::wait_park::note_signal_generated();
        crate::wait_park::settle_signals(&mut f.table);
        let done = decisions();
        assert_eq!(done.len(), 1);
        assert_eq!(
            (done[0].generation, done[0].value),
            (generation, -(Errno::EINTR as i32))
        );
        assert_eq!(
            done[0].flags,
            wasm_posix_shared::wait_completion_wire::FLAG_SUPPRESS_RESTART
        );
    }

    #[test]
    fn context_lost_fails_waiters_and_submits_with_eio() {
        let mut f = grouped();
        let context = f.create();
        let (_, first) = f.submit(context, 0);
        f.drain();
        let (_, second) = f.submit(context, 0);
        let generation = parked(f.request(WAIT, &mut wait_arg(context, first, -1)));
        f.complete(CompletionKind::ContextLost, context, 0).unwrap();
        let done = decisions();
        assert_eq!(done.len(), 1);
        assert_eq!(
            (done[0].generation, done[0].value),
            (generation, -(Errno::EIO as i32))
        );
        assert_eq!(f.submit(context, 0).0, Err(Errno::EIO));
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, first, -1)),
            Err(Errno::EIO)
        );
        // The undrained submission never reaches the host. R16: the executor
        // never touches a lost context's memory, so the drained one's pin is
        // released by the loss itself.
        assert!(records(&f.drain()).iter().all(|r| r.2 != second));
        assert_eq!(f.pinned(), 0);
        // A later completion for the lost context is ignored: it neither
        // fails the batch nor turns the lost work into success.
        f.complete(CompletionKind::Retired, context, first).unwrap();
        assert_eq!(f.pinned(), 0);
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, first, -1)),
            Err(Errno::EIO)
        );
    }

    #[test]
    fn work_retired_before_a_loss_still_succeeds() {
        let mut f = grouped();
        let context = f.create();
        let (_, first) = f.submit(context, 0);
        let (_, second) = f.submit(context, 0);
        f.drain();
        f.complete(CompletionKind::Retired, context, first).unwrap();
        f.complete(CompletionKind::ContextLost, context, second)
            .unwrap();
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, first, -1)),
            Ok(ParkOutcome::Done(0))
        );
        assert_eq!(
            f.request(WAIT, &mut wait_arg(context, second, -1)),
            Err(Errno::EIO)
        );
    }

    #[test]
    fn a_lost_contexts_destroy_answer_is_inert() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        f.complete(CompletionKind::ContextLost, context, seqno)
            .unwrap();
        assert_eq!(
            f.request(DESTROY, &mut destroy_arg(context)),
            Ok(ParkOutcome::Done(0))
        );
        // The executor keeps a lost entry until its destroy, so the destroy
        // still reaches it, and its seqno-0 Retired answer is accepted.
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, context, 0)]
        );
        f.complete(CompletionKind::Retired, context, 0).unwrap();
        assert_eq!(f.pinned(), 0);
    }

    #[test]
    fn a_loss_after_exit_releases_the_exited_contexts_pins() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        assert!(f.table.get_mut(f.pid).unwrap().record_normal_exit(0));
        f.table.kgpu_settle(&f.host);
        f.drain();
        assert_eq!(f.pinned(), 1);
        // The context is gone from the table; the executor's loss report
        // still names its drained work, which it promises not to touch.
        f.complete(CompletionKind::ContextLost, context, seqno)
            .unwrap();
        assert_eq!(f.pinned(), 0);
    }

    #[test]
    fn reset_loses_every_context_and_releases_everything() {
        let mut f = grouped();
        let first = f.create();
        let second = f.create();
        let (_, drained) = f.submit(first, 0);
        f.drain();
        let (_, queued) = f.submit(second, 0);
        let generation = parked(f.request(WAIT, &mut wait_arg(first, drained, -1)));
        assert_eq!(f.pinned(), 1, "both submissions pin the one stream page");
        wake_events();

        f.table.kgpu_reset(0);
        f.table.kgpu_settle(&f.host);
        let done = decisions();
        assert_eq!(done.len(), 1);
        assert_eq!(
            (done[0].generation, done[0].value),
            (generation, -(Errno::EIO as i32))
        );
        assert!(wake_events() != 0, "a retrying submit re-executes");
        assert_eq!(f.pinned(), 0, "every in-flight submission is unpinned");
        assert!(f.drain().is_empty(), "the outbox is discarded");
        for (context, seqno) in [(first, drained), (second, queued)] {
            assert_eq!(f.submit(context, 0).0, Err(Errno::EIO));
            assert_eq!(
                f.request(WAIT, &mut wait_arg(context, seqno, -1)),
                Err(Errno::EIO)
            );
        }
        // No renderer until the host has started a new executor: a create
        // waits for it (the host retries EAGAIN), as it would through a
        // Linux GPU reset, rather than hearing there is no renderer.
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
        // The new executor never knew the old contexts: destroying one
        // sends it nothing.
        assert_eq!(
            f.request(DESTROY, &mut destroy_arg(first)),
            Ok(ParkOutcome::Done(0))
        );
        assert!(f.drain().is_empty());
        f.table.kgpu_set_renderer(&f.host, true);
        let third = f.create();
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextCreate, third, 0)]
        );
        // Exit cleanup sends a destroy only for the context the new
        // executor knows.
        assert!(f.table.get_mut(f.pid).unwrap().record_normal_exit(0));
        f.table.kgpu_settle(&f.host);
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, third, 0)]
        );
    }

    #[test]
    fn reset_with_queued_exit_destroys_drops_them() {
        let mut f = grouped();
        let context = f.create();
        let (_, _) = f.submit(context, 0);
        f.drain();
        // Exit queues a destroy; the executor dies before it is drained.
        assert!(f.table.get_mut(f.pid).unwrap().record_normal_exit(0));
        f.table.kgpu_settle(&f.host);
        f.table.kgpu_reset(0);
        assert!(f.drain().is_empty());
        assert_eq!(f.pinned(), 0);
    }

    /// Fill the outbox with large submissions until one is refused; returns
    /// how many were accepted.
    fn fill_outbox<H: HostIO>(f: &mut Fixture<H>, context: u32) -> u64 {
        // Large records fill the outbox in a few hundred submissions.
        let buffers = vec![
            abi::KgpuBufferV2::memory(u64::from(DATA), 64, KGPU_ACCESS_READ);
            abi::KGPU_MAX_BUFFERS as usize
        ];
        f.write_buffers(&buffers);
        let mut accepted = 0;
        loop {
            match f.submit(context, abi::KGPU_MAX_BUFFERS) {
                (Ok(ParkOutcome::Done(0)), seqno) => {
                    accepted += 1;
                    assert_eq!(seqno, accepted);
                    assert!(accepted < 1000, "the outbox never filled");
                }
                (Err(Errno::EAGAIN), _) => return accepted,
                other => panic!("unexpected submit result {other:?}"),
            }
        }
    }

    fn nonblock(mut arg: Vec<u8>) -> Vec<u8> {
        arg[4..8].copy_from_slice(&abi::KGPU_SUBMIT_NONBLOCK.to_le_bytes());
        arg
    }

    #[test]
    fn nonblock_submit_answers_eagain_where_it_would_park() {
        // M5/K6: with KGPU_SUBMIT_NONBLOCK a submit that would park for
        // outbox room answers EAGAIN as its final answer: nothing
        // committed, no EINTR for a pending caught signal (a non-blocking
        // call does not wait, so nothing interrupts it), and the decision
        // reported for the host so it completes the call.
        use crate::signal::{SignalAction, SignalHandler};
        use wasm_posix_shared::signal::SIGUSR1;
        let mut f = grouped();
        let context = f.create();
        assert!(!crate::wait_park::take_eagain_final(), "a commit is not final EAGAIN");
        let accepted = fill_outbox(&mut f, context);
        assert!(!crate::wait_park::take_eagain_final(), "a blocking submit's EAGAIN is a park");
        let pinned = f.pinned();
        let mut arg = nonblock(submit_arg(context, 16, abi::KGPU_MAX_BUFFERS));
        assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EAGAIN));
        assert!(crate::wait_park::take_eagain_final());
        assert!(!crate::wait_park::take_eagain_final(), "taken once");
        assert_eq!((u64_at(&arg, 32), f.pinned()), (0, pinned), "nothing committed");
        let pid = f.pid;
        let proc = f.table.get_mut(pid).unwrap();
        proc.signals
            .set_action(SIGUSR1, SignalAction { handler: SignalHandler::Handler(1), ..SignalAction::default() })
            .unwrap();
        proc.raise_signal(SIGUSR1);
        let mut arg = nonblock(submit_arg(context, 16, abi::KGPU_MAX_BUFFERS));
        assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EAGAIN), "not EINTR");
        assert!(crate::wait_park::take_eagain_final());
        // Without the flag the same submit is a park, which the signal ends.
        let mut arg = submit_arg(context, 16, abi::KGPU_MAX_BUFFERS);
        assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EINTR));
        assert!(!crate::wait_park::take_eagain_final());
        // Once a drain frees room it commits like any submit.
        f.drain();
        let mut arg = nonblock(submit_arg(context, 16, abi::KGPU_MAX_BUFFERS));
        assert_eq!(f.request(SUBMIT, &mut arg), Ok(ParkOutcome::Done(0)));
        assert_eq!(u64_at(&arg, 32), accepted + 1);
        assert!(!crate::wait_park::take_eagain_final());
    }

    #[test]
    fn submit_flags_other_than_nonblock_are_einval() {
        let mut f = grouped();
        let context = f.create();
        for bit in 1..32 {
            let mut arg = submit_arg(context, 16, 0);
            arg[4..8].copy_from_slice(&(1u32 << bit).to_le_bytes());
            assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EINVAL), "flag bit {bit}");
        }
        let mut arg = nonblock(submit_arg(context, 16, 0));
        assert_eq!(f.request(SUBMIT, &mut arg), Ok(ParkOutcome::Done(0)));
    }

    #[test]
    fn outbox_full_refuses_submit_without_committing() {
        // R13: the submitter "parks" in the host's generic blocking retry.
        // The refused attempt commits nothing; the host re-executes the
        // request from the guest's own bytes after a drain, and only the
        // committing execution's output reaches the guest.
        let mut f = grouped();
        let context = f.create();
        let accepted = fill_outbox(&mut f, context);
        let pinned = f.pinned();
        wake_events();

        f.poke_arg(&submit_arg(context, 16, abi::KGPU_MAX_BUFFERS));
        assert_eq!(f.host_call(SUBMIT), HostCall::Retry);
        assert_eq!(f.pinned(), pinned, "a refused submission pins nothing");
        assert_eq!(f.guest_seqno(), 0, "nothing is published to the guest");

        let first = f.drain();
        assert_eq!(records(&first).last().unwrap().2, accepted);
        assert!(wake_events() != 0, "the drain asks hosts to retry");
        assert_eq!(f.host_call(SUBMIT), HostCall::Done(0));
        assert_eq!(
            f.guest_seqno(),
            accepted + 1,
            "no sequence number was spent"
        );
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::Submit, context, accepted + 1)]
        );
        // A caught signal while the host waits to retry is the host's EINTR,
        // with nothing to undo in the kernel.
    }

    #[test]
    fn a_retried_submit_whose_context_is_lost_answers_eio() {
        let mut f = grouped();
        let context = f.create();
        fill_outbox(&mut f, context);
        f.poke_arg(&submit_arg(context, 16, abi::KGPU_MAX_BUFFERS));
        assert_eq!(f.host_call(SUBMIT), HostCall::Retry);
        wake_events();
        f.complete(CompletionKind::ContextLost, context, 0).unwrap();
        assert!(wake_events() != 0, "the loss asks hosts to retry");
        assert_eq!(f.host_call(SUBMIT), HostCall::Done(-(Errno::EIO as i32)));
        assert_eq!(f.guest_seqno(), 0);
        // Every undrained submission of the lost context was unpinned.
        assert_eq!(f.pinned(), 0);
    }

    #[test]
    fn create_and_destroy_with_a_full_outbox_commit_nothing() {
        let mut f = grouped();
        let context = f.create();
        fill_outbox(&mut f, context);
        // Top up the room the large records left with header-sized records.
        let mut created = 0;
        let refused = loop {
            let mut arg = create_arg();
            match f.request(CREATE, &mut arg) {
                Ok(ParkOutcome::Done(0)) => created += 1,
                other => break (other, arg),
            }
            assert!(created < 100, "the outbox never filled");
        };
        assert_eq!(refused.0, Err(Errno::EAGAIN));
        assert_eq!(refused.1, create_arg(), "a refused create allocates no id");
        assert_eq!(
            f.request(DESTROY, &mut destroy_arg(context)),
            Err(Errno::EAGAIN)
        );
        f.drain();
        assert_eq!(
            f.request(DESTROY, &mut destroy_arg(context)),
            Ok(ParkOutcome::Done(0))
        );
    }

    #[test]
    fn exit_with_inflight_keeps_pins_until_retired() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        assert!(f.table.get_mut(f.pid).unwrap().record_normal_exit(0));
        f.table.kgpu_settle(&f.host);
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, context, 0)]
        );
        assert_eq!(f.pinned(), 1, "the executor may still be using the frames");
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        assert_eq!(f.pinned(), 0);
    }

    #[test]
    fn exec_destroys_the_old_images_contexts() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        // Exec keeps the pid; its parks and contexts belong to the old image.
        crate::wait_park::retire_process(f.pid);
        let mut arg = destroy_arg(context);
        assert_eq!(f.request(DESTROY, &mut arg), Err(Errno::ENOENT));
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, context, 0)]
        );
        assert_ne!(f.create(), context, "context ids are never reused");
    }

    #[test]
    fn destroy_by_non_owner_is_eperm() {
        let mut f = grouped();
        let context = f.create();
        let other = f.table.create_process().unwrap();
        admit(&mut f.table, &mut f.host, f.group, other);
        let mut arg = destroy_arg(context);
        assert_eq!(
            f.table
                .kgpu_request(&mut f.host, other, other, DESTROY, &mut arg),
            Err(Errno::EPERM)
        );
        f.drain();
        assert_eq!(f.request(DESTROY, &mut arg), Ok(ParkOutcome::Done(0)));
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, context, 0)]
        );
        assert_eq!(f.request(DESTROY, &mut arg), Err(Errno::ENOENT));
    }

    #[test]
    fn completion_records_are_validated_before_any_applies() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        // Not drained yet: the host cannot have retired it.
        assert_eq!(
            f.complete(CompletionKind::Retired, context, seqno),
            Err(Errno::EINVAL)
        );
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        // R4: a ContextReady is a no-op acknowledgement.
        f.complete(CompletionKind::ContextReady, context, 0)
            .unwrap();
        // A valid record followed by one naming an unassigned seqno: the
        // batch is refused whole, so the valid retirement does not apply.
        let mut batch = [0u8; 2 * abi::COMPLETION_SIZE];
        for (bytes, seqno) in batch
            .chunks_exact_mut(abi::COMPLETION_SIZE)
            .zip([seqno, seqno + 1])
        {
            encode_completion(
                bytes,
                &Completion {
                    kind: CompletionKind::Retired,
                    context,
                    seqno,
                    status: 0,
                    aux: 0,
                    time_us: 0,
                },
            )
            .unwrap();
        }
        assert_eq!(f.table.kgpu_complete(&mut f.host, &batch), Err(Errno::EINVAL));
        assert_eq!(f.pinned(), 1, "no record of the batch applied");
        assert_eq!(
            f.table.kgpu_complete(&mut f.host, &[0u8; abi::COMPLETION_SIZE - 1]),
            Err(Errno::EINVAL),
            "a partial record"
        );
    }

    #[test]
    fn a_malformed_completion_batch_loses_every_context() {
        let mut f = grouped();
        let first = f.create();
        let second = f.create();
        let (_, seqno) = f.submit(first, 0);
        f.drain();
        assert_eq!(
            f.table
                .kgpu_complete(&mut f.host, &[0u8; abi::COMPLETION_SIZE - 1]),
            Err(Errno::EINVAL)
        );
        f.table.kgpu_settle(&f.host);
        for context in [first, second] {
            assert_eq!(
                f.submit(context, 0).0,
                Err(Errno::EIO),
                "context {context} is lost"
            );
        }
        let mut arg = wait_arg(first, seqno, -1);
        assert_eq!(f.request(WAIT, &mut arg), Err(Errno::EIO));
        // Unlike an executor's own ContextLost, this loss is the kernel's
        // conclusion that the adapter is out of step, so nothing promises
        // the executor has stopped: drained work stays pinned until it is
        // retired or the host resets the device.
        assert_eq!(f.pinned(), 1);
        f.complete(CompletionKind::Retired, first, seqno).unwrap();
        assert_eq!(f.pinned(), 0);
    }

    /// Protocol 2's 32-byte completion: `aux` and `time_us` travel with a
    /// `Retired` and change nothing the kernel decides.
    #[test]
    fn completion_v2_round_trips() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        let completion = Completion {
            kind: CompletionKind::Retired,
            context,
            seqno,
            status: 0,
            aux: 3,
            time_us: 1 << 40,
        };
        let mut bytes = [0u8; abi::COMPLETION_SIZE];
        assert_eq!(encode_completion(&mut bytes, &completion), Ok(32));
        assert_eq!(abi::decode_completion(&bytes), Ok(completion));
        assert_eq!(f.table.kgpu_complete(&mut f.host, &bytes), Ok(()));
        f.table.kgpu_settle(&f.host);
        assert_eq!(f.pinned(), 0);
        let mut arg = wait_arg(context, seqno, 0);
        assert_eq!(f.request(WAIT, &mut arg), Ok(ParkOutcome::Done(0)));
        // A protocol 1 (24-byte) completion is not a whole record.
        assert_eq!(
            f.table.kgpu_complete(&mut f.host, &bytes[..24]),
            Err(Errno::EINVAL)
        );
    }

    /// A completion kind the protocol does not define means the adapter is
    /// out of step: the batch faults the device, losing every context.
    #[test]
    fn unknown_completion_kind_faults_device() {
        let mut f = grouped();
        let first = f.create();
        let second = f.create();
        let (_, seqno) = f.submit(first, 0);
        f.drain();
        let mut bytes = [0u8; abi::COMPLETION_SIZE];
        bytes[0] = 9;
        assert_eq!(f.table.kgpu_complete(&mut f.host, &bytes), Err(Errno::EINVAL));
        f.table.kgpu_settle(&f.host);
        for context in [first, second] {
            assert_eq!(f.submit(context, 0).0, Err(Errno::EIO), "context {context}");
        }
        let mut arg = wait_arg(first, seqno, -1);
        assert_eq!(f.request(WAIT, &mut arg), Err(Errno::EIO));
    }

    /// `Vblank` is a protocol 2 kind, but no display record exists before
    /// Task 8a, so a vblank answers nothing the kernel sent: until then it
    /// is refused like an unknown kind.
    #[test]
    fn vblank_before_display_records_faults_device() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        assert_eq!(
            f.complete(CompletionKind::Vblank, context, 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(f.submit(context, 0).0, Err(Errno::EIO));
    }

    /// The executor answers a destroy at once but retires the context's
    /// last batch only when its fence signals (Task 1): that later
    /// `Retired` must still release the destroyed context's pins.
    #[test]
    fn retire_after_destroy_unpins() {
        let mut f = grouped();
        let context = f.create();
        let (_, seqno) = f.submit(context, 0);
        f.drain();
        assert_eq!(
            f.request(DESTROY, &mut destroy_arg(context)),
            Ok(ParkOutcome::Done(0))
        );
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, context, 0)]
        );
        f.complete(CompletionKind::Retired, context, 0).unwrap();
        assert_eq!(f.pinned(), 1, "the batch is still on the GPU");
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        assert_eq!(f.pinned(), 0);
        assert_eq!(f.table.device_pinned_frames(), 0);
    }

    #[test]
    fn the_host_is_kicked_once_when_the_outbox_turns_nonempty() {
        use crate::exec_control::tests::take_kgpu_kicks;
        let mut f = grouped();
        take_kgpu_kicks();
        let context = f.create();
        assert_eq!(take_kgpu_kicks(), 1, "the first record kicks");
        let (result, _) = f.submit(context, 0);
        assert_eq!(result, Ok(ParkOutcome::Done(0)));
        assert_eq!(
            take_kgpu_kicks(),
            0,
            "a non-empty outbox is not kicked again"
        );
        assert!(!f.drain().is_empty());
        assert_eq!(take_kgpu_kicks(), 0, "draining never kicks");
        let (_, seqno) = f.submit(context, 0);
        assert_eq!(take_kgpu_kicks(), 1, "an emptied outbox kicks again");
        f.drain();
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        assert_eq!(take_kgpu_kicks(), 0, "a completion queues nothing");
        // Exit cleanup queues its destroy from the settle pass.
        assert!(f.table.get_mut(f.pid).unwrap().record_normal_exit(0));
        f.table.kgpu_settle(&f.host);
        assert_eq!(take_kgpu_kicks(), 1, "a cleanup record kicks");
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextDestroy, context, 0)]
        );
    }

    // ---- kandelo.kgpu.v2 (slice 5 Task 4, rulings G6 and G7) ----

    fn status_arg(context: u32) -> Vec<u8> {
        let mut arg = vec![0u8; core::mem::size_of::<abi::KgpuContextStatus>()];
        arg[0..4].copy_from_slice(&context.to_le_bytes());
        arg
    }

    impl<H: HostIO> Fixture<H> {
        /// `KGPU2_OP_CONTEXT_STATUS`: (status, reset).
        fn status(&mut self, context: u32) -> Result<(i32, u32), Errno> {
            let mut arg = status_arg(context);
            self.request(abi::KGPU2_OP_CONTEXT_STATUS, &mut arg)?;
            Ok((
                i32::from_le_bytes(arg[8..12].try_into().unwrap()),
                u32_at(&arg, 12),
            ))
        }

        fn lose_with(&mut self, context: u32, status: i32) {
            let mut bytes = [0u8; abi::COMPLETION_SIZE];
            encode_completion(
                &mut bytes,
                &Completion {
                    kind: CompletionKind::ContextLost,
                    context,
                    seqno: 0,
                    status,
                    aux: 0,
                    time_us: 0,
                },
            )
            .unwrap();
            self.table.kgpu_complete(&mut self.host, &bytes).unwrap();
            self.table.kgpu_settle(&self.host);
        }
    }

    const EPROTO: i32 = -(Errno::EPROTO as i32);
    const EIO: i32 = -(Errno::EIO as i32);
    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn context_status_reports_executor_errno() {
        let mut f = grouped();
        let faulted = f.create();
        let lost = f.create();
        let live = f.create();
        f.drain();
        assert_eq!(f.status(live), Ok((0, abi::KGPU_RESET_NONE)));
        // The executor's own errno, and the class it implies: a refusal of
        // the context's own call is its fault; a lost renderer is no one's.
        f.lose_with(faulted, EPROTO);
        f.lose_with(lost, EIO);
        assert_eq!(f.status(faulted), Ok((EPROTO, abi::KGPU_RESET_GUILTY)));
        assert_eq!(f.status(lost), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
        assert_eq!(f.status(live), Ok((0, abi::KGPU_RESET_NONE)));
        // Destroyed, never created, or a nonzero flag.
        f.request(DESTROY, &mut destroy_arg(faulted)).unwrap();
        f.drain();
        assert_eq!(f.status(faulted), Err(Errno::ENOENT));
        assert_eq!(f.status(999), Err(Errno::ENOENT));
        let mut flagged = status_arg(live);
        flagged[4] = 1;
        assert_eq!(
            f.request(abi::KGPU2_OP_CONTEXT_STATUS, &mut flagged),
            Err(Errno::EINVAL)
        );
        // Status is a model answer: it queues nothing for the executor.
        assert!(f.drain().is_empty());
    }

    #[test]
    fn a_kernel_fault_and_a_second_report_keep_the_first_status() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        // A malformed batch: the kernel's own conclusion, a device fault.
        assert_eq!(
            f.table.kgpu_complete(&mut f.host, &[0u8; 3]),
            Err(Errno::EINVAL)
        );
        assert_eq!(f.status(context), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
        // The executor's later report of the same loss changes nothing.
        f.lose_with(context, EPROTO);
        assert_eq!(f.status(context), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
    }

    #[test]
    fn reset_status_unknown_after_device_reset() {
        let mut f = grouped();
        let guilty = f.create();
        let idle = f.create();
        f.drain();
        f.lose_with(guilty, EPROTO);
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        assert_eq!(f.status(idle), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
        // A context the executor had already faulted keeps its own cause.
        assert_eq!(f.status(guilty), Ok((EPROTO, abi::KGPU_RESET_GUILTY)));
    }

    #[test]
    fn create_during_a_restart_waits_for_the_new_executor() {
        // Slice 7 Task 3 (the reset spec's black desktop): wlroots makes its
        // new renderer at once when it reads the reset, which can be inside
        // the restart window. ENODEV there said the machine has no renderer,
        // so Sway's re-creation failed for good ("Unable to create
        // renderer") and the desktop stayed black. A create while the
        // kernel has scheduled a restart parks (EAGAIN, retried by the host)
        // until the new executor serves, and fails with ENODEV only once the
        // kernel keeps the device down.
        let mut f = grouped();
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        f.table.kgpu_settle(&f.host);
        wake_events();
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
        f.table.kgpu_set_renderer(&f.host, true);
        assert!(wake_events() != 0, "the parked create re-executes");
        let context = f.create();
        assert!(records(&f.drain()).contains(&(SubmissionKind::ContextCreate, context, 0)));

        // The third reset in the window restarts; the fourth keeps the
        // device down, and a parked create then learns it has no renderer.
        assert_eq!(f.table.kgpu_reset(SECOND), RESTART_DELAY_MS);
        f.table.kgpu_set_renderer(&f.host, true);
        assert_eq!(f.table.kgpu_reset(2 * SECOND), RESTART_DELAY_MS);
        f.table.kgpu_settle(&f.host);
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
        wake_events();
        assert_eq!(f.table.kgpu_reset(3 * SECOND), -1);
        assert!(wake_events() != 0, "the parked create re-executes");
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
        // A display-only executor (no WebGL 2) ends a restart too.
        let mut f = grouped();
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        f.table.kgpu_executor_ready(&f.host);
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
    }

    #[test]
    fn the_device_follows_the_backing_of_the_group_that_has_the_gpu() {
        // The executor addresses one backing: the storage of the group
        // created with the GPU attribute. When that group ends and another
        // is created, the kernel sequences the handoff, so the next group's
        // first context is never created on the executor of the last one.
        let mut f = grouped();
        f.create();
        f.drain();
        let (device, groups) = f.table.kgpu_parts();
        let backing = groups.gpu_storage_resource();
        assert!(backing.is_some());
        assert!(!device.follow_backing(groups, backing, 0), "nothing changed");

        // The backing ends (the ledger's answer is given directly; the
        // fixture's group is still there to make requests with). The
        // executor is detached at once and a restart is pending, so a
        // create waits instead of reaching the old executor.
        assert!(device.follow_backing(groups, None, SECOND));
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
        // No group has the GPU, so there is no restart to bound yet.
        let (device, groups) = f.table.kgpu_parts();
        assert_eq!(device.watchdog(100 * SECOND), -1);
        // The host reports the old executor gone. Nothing restarts.
        assert_eq!(device.reset(groups, 2 * SECOND), RESTART_AWAITS_BACKING);
        assert_eq!(device.watchdog(100 * SECOND), -1);

        // A group with the GPU gets its backing: the restart's bound starts
        // then, and the new executor ends the restart.
        assert!(!device.follow_backing(groups, backing, 200 * SECOND));
        assert!(device.watchdog(200 * SECOND) > 0);
        f.table.kgpu_set_renderer(&f.host, true);
        f.create();
        f.drain();

        // The next backing can appear before the host has reported the old
        // executor gone. That report then starts the new executor at once.
        let (device, groups) = f.table.kgpu_parts();
        assert!(device.follow_backing(groups, None, 300 * SECOND));
        assert!(!device.follow_backing(groups, Some(u64::MAX), 300 * SECOND));
        assert_eq!(device.reset(groups, 300 * SECOND), 0);

        // None of this was a fault: the restart limit has counted nothing.
        for at in 0..RESTART_LIMIT as u64 {
            assert_eq!(device.reset(groups, 301 * SECOND + at), RESTART_DELAY_MS);
        }
        assert_eq!(device.reset(groups, 302 * SECOND), -1);

        // A reset with no group at all (a display machine before its first
        // GPU group) waits for one too, and is not counted.
        let mut table = ProcessTable::new();
        assert_eq!(table.kgpu_reset(0), RESTART_AWAITS_BACKING);

        // A fault's restart is scheduled when the backing ends: the restart
        // waits for a backing, and one that appears restarts its bound.
        let mut f = grouped();
        let (device, groups) = f.table.kgpu_parts();
        let backing = groups.gpu_storage_resource();
        device.follow_backing(groups, backing, 0);
        assert_eq!(device.reset(groups, SECOND), RESTART_DELAY_MS);
        assert!(!device.follow_backing(groups, None, 2 * SECOND), "already detached");
        assert_eq!(device.watchdog(50 * SECOND), -1);
        assert!(!device.follow_backing(groups, backing, 3 * SECOND));
        assert!(device.watchdog(3 * SECOND) > 0);
        // The fault was counted; the backing's coming and going was not.
        f.table.kgpu_set_renderer(&f.host, true);
        let (device, groups) = f.table.kgpu_parts();
        assert_eq!(device.reset(groups, 4 * SECOND), RESTART_DELAY_MS);
        assert_eq!(device.reset(groups, 5 * SECOND), RESTART_DELAY_MS);
        assert_eq!(device.reset(groups, 6 * SECOND), -1);
        // A device kept down stays down whatever its backing does.
        assert!(!device.follow_backing(groups, None, 7 * SECOND));
        assert!(!device.follow_backing(groups, backing, 8 * SECOND));
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
    }

    #[test]
    fn groups_that_end_before_their_executor_serves_are_not_faults() {
        // Programs that exit within milliseconds end their group while its
        // executor is still starting, and the next group can have its
        // backing before the host reports that executor gone. This was
        // counted as a fault, so the fourth such program in a minute kept
        // the device down.
        let mut f = grouped();
        let (device, groups) = f.table.kgpu_parts();
        let backing = groups.gpu_storage_resource();
        device.follow_backing(groups, backing, 0);
        for at in 1..=2 * RESTART_LIMIT as u64 {
            device.follow_backing(groups, None, at * SECOND);
            device.follow_backing(groups, Some(at), at * SECOND);
            assert_eq!(device.reset(groups, at * SECOND), 0, "group {at}");
        }
        // The next executor does fail: that is a fault, the first one.
        for at in 0..RESTART_LIMIT as u64 {
            assert_eq!(device.reset(groups, 20 * SECOND + at), RESTART_DELAY_MS);
        }
        assert_eq!(device.reset(groups, 21 * SECOND), -1);
        // The end of a group does not bring back a device kept down.
        device.follow_backing(groups, None, 22 * SECOND);
        device.follow_backing(groups, backing, 22 * SECOND);
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
    }

    #[test]
    fn a_restart_that_does_not_serve_in_time_takes_the_device_down() {
        // Slice 7 Task 3 ruling T1: the create's wait for a restart is
        // bounded. The host asks the kernel's watchdog while a restart is
        // outstanding; a restart that has not served
        // `RESTART_SERVE_TIMEOUT_NS` after the reset declares the device
        // down (once), and every create still waiting learns it has no
        // renderer. The host obeys: it stops the restart it started.
        let mut f = grouped();
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        f.table.kgpu_settle(&f.host);
        wake_events();
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
        // Asked at once, it names the time left; asked early, again.
        let left = f.table.kgpu_watchdog(&mut f.host, 1);
        assert_eq!(left, i64::try_from(RESTART_SERVE_TIMEOUT_NS - 1).unwrap());
        let half = RESTART_SERVE_TIMEOUT_NS / 2;
        assert_eq!(f.table.kgpu_watchdog(&mut f.host, half), i64::try_from(RESTART_SERVE_TIMEOUT_NS - half).unwrap());
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN), "still waiting");
        assert_eq!(wake_events(), 0, "nothing decided yet");
        // At the bound: down, said once, and the waiter re-executes.
        assert_eq!(f.table.kgpu_watchdog(&mut f.host, RESTART_SERVE_TIMEOUT_NS), RESTART_TIMED_OUT);
        assert!(wake_events() != 0, "the parked create re-executes");
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
        assert_eq!(f.table.kgpu_watchdog(&mut f.host, RESTART_SERVE_TIMEOUT_NS + 1), -1);
        // The embedder's restart brings it back, with the device state.
        f.table.kgpu_set_renderer(&f.host, true);
        let context = f.create();
        assert!(records(&f.drain()).contains(&(SubmissionKind::ContextCreate, context, 0)));
    }

    #[test]
    fn a_host_stall_restarts_the_restart_timeout() {
        // As the hang watchdog (Task 6 review I1): a call well past the
        // time the kernel asked for says the host was stalled (a frozen or
        // throttled tab), not that the restart failed, so the bound starts
        // again from that call.
        let mut f = grouped();
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        assert!(f.table.kgpu_watchdog(&mut f.host, 0) > 0);
        let late = RESTART_SERVE_TIMEOUT_NS + WATCHDOG_STALL_SLACK_NS + 1;
        assert_eq!(f.table.kgpu_watchdog(&mut f.host, late), i64::try_from(RESTART_SERVE_TIMEOUT_NS).unwrap());
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
        assert_eq!(f.table.kgpu_watchdog(&mut f.host, late + RESTART_SERVE_TIMEOUT_NS), RESTART_TIMED_OUT);
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
        // A restart that serves in time ends the watch: the hang watchdog
        // answers again (nothing forwarded: idle).
        let mut f = grouped();
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        assert!(f.table.kgpu_watchdog(&mut f.host, 0) > 0);
        f.table.kgpu_set_renderer(&f.host, true);
        assert_eq!(f.table.kgpu_watchdog(&mut f.host, RESTART_SERVE_TIMEOUT_NS), -1);
        f.create();
    }

    #[test]
    fn a_caught_signal_ends_a_create_waiting_for_a_restart_with_eintr() {
        // Ruling T1: the wait is interruptible, as the ioctl's other parks
        // are (`interrupt_host_park`): EINTR while a caught signal is
        // pending, nothing allocated; the driver delivers it and re-issues
        // the create, which waits again. A blocked signal leaves the wait.
        use crate::signal::{SignalAction, SignalHandler};
        use wasm_posix_shared::signal::SIGUSR1;
        let mut f = grouped();
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        let pid = f.pid;
        let proc = f.table.get_mut(pid).unwrap();
        proc.signals
            .set_action(SIGUSR1, SignalAction { handler: SignalHandler::Handler(1), ..SignalAction::default() })
            .unwrap();
        proc.set_blocked_for(pid, crate::signal::sig_bit(SIGUSR1));
        proc.raise_signal(SIGUSR1);
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN), "blocked");
        f.table.get_mut(pid).unwrap().set_blocked_for(pid, 0);
        let mut arg = create_arg();
        assert_eq!(f.request(CREATE, &mut arg), Err(Errno::EINTR));
        assert_eq!(arg, create_arg(), "an interrupted create allocates no id");
        let (proc, locks) = f.table.task_and_advisory_locks(pid, pid).unwrap();
        let delivered = crate::signal::dequeue_caught_signal_for_task(proc, locks, &mut f.host, pid).unwrap();
        assert_eq!(delivered.map(|signal| signal.signum), Some(SIGUSR1));
        assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN), "re-issued, it waits again");
        f.table.kgpu_set_renderer(&f.host, true);
        assert_eq!(f.request(CREATE, &mut create_arg()), Ok(ParkOutcome::Done(0)));
    }

    #[test]
    fn restart_policy_backs_off_after_three_resets() {
        let mut f = grouped();
        // At most three resets in any trailing 60 s restart after 100 ms.
        for at in [0, 1, 2] {
            assert_eq!(f.table.kgpu_reset(at * SECOND), 100, "reset at {at} s");
        }
        // A fourth inside the window stays down: a crash-looping renderer
        // must not churn.
        assert_eq!(f.table.kgpu_reset(3 * SECOND), -1);
        assert_eq!(f.table.kgpu_reset(59 * SECOND), -1);
        // Once the window has passed the earlier resets, it restarts again.
        assert_eq!(f.table.kgpu_reset(120 * SECOND), 100);
        assert_eq!(RESTART_LIMIT, 3);
        assert_eq!(RESTART_WINDOW_NS, 60 * SECOND);

        // The window is the trailing 60 s, exclusive: a reset exactly 60 s
        // after the oldest of three no longer counts it.
        let mut f = grouped();
        for at in [0, 1, 2] {
            assert_eq!(f.table.kgpu_reset(at * SECOND), 100);
        }
        assert_eq!(f.table.kgpu_reset(60 * SECOND), 100);
        let mut f = grouped();
        for at in [0, 1, 2] {
            assert_eq!(f.table.kgpu_reset(at * SECOND), 100);
        }
        assert_eq!(f.table.kgpu_reset(60 * SECOND - 1), -1);

        // Refused resets count too (review M7): three allowed resets, then
        // three refused ones 10 s apart. Counting only the allowed ones, a
        // reset at 75 s would find one in the window and restart; the
        // refused ones keep the crash loop down.
        let mut f = grouped();
        for at in [0, 10, 20] {
            assert_eq!(f.table.kgpu_reset(at * SECOND), 100);
        }
        for at in [30, 40, 50] {
            assert_eq!(f.table.kgpu_reset(at * SECOND), -1);
        }
        assert_eq!(f.table.kgpu_reset(75 * SECOND), -1);
    }

    #[test]
    fn restart_replays_no_context_of_the_dead_executor() {
        let mut f = grouped();
        let old = f.create();
        f.drain();
        assert_eq!(f.table.kgpu_reset(0), 100);
        // The host obeys the delay, starts a new worker, then sets the
        // renderer: the replay (contexts only, until Tasks 6 and 8a)
        // queues nothing, since every old context is lost and detached.
        f.table.kgpu_set_renderer(&f.host, true);
        assert!(f.drain().is_empty());
        assert_eq!(f.status(old), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
        assert_eq!(f.submit(old, 0).0, Err(Errno::EIO));
        let fresh = f.create();
        assert_eq!(
            records(&f.drain()),
            vec![(SubmissionKind::ContextCreate, fresh, 0)]
        );
        assert_eq!(f.status(fresh), Ok((0, abi::KGPU_RESET_NONE)));
    }

    #[test]
    fn v2_bo_entry_names_an_open_file_and_memory_entries_name_none() {
        let mut f = grouped();
        let mut arg = create_arg();
        f.request(abi::KGPU2_OP_CONTEXT_CREATE, &mut arg).unwrap();
        let context = u32_at(&arg, 4);
        f.drain();
        // A BO entry (slice 5 Task 6) of a descriptor that is not open.
        f.write_buffers(&[abi::KgpuBufferV2 {
            addr: 0,
            len: 0,
            access: abi::KGPU_ACCESS_BO | KGPU_ACCESS_READ,
            fd: 3,
            handle: 1,
        }]);
        let mut submit = submit_arg(context, 16, 1);
        assert_eq!(
            f.request(abi::KGPU2_OP_SUBMIT, &mut submit),
            Err(Errno::EBADF)
        );
        assert_eq!(f.pinned(), 0);
        assert!(f.drain().is_empty());
        // A memory entry must say it names no BO.
        f.write_buffers(&[abi::KgpuBufferV2 {
            fd: 0,
            ..abi::KgpuBufferV2::memory(u64::from(DATA), 64, KGPU_ACCESS_WRITE)
        }]);
        assert_eq!(
            f.request(abi::KGPU2_OP_SUBMIT, &mut submit_arg(context, 16, 1)),
            Err(Errno::EINVAL)
        );
        assert_eq!(f.pinned(), 0);
        assert!(f.drain().is_empty());
    }

    // ---- kgpu fences (slice 5 Task 5, ruling G8) ----

    fn export_arg(context: u32, seqno: u64) -> Vec<u8> {
        let mut arg = vec![0u8; core::mem::size_of::<abi::KgpuFenceExport>()];
        arg[0..4].copy_from_slice(&context.to_le_bytes());
        arg[8..16].copy_from_slice(&seqno.to_le_bytes());
        arg
    }

    impl<H: HostIO> Fixture<H> {
        /// `KGPU2_OP_FENCE_EXPORT`: the new `sync_file` descriptor.
        fn export(&mut self, context: u32, seqno: u64) -> Result<i32, Errno> {
            let mut arg = export_arg(context, seqno);
            self.request(abi::KGPU2_OP_FENCE_EXPORT, &mut arg)?;
            Ok(i32::from_le_bytes(arg[16..20].try_into().unwrap()))
        }

        /// The fence the `sync_file` at `fd` holds.
        fn fence_of(&self, fd: i32) -> crate::dri::fence::Fence {
            let proc = self.table.get(self.pid).unwrap();
            crate::dri::sync_file::from_fd(proc, fd)
                .expect("a sync_file")
                .fence()
                .clone()
        }

        /// `poll(2)` readiness of the `sync_file` at `fd`.
        fn readable(&self, fd: i32) -> bool {
            let proc = self.table.get(self.pid).unwrap();
            crate::dri::sync_file::from_fd(proc, fd).unwrap().poll_readable()
        }

        /// One submit and its drain: the executor has the work.
        fn submit_drained(&mut self, context: u32) -> u64 {
            let (result, seqno) = self.submit(context, 0);
            assert_eq!(result, Ok(ParkOutcome::Done(0)));
            self.drain();
            seqno
        }
    }

    use crate::dri::fence::{Status, SwTimeline, Timeline};

    #[test]
    fn kgpu_fence_pending_until_retired() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        let first = f.submit_drained(context);
        let second = f.submit_drained(context);
        let fd1 = f.export(context, first).unwrap();
        let fd2 = f.export(context, second).unwrap();
        let (a, b) = (f.fence_of(fd1), f.fence_of(fd2));
        // Pending until the submission retires: not created signaled, as
        // the D-17 host GL fence on the shared context is.
        assert_eq!(a.status(), Status::Pending);
        assert_eq!(b.status(), Status::Pending);
        // One fence context per kgpu context, its seqnos the submissions'.
        assert_eq!(a.context(), b.context());
        assert_eq!((a.seqno(), b.seqno()), (first, second));
        assert_eq!(a.driver_name(), "kgpu");
        assert_eq!(a.timeline_name(), alloc::format!("kgpu-{context}"));
        // A second export of the same point shares its fence.
        let again = f.export(context, first).unwrap();
        assert!(f.fence_of(again).ptr_eq(&a));
        // Another context's fences are on another fence context.
        let other = f.create();
        f.drain();
        let theirs = f.submit_drained(other);
        let fd3 = f.export(other, theirs).unwrap();
        assert_ne!(f.fence_of(fd3).context(), a.context());
        // Retiring the first signals it, with no error, and not the second.
        crate::dri::fence::take_wake();
        f.complete(CompletionKind::Retired, context, first).unwrap();
        assert!(matches!(a.status(), Status::Signaled { error: 0, .. }));
        assert_eq!(b.status(), Status::Pending);
        assert!(crate::dri::fence::take_wake(), "a signal retries parked pollers");
        // A retirement covers every earlier point of its context.
        f.complete(CompletionKind::Retired, context, second).unwrap();
        assert!(matches!(b.status(), Status::Signaled { error: 0, .. }));
        assert_eq!(f.fence_of(fd3).status(), Status::Pending);
    }

    #[test]
    fn kgpu_fence_errors_on_loss_and_reset() {
        let mut f = grouped();
        let lost = f.create();
        let other = f.create();
        f.drain();
        let done = f.submit_drained(lost);
        let a = f.submit_drained(lost);
        let b = f.submit_drained(other);
        f.complete(CompletionKind::Retired, lost, done).unwrap();
        let (fa, fb) = (f.export(lost, a).unwrap(), f.export(other, b).unwrap());
        // The executor loses one context: its pending fences fail with
        // EIO; the other context's are untouched.
        f.lose_with(lost, EPROTO);
        assert_eq!(f.fence_of(fa).status().get_status(), EIO);
        assert_eq!(f.fence_of(fb).status(), Status::Pending);
        // Work retired before the loss still exports as a success, and a
        // later point of the lost context as a fence failed with EIO.
        let stub = f.export(lost, done).unwrap();
        assert_eq!(f.fence_of(stub).status().get_status(), 1);
        let late = f.export(lost, a).unwrap();
        assert_eq!(f.fence_of(late).status().get_status(), EIO);
        // A device reset fails every pending fence with EIO.
        assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
        assert_eq!(f.fence_of(fb).status().get_status(), EIO);
    }

    #[test]
    fn fence_export_sync_file_polls_ready_after_retire() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        let seqno = f.submit_drained(context);
        let fd = f.export(context, seqno).unwrap();
        // A close-on-exec, read-only sync_file.
        let proc = f.table.get(f.pid).unwrap();
        assert_eq!(
            proc.fd_table.get(fd).unwrap().fd_flags & wasm_posix_shared::fd_flags::FD_CLOEXEC,
            wasm_posix_shared::fd_flags::FD_CLOEXEC
        );
        assert!(!f.readable(fd), "not ready while the GPU has the work");
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        assert!(f.readable(fd), "ready once the submission retired");
        // Export is a model answer: it queues nothing for the executor.
        assert!(f.drain().is_empty());
    }

    #[test]
    fn export_retired_seqno_is_signaled_stub() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        let seqno = f.submit_drained(context);
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        let fd = f.export(context, seqno).unwrap();
        assert!(f.readable(fd));
        assert_eq!(f.fence_of(fd).status().get_status(), 1);
        // Seqno 0 names no work: as a wait on it, it has completed.
        let zero = f.export(context, 0).unwrap();
        assert_eq!(f.fence_of(zero).status().get_status(), 1);
        // A seqno never assigned, or one this context will never reach.
        assert_eq!(f.export(context, seqno + 1), Err(Errno::EINVAL));
        let other = f.create();
        f.drain();
        let theirs = f.submit_drained(other);
        assert_eq!(f.export(context, theirs), Err(Errno::EINVAL));
        // Only the owner exports; a destroyed context is gone; flags and
        // padding must be zero.
        assert_eq!(f.export(999, 1), Err(Errno::ENOENT));
        let mut flagged = export_arg(context, seqno);
        flagged[4] = 1;
        assert_eq!(f.request(abi::KGPU2_OP_FENCE_EXPORT, &mut flagged), Err(Errno::EINVAL));
        let mut padded = export_arg(context, seqno);
        padded[20] = 1;
        assert_eq!(f.request(abi::KGPU2_OP_FENCE_EXPORT, &mut padded), Err(Errno::EINVAL));
    }

    #[test]
    fn merge_kgpu_with_sw_fence_waits_for_both() {
        let mut f = grouped();
        let context = f.create();
        f.drain();
        let seqno = f.submit_drained(context);
        let fd = f.export(context, seqno).unwrap();
        let kgpu = f.fence_of(fd);
        let mut timeline = SwTimeline::new("sw_sync", Timeline::Static("merge"));
        let sw = timeline.create_fence(1, 0);
        let merged = crate::dri::fence::Fence::merge(&[kgpu.clone(), sw.clone()]);
        timeline.inc(1, 5);
        assert_eq!(merged.status(), Status::Pending, "the kgpu point has not retired");
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        assert!(merged.is_signaled());
        // The other order.
        let next = f.submit_drained(context);
        let fd = f.export(context, next).unwrap();
        let kgpu = f.fence_of(fd);
        let sw = timeline.create_fence(2, 0);
        let merged = crate::dri::fence::Fence::merge(&[kgpu, sw]);
        f.complete(CompletionKind::Retired, context, next).unwrap();
        assert_eq!(merged.status(), Status::Pending, "the software point has not signaled");
        timeline.inc(1, 6);
        assert!(merged.is_signaled());
    }
}
