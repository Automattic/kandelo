//! One program on its way out.

use super::launching::LaunchKernel;
use super::next;
use alloc::vec::Vec;
use wasm_posix_shared::program_control::{
    Record, detach, detached, effect, fence, outcome, reason,
};

/// How long a Worker that was running the program gets to send its fence
/// after its threads were woken.
const FENCE_MS: u32 = 100;
/// The same for a Worker that was still loading, which has to finish that
/// before it can see that it was canceled, and for one that exec replaced,
/// while its process goes on: a fence that comes late is worth more there than
/// an early start. It is in a memory group, too: without it, nobody can ever use
/// the program's pages again.
const LONG_FENCE_MS: u32 = 5000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Waiting,
    Gone,
}

/// What a program means for the one that exec puts in its place.
pub(super) enum Succession {
    /// Its Workers are leaving. That takes a bounded time.
    NotYet,
    /// Every Worker of it is gone.
    Open,
    /// Its process ends with it.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    /// The computer shuts down. The program may leave by itself.
    LeavingWithComputer,
    /// It ended. Nothing was done about it yet.
    Ended,
    Waking,
    AwaitingFences,
    EndingThreads,
    EndingMain,
    /// Every Worker is gone.
    Stopped,
    /// As `Stopped`, but the process may go on with another image. The launch
    /// of that one finds out by itself (`Program::succession`).
    AwaitingSuccessor,
    Detaching,
    ReleasingViews,
    /// It is gone, but the host may not have given up its memory yet.
    ReleasingMemory,
    /// It could not be detached.
    Retained,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Life {
    Running,
    Ending,
    Gone,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Worker {
    task: u32,
    fence: u32,
    startup_canceled: bool,
    life: Life,
    /// The engine said that its thread has ended.
    joined: bool,
    /// The channel that was closed to tell its thread to leave, if the thread
    /// ran the program's own code then.
    told_at: Option<u64>,
    /// It still did when its Worker was to be ended: it had made no system
    /// call, and the host had not seen its Worker end.
    made_no_call: bool,
}

impl Worker {
    fn is_done(&self) -> bool {
        self.joined || self.fence == fence::PROVEN
    }

    /// Whether it ran the program's own code when it was told to leave, and made
    /// no call since. One that was still loading makes none either.
    fn made_no_more_calls(&self) -> bool {
        self.made_no_call && !self.startup_canceled
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Program {
    id: u64,
    pid: u32,
    phase: Phase,
    /// Exec replaced it, and its process did not end since.
    replaced: bool,
    in_group: bool,
    /// Its end is known but was not recorded and published yet.
    unrecorded: bool,
    /// What to publish and record. `None` publishes nothing.
    status: Option<u32>,
    failure: Option<u32>,
    detach: u32,
    workers: Vec<Worker>,
    /// The number of the wake or timer being waited for.
    awaited: u32,
    /// The wake was done, or the timer ran out, whichever `awaited` names.
    arrived: bool,
    timer: bool,
    detached: Option<u32>,
    views: Option<bool>,
    memory_released: bool,
    retried: bool,
}

impl Program {
    /// One that may still leave by itself. The fact that made it known says
    /// more.
    pub(super) fn new(id: u64, pid: u32) -> Self {
        Self {
            id,
            pid,
            phase: Phase::LeavingWithComputer,
            replaced: false,
            in_group: false,
            unrecorded: false,
            status: None,
            failure: None,
            detach: detach::KEEP_PROCESS,
            workers: Vec::new(),
            awaited: 0,
            arrived: false,
            timer: false,
            detached: None,
            views: None,
            memory_released: false,
            retried: false,
        }
    }

    // What is learned. None of this acts; `advance` does.

    pub(super) fn ended(&mut self, why: u32, status: u32, failure: u32, in_group: bool) {
        self.in_group |= in_group;
        // Only the first end counts. A Worker's last message often follows
        // the kernel's own record of the same exit. That an image was
        // replaced is not yet the end of its process.
        let first = self.phase == Phase::LeavingWithComputer;
        if !first && !(self.replaced && why != reason::REPLACED) {
            return;
        }
        // A process that ends in the middle of an exec gets no next program, for
        // whose memory a late fence was worth the wait. It ends as any other.
        if first || self.phase == Phase::AwaitingFences {
            self.phase = Phase::Ended;
        }
        self.replaced = why == reason::REPLACED;
        match why {
            reason::EXITED | reason::FAILED => {
                self.unrecorded = true;
                self.status = Some(status);
                self.failure = (why == reason::FAILED).then_some(failure);
            }
            reason::ABANDONED => self.detach = status,
            _ => {}
        }
    }

    pub(super) fn succeeded(&mut self) {
        if self.phase == Phase::AwaitingSuccessor && self.replaced {
            self.detached = Some(detached::SUPERSEDED);
            // The process goes on. Its end is the successor's from here.
            self.replaced = false;
        }
    }

    /// It had its chance to leave by itself.
    pub(super) fn force(&mut self) {
        if self.phase == Phase::LeavingWithComputer {
            self.detach = detach::REMOVE_PROCESS;
            self.phase = Phase::EndingThreads;
        }
    }

    pub(super) fn add_worker(&mut self, task: u32, fence: u32) {
        if self.worker(task).is_none() {
            self.workers.push(Worker {
                task, fence, startup_canceled: false,
                life: Life::Running, joined: false, told_at: None, made_no_call: false });
        }
    }

    pub(super) fn startup_canceled(&mut self, task: u32) {
        if let Some(worker) = self.worker(task) {
            worker.startup_canceled = true;
        }
    }

    pub(super) fn fenced(&mut self, task: u32, fence: u32) {
        // Proof stays proof, whatever else happens to the Worker.
        if let Some(worker) = self.worker(task).filter(|worker| worker.fence != fence::PROVEN) {
            worker.fence = fence;
        }
    }

    pub(super) fn worker_gone(&mut self, task: u32, joined: bool) {
        if let Some(worker) = self.worker(task) {
            worker.life = Life::Gone;
            worker.joined = joined;
        }
    }

    /// See [`super::ProgramControl::told_while_computing`]. An image that exec
    /// replaced is not told: it shares its pid with the one that runs.
    pub(super) fn told_while_computing(&mut self, pid: u32, task: u32, channel: u64) {
        if self.pid == pid && !self.replaced {
            if let Some(worker) = self.worker(task).filter(|worker| worker.life == Life::Running) {
                worker.told_at = Some(channel);
            }
        }
    }

    /// The wake or the timer that carried `sequence` is done.
    pub(super) fn arrived(&mut self, sequence: u32) {
        self.arrived |= sequence == self.awaited;
    }

    pub(super) fn detached(&mut self, result: u32) {
        if self.phase == Phase::Detaching {
            self.detached = Some(result);
        }
    }

    pub(super) fn views_released(&mut self, unreachable: bool) {
        if self.phase == Phase::ReleasingViews {
            self.views = Some(unreachable);
        }
    }

    pub(super) fn memory_released(&mut self) {
        self.memory_released |= self.phase == Phase::ReleasingMemory;
    }

    /// Whether it will give up its memory without anything else happening
    /// first. Every wait on that way is bounded.
    pub(super) fn is_ending(&self) -> bool {
        !matches!(self.phase, Phase::LeavingWithComputer | Phase::Retained)
    }

    pub(super) fn succession(&self) -> Succession {
        match self.phase {
            _ if !self.replaced => Succession::None,
            Phase::AwaitingSuccessor => Succession::Open,
            _ => Succession::NotYet,
        }
    }

    pub(super) fn is_retained(&self) -> bool {
        self.phase == Phase::Retained
    }

    /// Whether it is retained for good.
    pub(super) fn is_abandoned(&self) -> bool {
        self.phase == Phase::Retained && self.retried
    }

    pub(super) fn retry(&mut self) {
        if self.phase == Phase::Retained && !self.retried {
            self.retried = true;
            self.detached = None;
            self.phase = Phase::Stopped;
        }
    }

    // What is done.

    pub(super) fn advance(&mut self, kernel: &mut dyn LaunchKernel, sequence: &mut u32, out: &mut Vec<Record>) -> Step {
        self.record_end(out);
        loop {
            match self.phase {
                Phase::LeavingWithComputer => {
                    if self.workers.is_empty() || !self.all_proven() {
                        return Step::Waiting;
                    }
                    self.detach = detach::REMOVE_PROCESS;
                    self.phase = Phase::EndingThreads;
                }
                Phase::Ended => {
                    self.clear_timer(out);
                    if self.workers.is_empty() {
                        self.phase = Phase::Stopped;
                        continue;
                    }
                    if self.replaced {
                        self.set_timer(LONG_FENCE_MS, sequence, out);
                        self.phase = Phase::AwaitingFences;
                        continue;
                    }
                    self.wake(sequence, out);
                    self.phase = Phase::Waking;
                }
                Phase::Waking => {
                    if !self.arrived {
                        return Step::Waiting;
                    }
                    if !self.fences_settled() {
                        let canceled = self
                            .workers
                            .iter()
                            .any(|worker| worker.fence == fence::NONE_YET && worker.startup_canceled);
                        let wait = if canceled || self.in_group { LONG_FENCE_MS } else { FENCE_MS };
                        self.set_timer(wait, sequence, out);
                    }
                    self.phase = Phase::AwaitingFences;
                }
                Phase::AwaitingFences => {
                    if !self.arrived && !self.fences_settled() {
                        return Step::Waiting;
                    }
                    self.clear_timer(out);
                    self.phase = Phase::EndingThreads;
                }
                Phase::EndingThreads => {
                    // Workers that proved they are done with the memory
                    // cannot disturb each other. One that did not may still
                    // grow it while another is destroyed, so those end one
                    // at a time.
                    if !self.end_workers(kernel, false, self.all_proven(), out) {
                        return Step::Waiting;
                    }
                    self.phase = Phase::EndingMain;
                }
                Phase::EndingMain => {
                    if !self.end_workers(kernel, true, true, out) {
                        return Step::Waiting;
                    }
                    self.phase = Phase::Stopped;
                }
                Phase::Stopped if self.replaced => {
                    self.phase = Phase::AwaitingSuccessor;
                }
                Phase::AwaitingSuccessor => {
                    if self.detached.is_some() {
                        self.phase = Phase::Detaching;
                    } else if self.replaced {
                        return Step::Waiting;
                    } else {
                        self.phase = Phase::Stopped;
                    }
                }
                Phase::Stopped => {
                    self.emit(effect::DETACH, self.pid, self.detach, 0, 0, out);
                    self.phase = Phase::Detaching;
                }
                Phase::Detaching => {
                    match self.detached {
                        None => return Step::Waiting,
                        Some(detached::FAILED) => {
                            if !self.retried {
                                self.emit(effect::FINISHED, self.pid, outcome::RETAINED, 0, 0, out);
                            }
                            self.phase = Phase::Retained;
                        }
                        Some(_) => {
                            self.emit(effect::RELEASE_VIEWS, self.pid, 0, 0, 0, out);
                            self.phase = Phase::ReleasingViews;
                        }
                    }
                }
                Phase::ReleasingViews => {
                    let Some(unreachable) = self.views else {
                        return Step::Waiting;
                    };
                    let superseded = self.detached == Some(detached::SUPERSEDED);
                    let exact = unreachable && self.workers.iter().all(Worker::is_done);
                    let explained = self.workers.iter().all(|worker| worker.is_done() || worker.made_no_more_calls());
                    self.emit(effect::RELEASE_MEMORY, self.pid, exact as u32, 0, 0, out);
                    // A launch that failed takes its process back itself.
                    if self.status.is_some() && !superseded {
                        kernel.reap(self.pid);
                    }
                    let outcome = match (exact, unreachable && explained) {
                        (true, _) => outcome::EXACT,
                        (false, true) => outcome::NO_MORE_CALLS,
                        (false, false) => outcome::FORCED,
                    };
                    self.emit(effect::FINISHED, self.pid, outcome, superseded as u32, 0, out);
                    self.phase = Phase::ReleasingMemory;
                }
                // A request for memory can overtake the host's word that this
                // one is free. It must still find a program that is ending.
                Phase::ReleasingMemory => {
                    return if self.memory_released { Step::Gone } else { Step::Waiting };
                }
                Phase::Retained => return Step::Waiting,
            }
        }
    }

    /// Record a failure, then tell the embedder. A parent that is already
    /// waiting learns of the end now, before the Workers have stopped.
    fn record_end(&mut self, out: &mut Vec<Record>) {
        if !core::mem::take(&mut self.unrecorded) {
            return;
        }
        if let Some(failure) = self.failure {
            self.emit(effect::RECORD_FAILURE, self.pid, 0, 0, failure, out);
        }
        if let Some(status) = self.status {
            self.emit(effect::PUBLISH_EXIT, self.pid, 0, status, 0, out);
        }
    }

    fn wake(&mut self, sequence: &mut u32, out: &mut Vec<Record>) {
        for worker in &self.workers {
            if worker.fence == fence::NONE_YET {
                self.emit(effect::CANCEL_STARTUP, worker.task, 0, 0, 0, out);
            }
        }
        self.awaited = next(sequence);
        self.arrived = false;
        self.emit(effect::WAKE, self.pid, self.awaited, 0, 0, out);
    }

    /// Emit what ends the main Worker, or the others, and say whether they
    /// are all gone.
    fn end_workers(
        &mut self, kernel: &mut dyn LaunchKernel, main: bool, together: bool, out: &mut Vec<Record>,
    ) -> bool {
        let (id, pid) = (self.id, self.pid);
        let mut workers =
            self.workers.iter_mut().filter(|worker| (worker.task == pid) == main && worker.life != Life::Gone);
        let mut gone = true;
        for worker in &mut workers {
            gone = false;
            if worker.life == Life::Running {
                worker.life = Life::Ending;
                // Its end makes the host say that no fence will come, as if it
                // had crashed. So this is the time to ask.
                worker.made_no_call = worker.fence == fence::NONE_YET
                    && worker.told_at.is_some_and(|channel| kernel.is_channel_closed(pid, channel));
                out.push(Record { kind: effect::END_WORKER, task: worker.task, program: id, a: 0, b: 0, c: 0 });
            }
            if !together {
                break;
            }
        }
        gone
    }

    fn set_timer(&mut self, milliseconds: u32, sequence: &mut u32, out: &mut Vec<Record>) {
        self.awaited = next(sequence);
        self.arrived = false;
        self.timer = true;
        self.emit(effect::SET_TIMER, self.pid, self.awaited, milliseconds, 0, out);
    }

    fn clear_timer(&mut self, out: &mut Vec<Record>) {
        if core::mem::take(&mut self.timer) {
            self.emit(effect::CLEAR_TIMER, self.pid, 0, 0, 0, out);
        }
    }

    fn worker(&mut self, task: u32) -> Option<&mut Worker> {
        self.workers.iter_mut().find(|worker| worker.task == task)
    }

    fn all_proven(&self) -> bool {
        self.workers.iter().all(|worker| worker.fence == fence::PROVEN)
    }

    /// Whether no Worker is left whose fence could still come.
    fn fences_settled(&self) -> bool {
        self.workers.iter().all(|worker| worker.fence != fence::NONE_YET)
    }

    fn emit(&self, kind: u32, task: u32, a: u32, b: u32, c: u32, out: &mut Vec<Record>) {
        out.push(Record { kind, task, program: self.id, a, b, c });
    }
}
