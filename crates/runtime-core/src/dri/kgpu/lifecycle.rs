//! The life of the device's GPU worker.
//!
//! The kernel decides when a worker runs. The host only obeys: it starts and
//! stops the worker a notice names (`KIND_GPU_WORKER`), and answers when that
//! worker serves, and when it is proven gone (`KgpuDevice::worker_event`). Each
//! worker has a generation, so nothing a stopped worker sent is mistaken for
//! its successor's.
//!
//! - A worker starts with the first record the device queues: most machines
//!   never render, and a worker holds a renderer and 16 MiB of memory.
//! - A worker that dies, or that makes no progress, resets the device. The
//!   restart policy (`KgpuDevice::reset`) says when the next one starts, and
//!   a restart that does not serve in time takes the device down.
//! - A worker addresses one backing, that of the group with the GPU. When the
//!   backing ends, so does its worker, and the next waits for a backing.
//! - While no worker serves, the kernel gives the display its vblanks, so
//!   flips, events and out-fences keep completing with nothing shown.

use super::*;
use wasm_posix_shared::device_notice_wire::{
    GPU_WORKER_START, GPU_WORKER_STOP, GpuState, KIND_GPU_STATE, KIND_GPU_WORKER,
};
use wasm_posix_shared::kgpu_host::GpuWorkerState;

/// How long a submission that made no progress in `GPU_HANG_TIMEOUT_NS` gets
/// after the kernel has asked the host for what the worker already wrote. The
/// completion that shows progress may lie in the host's ring, unread.
pub const GPU_HANG_GRACE_NS: u64 = 1_000_000_000;

/// The refresh every mode of the connector declares.
const VBLANK_PERIOD_NS: u64 = 1_000_000_000 / 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Worker {
    None,
    Started { serves: bool },
    /// The host was told to stop it. `resets`: its end resets the device,
    /// unless the device was already taken from it.
    Stopping { resets: bool },
}

pub(super) struct Lifecycle {
    /// The host can run an executor.
    runs: bool,
    /// Its executor has a renderer.
    renders: bool,
    /// The generation of `worker`, or of the last one.
    generation: u32,
    worker: Worker,
    /// When the next worker starts.
    start_at: Option<u64>,
    /// The embedder asked for a restart while a worker was stopping.
    restart_asked: bool,
    /// How many faults have reset the device.
    faults: u32,
    /// The state the embedder was last told.
    told: GpuState,
    /// The host was asked for unread completions, and has until then.
    hang_grace: Option<u64>,
    /// The next vblank of a device that is down. 0: its schedule starts with
    /// the next look at the clock.
    vblank_due: Option<u64>,
    /// An order was queued that the host has not been kicked for.
    ordered: bool,
}

impl Lifecycle {
    pub(super) const fn new() -> Self {
        Self {
            runs: false,
            renders: false,
            generation: 0,
            worker: Worker::None,
            start_at: None,
            restart_asked: false,
            faults: 0,
            told: GpuState::Up,
            hang_grace: None,
            vblank_due: None,
            ordered: false,
        }
    }
}

/// What a look at the clock found, for the kernel log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overdue {
    Hang { context: u32, seqno: u64 },
    Restart,
}

/// Whether a deadline that is `due` has passed at `now`, or `Err` if the look
/// comes so late that the host itself was stalled (`WATCHDOG_STALL_SLACK_NS`).
fn overdue(due: u64, now: u64) -> Result<bool, ()> {
    if now > due.saturating_add(WATCHDOG_STALL_SLACK_NS) { Err(()) } else { Ok(now >= due) }
}

impl KgpuDevice {
    /// What the host can run. Without an executor the device is down for good,
    /// so the kernel keeps the display's time.
    pub fn attach(&mut self, groups: &mut MemoryGroups, runs: bool, renders: bool) {
        self.life.runs = runs;
        self.life.renders = runs && renders;
        self.renderer_available = self.life.renders;
        if !runs {
            self.detach_executor(groups, 0, false);
        }
    }

    /// Whether `generation` is the worker that serves, or is being started: the
    /// only one that may take records or answer them.
    pub fn is_worker(&self, generation: u32) -> bool {
        self.life.generation == generation && matches!(self.life.worker, Worker::Started { .. })
    }

    /// The backing the worker addresses.
    pub fn backing(&self) -> Option<u64> {
        self.backing
    }

    fn order(&mut self, order: i32) {
        crate::device_notice::push(KIND_GPU_WORKER, self.life.generation, order);
        self.life.ordered = true;
    }

    /// Whether the host must be kicked for an order.
    pub(super) fn take_ordered(&mut self) -> bool {
        core::mem::replace(&mut self.life.ordered, false)
    }

    fn tell(&mut self, state: GpuState) {
        self.life.told = state;
        crate::device_notice::push(KIND_GPU_STATE, self.life.faults, state as i32);
        self.life.ordered = true;
    }

    fn start(&mut self) {
        self.life.start_at = None;
        self.backing_handoff = false;
        self.life.generation = self.life.generation.wrapping_add(1);
        self.life.worker = Worker::Started { serves: false };
        self.order(GPU_WORKER_START);
    }

