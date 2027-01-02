//! One program on its way in.
//!
//! The kernel finds the program, decides whether it may run and commits it.
//! The host waits for bytes that are not here yet, compiles, makes the memory
//! and starts the Worker. Nothing about the child is final before the commit,
//! and once that is done the caller has its answer: whatever happens to the
//! Worker after that happens to the child. A program that takes the place of
//! another starts only when the Workers of that one are gone. If the process
//! ends before, it never does. The memory of a program for a
//! memory group is a place there (`group_place`), and is reserved as early.
//!
//! A `fork` child goes on in the program of its parent, so there is nothing to
//! find or to commit. The host rebuilds the caller's stack in a new Worker,
//! which stops there, and the child runs on once the kernel says so. The
//! caller of `vfork` waits longer: until the child uses its memory no more.

use super::ending::{Program, Succession};
use alloc::{collections::BTreeMap, vec::Vec};
use wasm_posix_shared::Errno;
use wasm_posix_shared::fork_contract::Mode;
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
    /// In a new child of the caller that goes on where the caller is (`fork`).
    Fork,
    /// The same on the caller's memory, until the child gives it back
    /// (`vfork`).
    Vfork,
}

impl Place {
    pub(super) fn makes_child(self) -> bool {
        matches!(self, Self::Child | Self::Fork | Self::Vfork)
    }

    /// The mode of a `fork_contract`, if the child goes on in the caller's
    /// program.
    fn fork_mode(self) -> Option<Mode> {
        match self {
            Self::Fork => Some(Mode::Fork),
            Self::Vfork => Some(Mode::Vfork),
            _ => None,
        }
    }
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
    /// Its exec request (`crate::exec_request`). A `fork` child has none.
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

/// Why a launch could not be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotOpen {
    /// Bytes that it has to see are still arriving. Nothing has changed.
    Arriving,
    /// The caller gets the errno, which can be `EAGAIN`, too: there may be no
    /// room for one more process.
    Refused(Errno),
}

/// Of a read of files, where `EAGAIN` means bytes that are still arriving.
impl From<Errno> for NotOpen {
    fn from(error: Errno) -> Self {
        if error == Errno::EAGAIN { NotOpen::Arriving } else { NotOpen::Refused(error) }
    }
}

