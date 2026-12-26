//! One program on its way in.
//!
//! The kernel finds the program, decides whether it may run and commits it.
//! The host waits for bytes that are not here yet, compiles, makes the memory
//! and starts the Worker. Nothing about the child is final before the commit,
//! and once that is done the caller has its answer: whatever happens to the
//! Worker after that happens to the child. Only a memory group can still have
//! no room for the program then, so the caller waits for its start.

use alloc::vec::Vec;
use wasm_posix_shared::Errno;
use wasm_posix_shared::program_control::{Record, drop, effect, fact};

/// How long a launch waits for bytes while nothing says that they are coming.
/// A fetch has deadlines of its own.
const MOST_IDLE_MS: u32 = 30_000;
/// What a host waits before it looks again when nothing is on its way.
pub const IDLE_STEP_MS: u32 = 10;

/// Where a program will run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    /// In a new child of the caller (`posix_spawn`).
    Child,
    /// In the caller's process, in the place of its program (`execve`).
    Caller,
    /// In the caller's process, which has no program yet.
    Empty,
}

/// Who asked for a program, and what has been made for it so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Order {
    pub id: u64,
    pub place: Place,
    /// The task that waits for the answer.
    pub caller_pid: u32,
    pub caller_tid: u32,
    /// The process that will run the program. 0 until it is made.
    pub pid: u32,
    /// Its exec request (`crate::exec_request`).
    pub request: u32,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    /// A memory of its own.
    Own,
    /// It may run in a memory group. Only a build for that can, and the host
    /// has to look for one first.
    Unknown,
    Group(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub target: u32,
    pub backend: Backend,
}

/// What a launch does in the kernel itself.
pub trait LaunchKernel {
    /// Make the child, if there will be one, and the request for its program.
    /// `EAGAIN` when bytes that this has to see are still arriving;
    /// nothing has changed then.
    fn open(&mut self, order: &Order) -> Result<(u32, u32), Errno>;
    /// Find and read the program. `EAGAIN` as for `open`. `image_tried` says
    /// that the host has looked for a build for a memory group.
    fn find(&mut self, order: &Order, image_tried: bool) -> Result<Found, Errno>;
    /// Whether process `pid` ended.
    fn ended(&mut self, pid: u32) -> bool;
    /// Make the program the image of the process. Returns whether it runs with
    /// more rights than its caller has (`AT_SECURE`).
    fn commit(&mut self, order: &Order, target: u32) -> Result<bool, Errno>;
    /// Answer the caller. A child whose launch failed goes. So does one
    /// whose caller is gone, which this returns as `false`: nobody could ever
    /// learn of it. One that `runs` stays, as any orphan does. A caller whose
    /// program was replaced is not there to be answered.
    fn answer(&mut self, order: &Order, result: Result<(), Errno>, runs: bool) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Opening,
    Finding,
    /// Bytes for the phase before, which is opening if there is no process.
    AwaitingContent,
    AwaitingImage,
    Preparing { target: u32, group: u32 },
    Prepared { target: u32, group: u32 },
    /// Committed, for a memory group. The host puts it there.
    Joining,
    Joined,
    Failed(Errno),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Launch {
    order: Order,
    phase: Phase,
    idle_ms: u32,
    image_tried: bool,
}

impl Launch {
    pub(super) fn new(id: u64, place: Place, caller_pid: u32, caller_tid: u32) -> Self {
        Self {
            order: Order { id, place, caller_pid, caller_tid, pid: 0, request: 0 },
            phase: Phase::Opening,
            idle_ms: 0,
            image_tried: false,
        }
    }

    // What is learned. None of this acts; `advance` does.

    pub(super) fn learn(&mut self, fact: &Record) {
        self.phase = match (self.phase, fact.kind) {
            (Phase::AwaitingContent, fact::CONTENT) => {
                if fact.a == 0 {
                    self.idle_ms += IDLE_STEP_MS;
                }
                if let Some(errno) = errno(fact.b) {
                    Phase::Failed(errno)
                } else if self.idle_ms > MOST_IDLE_MS {
                    Phase::Failed(Errno::ETIMEDOUT)
                } else if self.order.pid == 0 {
                    Phase::Opening
                } else {
                    Phase::Finding
                }
            }
            (Phase::AwaitingImage, fact::IMAGE_TRIED) => {
                self.image_tried = true;
                errno(fact.a).map_or(Phase::Finding, Phase::Failed)
            }
            (Phase::Preparing { target, group }, fact::PREPARED) => {
                errno(fact.a).map_or(Phase::Prepared { target, group }, Phase::Failed)
            }
            (Phase::Joining, fact::STARTED) => errno(fact.a).map_or(Phase::Joined, Phase::Failed),
            // It answers something this launch no longer waits for.
            (phase, _) => phase,
        };
    }