    fn start_in(&mut self, delay_ns: u64, now_ns: u64) {
        if delay_ns == 0 {
            return self.start();
        }
        self.life.start_at = Some(now_ns.saturating_add(delay_ns));
        crate::wakeup::push_timer_deadline_changed();
    }

    fn stop(&mut self, resets: bool) {
        if matches!(self.life.worker, Worker::Started { .. }) {
            self.life.worker = Worker::Stopping { resets };
            self.life.hang_grace = None;
            self.order(GPU_WORKER_STOP);
        }
    }

    /// The device and its worker no longer agree on what the device holds.
    pub(super) fn stop_faulted(&mut self) {
        self.stop(true);
    }

    /// Records are queued: something must run them.
    pub(super) fn start_for_work(&mut self, groups: &mut MemoryGroups, now_ns: u64) {
        if !self.life.runs || self.life.worker != Worker::None || self.replay_pending {
            return;
        }
        let backing = groups.gpu_storage_resource();
        self.follow_backing(groups, backing, now_ns);
        if self.backing.is_some() {
            self.start();
        } else {
            self.detach_executor(groups, now_ns, false);
            self.restarting = true;
            self.awaiting_backing = true;
        }
    }

    /// The worker `generation` serves (`ready`), or the host has proven it gone:
    /// it exited, or its termination completed. A host reports a worker that
    /// failed by stopping it, so nothing it still sends can count.
    pub fn worker_event(&mut self, groups: &mut MemoryGroups, generation: u32, ready: bool, now_ns: u64) {
        if self.life.generation != generation {
            return;
        }
        if ready {
            if self.life.worker == (Worker::Started { serves: false }) {
                self.life.worker = Worker::Started { serves: true };
                self.serve();
            }
            return;
        }
        let resets = match core::mem::replace(&mut self.life.worker, Worker::None) {
            Worker::None => return,
            Worker::Started { .. } => true,
            Worker::Stopping { resets } => resets,
        };
        self.life.hang_grace = None;
        let asked = core::mem::replace(&mut self.life.restart_asked, false);
        if resets {
            let handoff = self.backing_handoff;
            let delay = self.reset(groups, now_ns);
            if delay == RESTART_AWAITS_BACKING {
                self.end_fault();
            } else {
                if !handoff {
                    self.life.faults = self.life.faults.wrapping_add(1);
                }
                if delay == -1 {
                    self.tell(GpuState::DownAtLimit);
                } else {
                    if !handoff {
                        self.tell(GpuState::Restarting);
                    }
                    self.start_in(delay as u64 * 1_000_000, now_ns);
                }
            }
        } else if self.restarting && !self.awaiting_backing {
            self.start();
        }
        if asked {
            self.restart(now_ns);
        }
    }

    fn serve(&mut self) {
        if self.life.renders {
            self.set_renderer_available(true);
        } else {
            self.executor_ready();
        }
        self.life.vblank_due = None;
        self.end_fault();
    }

    /// Nothing is being restarted for a fault the embedder was told of.
    fn end_fault(&mut self) {
        if self.life.told != GpuState::Up {
            self.tell(GpuState::Up);
        }
    }

    /// The backing ended (`follow_backing`): stop the worker that addresses it.
    /// `detached`: the device was taken from it just now.
    pub(super) fn backing_ended(&mut self, detached: bool) {
        self.life.start_at = None;
        self.stop(detached);
        if self.restarting {
            self.end_fault();
        }
    }

    /// The backing a restart waited for appeared.
    pub(super) fn backing_appeared(&mut self) {
        if self.life.runs && self.life.worker == Worker::None {
            self.start();
        }
    }

    /// The machine runs in a new host (`crate::freeze`), and the worker ended
    /// with the frozen host. Take the device from that worker as a reset
    /// does, and start the worker of the new host, or wait for a backing.
    /// Unlike a reset, a context with no work in flight is kept: the
    /// executor of the new host makes it again from the device contents of
    /// the checkpoint (`restart_replay`), or reports it lost.
    /// This is no fault: `RESTART_LIMIT` counts nothing and the embedder is
    /// told nothing. A device that had no worker stays as it is.
    pub fn restored(&mut self, groups: &mut MemoryGroups, now_ns: u64) {
        let worked = self.life.worker != Worker::None || self.life.start_at.is_some();
        self.life.worker = Worker::None;
        self.life.start_at = None;
        self.life.restart_asked = false;
        self.backing_handoff = false;
        if self.replay_pending {
            // `attach` of the new host set it for a device that is down.
            self.renderer_available = false;
        }
        if !worked || !self.life.runs {
            return;
        }
        self.detach_executor(groups, now_ns, true);
        self.restarting = true;
        self.restart_since_ns = now_ns;
        self.awaiting_backing = self.backing.is_none();
        if !self.awaiting_backing {
            self.start();
        }
    }