/// What a launch does in the kernel itself.
pub trait LaunchKernel {
    /// Make the child, if there will be one, and the request for its program.
    /// A `fork` child comes with where it goes on instead.
    fn open(&mut self, order: &Order) -> Result<(u32, u32), NotOpen>;
    /// Find and read the program. `EAGAIN` when bytes that this has to see are
    /// still arriving; nothing has changed then. `image_tried` says
    /// that the host has looked for a build for a memory group.
    fn find(&mut self, order: &Order, image_tried: bool) -> Result<Found, Errno>;
    /// Whether process `pid` ended.
    fn ended(&mut self, pid: u32) -> bool;
    /// The last program of process `pid` is gone, and the process ended. Reap it
    /// if nobody in the computer will.
    fn reap(&mut self, pid: u32);
    /// Whether a program of process `pid` is in a memory group. It can be
    /// after the process is gone.
    fn in_group(&mut self, pid: u32) -> bool;
    /// Whether `channel` of process `pid` is still as it was closed: its thread
    /// has made no system call since.
    fn is_channel_closed(&mut self, pid: u32, channel: u64) -> bool;
    /// Make the program the image of the process. Returns whether it runs with
    /// more rights than its caller has (`AT_SECURE`).
    fn commit(&mut self, order: &Order, target: u32) -> Result<bool, Errno>;
    /// Answer the caller. A child whose launch failed goes. So does one
    /// whose caller is gone, which this returns as `false`: nobody could ever
    /// learn of it. One that `runs` stays, as any orphan does. A caller whose
    /// program was replaced is not there to be answered.
    fn answer(&mut self, order: &Order, result: Result<(), Errno>, runs: bool) -> bool;
    /// Nobody knows whether the `vfork` child still uses its caller's memory,
    /// so the caller must not go on. Returns its process if that memory is
    /// still the one it runs on, or 0.
    fn contain(&mut self, order: &Order) -> u32;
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
    /// It is the image of the process. The program before it, which is `old` once
    /// the host has named it, still has Workers.
    Replacing { group: u32, secure: bool, old: Option<u64> },
    /// The `vfork` child runs, or did, on its caller's memory.
    Lent,
    /// It uses that memory no more, or nobody knows.
    Returned { exact: bool },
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
            // The child can end before it got to where its caller is.
            (Phase::Preparing { .. } | Phase::Lent, fact::RETURNED) if self.order.place == Place::Vfork => {
                Phase::Returned { exact: fact.a == 1 }
            }
            // It answers something this launch no longer waits for.
            (phase, _) => phase,
        };
    }

    /// Exec put another program in the place of `program`, which process `pid`
    /// ran. That may be this one.
    pub(super) fn replaces(&mut self, pid: u32, program: u64) {
        if let Phase::Replacing { old: old @ None, .. } = &mut self.phase && self.order.pid == pid {
            *old = Some(program);
        }
    }

    /// Go as far as what is known allows. `programs` are the ones that end.
    /// Returns whether the launch is over.
    pub(super) fn advance(
        &mut self, kernel: &mut dyn LaunchKernel, programs: &BTreeMap<u64, Program>, out: &mut Vec<Record>,
    ) -> bool {
        loop {
            let order = self.order;
            let mut tell = |kind, a, b, c| {
                out.push(Record { kind, program: order.id, task: order.pid, a, b, c });
            };
            match self.phase {
                Phase::Opening => match kernel.open(&order) {
                    Ok((pid, request)) => {
                        (self.order.pid, self.order.request) = (pid, request);
                        let mut tell = |kind, a| {
                            out.push(Record { kind, program: order.id, task: pid, a, b: 0, c: 0 });
                        };
                        if order.place.makes_child() {
                            tell(effect::CHILD, order.caller_pid);
                        }
                        self.phase = match order.place.fork_mode() {
                            Some(mode) => {
                                tell(effect::FORK, mode as u32);
                                Phase::Preparing { target: 0, group: 0 }
                            }
                            None => Phase::Finding,
                        };
                    }
                    Err(NotOpen::Arriving) => {
                        tell(effect::AWAIT_CONTENT, 0, 0, 0);
                        self.phase = Phase::AwaitingContent;
                    }
                    Err(NotOpen::Refused(error)) => self.phase = Phase::Failed(error),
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
                // Its memory comes back when it has ended, if it did.
                Phase::Prepared { .. } if order.place == Place::Vfork => {
                    tell(effect::START, 0, 0, 0);
                    self.phase = Phase::Lent;
                }
                Phase::Prepared { .. } if order.place == Place::Fork => {
                    // The child is on its own, whatever became of its caller.
                    let ended = kernel.ended(order.pid);
                    kernel.answer(&order, Ok(()), true);
                    if ended {
                        tell(effect::DROP, drop::ENDED, 0, 0);
                    } else {
                        tell(effect::START, 0, 0, 0);
                    }
                    return true;
                }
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
                    if order.place == Place::Caller {
                        kernel.answer(&order, Ok(()), true);
                        tell(effect::REPLACE, 0, 0, 0);
                        self.phase = Phase::Replacing { group, secure, old: None };
                        continue;
                    }
                    if order.place == Place::Empty {
                        kernel.answer(&order, Ok(()), true);
                        tell(effect::START, group, u32::from(secure), 0);
                        return true;
                    }
                    let kept = kernel.answer(&order, Ok(()), false);
                    if kept && !ended {
                        tell(effect::START, group, u32::from(secure), 0);
                    } else {
                        tell(effect::DROP, if kept { drop::ENDED } else { drop::REMOVED }, 0, 0);
                    }
                    return true;
                }
                Phase::Replacing { group, secure, old } => {
                    let succession = match old {
                        // The commit itself can have ended the process.
                        _ if kernel.ended(order.pid) => Succession::None,
                        None => Succession::NotYet,
                        Some(old) => programs.get(&old).map_or(Succession::None, Program::succession),
                    };
                    match succession {
                        Succession::NotYet => return false,
                        Succession::Open => tell(effect::START, group, u32::from(secure), 1),
                        Succession::None => tell(effect::DROP, drop::ENDED, 0, 0),
                    }
                    return true;
                }
                Phase::Returned { exact: false } => {
                    let caller = kernel.contain(&order);
                    tell(effect::CONTAIN, caller, 0, 0);
                    return true;
                }
                Phase::Returned { exact: true } => {
                    kernel.answer(&order, Ok(()), true);
                    return true;
                }
                Phase::Failed(error) => {
                    kernel.answer(&order, Err(error), false);
                    if order.pid != 0 {
                        let what = if order.place.makes_child() { drop::REMOVED } else { drop::STAYS };
                        tell(effect::DROP, what, error as u32, 0);
                    }
                    return true;
                }
                Phase::AwaitingContent
                | Phase::AwaitingImage
                | Phase::Preparing { .. }
                | Phase::Lent => return false,
            }
        }
    }
}

/// The errno a host reports, if it reports one. Anything it could not name is
/// an I/O error.
fn errno(value: u32) -> Option<Errno> {
    (value != 0).then(|| Errno::from_u32(value).unwrap_or(Errno::EIO))
}