    /// Go as far as what is known allows. Returns whether the launch is over.
    pub(super) fn advance(&mut self, kernel: &mut dyn LaunchKernel, out: &mut Vec<Record>) -> bool {
        loop {
            let order = self.order;
            let mut tell = |kind, a, b, c| {
                out.push(Record { kind, program: order.id, task: order.pid, a, b, c });
            };
            match self.phase {
                Phase::Opening => match kernel.open(&order) {
                    Ok((pid, request)) => {
                        (self.order.pid, self.order.request) = (pid, request);
                        if self.order.place == Place::Child {
                            out.push(Record {
                                kind: effect::CHILD, program: order.id, task: pid, a: order.caller_pid, b: 0, c: 0,
                            });
                        }
                        self.phase = Phase::Finding;
                    }
                    Err(Errno::EAGAIN) => {
                        tell(effect::AWAIT_CONTENT, 0, 0, 0);
                        self.phase = Phase::AwaitingContent;
                    }
                    Err(error) => self.phase = Phase::Failed(error),
                },
                Phase::Finding => match kernel.find(&order, self.image_tried) {
                    Ok(Found { target, backend: Backend::Unknown }) => {
                        tell(effect::TRY_IMAGE, target, order.request, 0);
                        self.phase = Phase::AwaitingImage;
                    }
                    Ok(Found { target, backend }) => {
                        let group = match backend {
                            Backend::Group(group) => group,
                            _ => 0,
                        };
                        tell(effect::PREPARE, target, order.request, group);
                        self.phase = Phase::Preparing { target, group };
                    }
                    Err(Errno::EAGAIN) => {
                        tell(effect::AWAIT_CONTENT, 0, 0, 0);
                        self.phase = Phase::AwaitingContent;
                    }
                    Err(error) => self.phase = Phase::Failed(error),
                },
                Phase::Prepared { target, group } => {
                    let ended = kernel.ended(order.pid);
                    if ended && order.place != Place::Child {
                        self.phase = Phase::Failed(Errno::ESRCH);
                        continue;
                    }
                    // A child's parent learns from the usual wait how it ended.
                    let secure = match if ended { Ok(false) } else { kernel.commit(&order, target) } {
                        Ok(secure) => secure,
                        Err(error) => {
                            self.phase = Phase::Failed(error);
                            continue;
                        }
                    };
                    if order.place != Place::Child {
                        kernel.answer(&order, Ok(()), true);
                        let replaces = u32::from(order.place == Place::Caller);
                        tell(effect::START, group, u32::from(secure), replaces);
                        return true;
                    }
                    if group != 0 && !ended {
                        tell(effect::START, group, u32::from(secure), 0);
                        self.phase = Phase::Joining;
                        return false;
                    }
                    let kept = kernel.answer(&order, Ok(()), false);
                    if kept && !ended {
                        tell(effect::START, 0, u32::from(secure), 0);
                    } else {
                        tell(effect::DROP, if kept { drop::ENDED } else { drop::REMOVED }, 0, 0);
                    }
                    return true;
                }
                Phase::Joined => {
                    kernel.answer(&order, Ok(()), true);
                    return true;
                }
                Phase::Failed(error) => {
                    kernel.answer(&order, Err(error), false);
                    if order.pid != 0 {
                        let what = if order.place == Place::Child { drop::REMOVED } else { drop::STAYS };
                        tell(effect::DROP, what, error as u32, 0);
                    }
                    return true;
                }
                Phase::AwaitingContent | Phase::AwaitingImage | Phase::Preparing { .. } | Phase::Joining => {
                    return false;
                },
            }
        }
    }
}

/// The errno a host reports, if it reports one. Anything it could not name is
/// an I/O error.
fn errno(value: u32) -> Option<Errno> {
    (value != 0).then(|| Errno::from_u32(value).unwrap_or(Errno::EIO))
}