    /// The embedder restarts the device, whatever the restart policy decided.
    /// Returns whether a worker is on its way.
    pub fn restart(&mut self, now_ns: u64) -> bool {
        match self.life.worker {
            _ if !self.life.runs => false,
            Worker::Started { serves } => !serves,
            Worker::Stopping { .. } => {
                self.life.restart_asked = true;
                true
            }
            Worker::None if self.backing.is_none() => {
                // The next group with the GPU gets a worker, as after a restart
                // that was still pending when the last group ended.
                if self.replay_pending {
                    self.restarting = true;
                    self.awaiting_backing = true;
                    self.end_fault();
                }
                false
            }
            Worker::None => {
                if self.replay_pending {
                    self.restarting = true;
                    self.restart_since_ns = now_ns;
                }
                self.start();
                true
            }
        }
    }

    pub fn state(&self) -> GpuWorkerState {
        match self.life.worker {
            Worker::Started { .. } => GpuWorkerState::Running,
            Worker::Stopping { .. } => GpuWorkerState::Resetting,
            Worker::None if self.awaiting_backing => GpuWorkerState::Parked,
            Worker::None if self.replay_pending => GpuWorkerState::Down,
            Worker::None => GpuWorkerState::Idle,
        }
    }

    // --- Time ---

    fn restart_due(&self) -> Option<u64> {
        (self.restarting && !self.awaiting_backing)
            .then(|| self.restart_since_ns.saturating_add(RESTART_SERVE_TIMEOUT_NS))
    }

    /// When the oldest forwarded submission is hung, if nothing retires.
    fn hang_due(&self) -> Option<u64> {
        if self.restarting || matches!(self.life.worker, Worker::Stopping { .. }) {
            return None;
        }
        let forwarded = self.in_flight.values().find_map(|work| work.forwarded_ns)?;
        Some(self.life.hang_grace.unwrap_or_else(|| {
            forwarded.max(self.last_progress_ns).saturating_add(GPU_HANG_TIMEOUT_NS)
        }))
    }

    /// The device made progress, so a hang is judged anew.
    pub(super) fn note_progress(&mut self, now_ns: u64) {
        self.last_progress_ns = now_ns;
        self.life.hang_grace = None;
    }

    pub fn next_deadline(&self) -> Option<u64> {
        [self.life.start_at, self.restart_due(), self.hang_due(), self.life.vblank_due]
            .into_iter()
            .flatten()
            .min()
    }

    /// Do what time has made due. Vblanks are the caller's (`vblank_is_due`),
    /// who has the processes at hand.
    pub fn expire(&mut self, now_ns: u64) -> Option<Overdue> {
        if self.life.start_at.is_some_and(|at| now_ns >= at) && self.life.worker == Worker::None {
            self.start();
        }
        match self.restart_due().map(|due| overdue(due, now_ns)) {
            // A frozen or throttled tab cannot start a worker either.
            Some(Err(())) => self.restart_since_ns = now_ns,
            Some(Ok(true)) => {
                self.restarting = false;
                self.life.start_at = None;
                // Told first: a stop alone ends a restart that failed nobody.
                self.tell(GpuState::DownTimedOut);
                self.stop(false);
                self.lose_kept();
                // Every create waiting for the restart re-executes and meets
                // the missing renderer.
                crate::wakeup::push_kgpu_outbox_changed();
                return Some(Overdue::Restart);
            }
            _ => {}
        }
        match self.hang_due().map(|due| overdue(due, now_ns)) {
            // The worker may have done work the host had no time to report.
            Some(Err(())) => self.note_progress(now_ns),
            Some(Ok(true)) if self.life.hang_grace.is_none() => {
                self.life.hang_grace = Some(now_ns.saturating_add(GPU_HANG_GRACE_NS));
                self.life.ordered = true;
            }
            Some(Ok(true)) => {
                let (context, seqno) = self.oldest_forwarded().unwrap_or((0, 0));
                self.stop(true);
                return Some(Overdue::Hang { context, seqno });
            }
            _ => {}
        }
        None
    }

    fn needs_vblanks(&self) -> bool {
        self.replay_pending && display_attached()
            && (crate::dri::kms::crtc_active() || crate::dri::kms::flip_pending())
    }

    /// Begin the vblanks of a device that is down, if the display needs them.
    pub(super) fn arm_vblanks(&mut self) {
        if self.life.vblank_due.is_none() && self.needs_vblanks() {
            self.life.vblank_due = Some(0);
            crate::wakeup::push_timer_deadline_changed();
        }
    }

    /// The device was taken from its worker.
    pub(super) fn detached(&mut self) {
        self.life.hang_grace = None;
        self.life.vblank_due = None;
        self.arm_vblanks();
    }

    /// Whether the display of a device that is down has a vblank now. The rate
    /// is the mode's, however late a timer is, but a stall is not caught up on.
    pub fn vblank_is_due(&mut self, now_ns: u64) -> bool {
        let Some(due) = self.life.vblank_due.filter(|&due| now_ns >= due) else {
            return false;
        };
        let late = now_ns - due;
        let next = if late <= VBLANK_PERIOD_NS / 2 { due } else { now_ns } + VBLANK_PERIOD_NS;
        // A CRTC that went dark still owes its waiters one.
        self.life.vblank_due = (due == 0 || self.needs_vblanks()).then_some(next);
        due != 0
    }
}
