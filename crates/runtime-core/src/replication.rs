//! Replication log: the clock readings and random bytes a machine gives its
//! tasks, the order of their calls and the events of its host, recorded in
//! one machine and given again in a copy of it.
//!
//! The memories of a frozen machine (`freeze`) hold the whole state of its
//! tasks. Two things a task reads are not in that state: the host's clock
//! and the host's entropy source. A machine that records appends each such
//! reading to a byte log, with the task that received it. A copy of the
//! machine that replays is fed that log and gives each task its own readings
//! in their recorded order, so the task computes what it computed in the
//! recording machine.
//!
//! A reading made for a task enters the log: one the kernel makes while a
//! call of that task is bound (`ProcessTable::bind_current_tid`). So does a
//! reading the kernel makes for itself inside an event of its host
//! ([`Event`]), such as a park deadline checked when a host timer fires. A
//! reading of the kernel's own outside an event goes to the host in every
//! mode.
//!
//! The log also holds the order of dispatches: each time the kernel runs a
//! call of a task, and each time it runs that call again after the call
//! waited (a retry). The order follows how the host runs its Workers, which
//! no two hosts share, and the state of the kernel follows the order. A
//! replay runs a call only when the log names it next ([`dispatch`]). The
//! kernel keeps a call that is not next, as it keeps the call of a stopped
//! process (`wait_park`), and lets it go on at its turn. A call that begins
//! to wait when the log already names its retry next goes on at once
//! ([`Replication::retry_is_next`]): nothing else would tell it of its
//! turn. A request that defers its signals is no dispatch here: it reads no
//! freeze request, so a machine freeze could not end its wait for a turn.
//!
//! The log holds the events of the host in that same order ([`Event`]): the
//! moments at which the host makes the kernel read the clock for its timed
//! waits, gives a request of the machine's owner, or reads the output of a
//! terminal. No two hosts choose the same moments. A replay that follows an
//! order runs the recorded events ([`take_event`]) and refuses those of its
//! own host ([`event`]). The moment at which a task takes a caught signal is
//! in that order as well ([`Replication::signal`]).
//!
//! The count of retries is not always the same in a copy, because a host
//! event that is not in the log (network bytes) decides whether a call
//! waits. A task that needs fewer tries passes over its own
//! recorded retries. A task that needs more makes them without a turn.
//!
//! A task whose readings follow from a host event asks for a reading the log
//! does not hold next. That is a divergence: the read fails with `EIO` and
//! the host can ask which task diverged first. The task that the log names
//! next has also diverged when its process ended without the call
//! ([`process_ended`]). The kernel then follows no order any more
//! ([`Replication::abandon`]). It cannot tell that of a task that computes
//! and never makes the call, nor of a thread that ended in a process that
//! lives: the host decides to abandon that order ([`abandon`]).
//!
//! The host carries the log as opaque bytes. Their format belongs to this
//! module: one entry is a kind byte, the pid and the tid as little-endian
//! `u32`, then for a clock reading the clock id (`u32`), seconds and
//! nanoseconds (`i64`), and for random bytes their count (`u32`) and the
//! bytes. A dispatch, a retry and a taken signal have no more bytes. An
//! event has pid 0 and tid 0, then the `u32` words of its variant; the piece
//! of a request follows its count.
//!
//! Every function here requires the caller to hold the kernel lock.
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
#[cfg(feature = "direct-entry")]
use core::sync::atomic::{AtomicBool, Ordering};
use wasm_posix_shared::Errno;

pub const MODE_OFF: u32 = 0;
pub const MODE_RECORD: u32 = 1;
pub const MODE_REPLAY: u32 = 2;

/// Most bytes a recording holds. The log lives in kernel memory until the
/// host drains it; a host that does not drain must not cost the machine its
/// memory, so a recording that would pass this limit drops its log and every
/// later drain fails with `EOVERFLOW`.
pub const LOG_LIMIT: usize = 16 << 20;

const CLOCK: u8 = 1;
const RANDOM: u8 = 2;
const DISPATCH: u8 = 3;
const RETRY: u8 = 4;
const SETTLE: u8 = 5;
const REQUEST: u8 = 6;
const ANSWER: u8 = 7;
const REQUEST_END: u8 = 8;
const PTY_READ: u8 = 9;
const SIGNAL: u8 = 10;
/// The task of an entry of the kernel's own: no process has pid 0.
const KERNEL: (u32, u32) = (0, 0);
/// The clock id, in the log, of the monotonic clock in nanoseconds that
/// park deadlines are measured against (`wait_park::now_ns`). The reading
/// is in the seconds of its entry.
pub const PARK_CLOCK: u32 = u32::MAX;
const HEADER_LEN: usize = 9;
const CLOCK_LEN: usize = HEADER_LEN + 20;

enum Reading {
    Clock { clock_id: u32, sec: i64, nsec: i64 },
    Random(Vec<u8>),
}

/// The reading of each clock that the kernel made for itself in one event.
type Moment = BTreeMap<u32, (i64, i64)>;

/// What the host of a machine does to it at a moment the host chooses. `B`
/// holds the bytes that the host gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<B> {
    /// The kernel reads the clock and decides the waits whose time is up
    /// (`kernel_drain_wait_completions`). A pass over the waits that reads
    /// no clock decides nothing that the state of the machine does not
    /// hold: it is no entry of the log, and a copy makes its own.
    Settle,
    /// A piece of request `id` of the machine's owner, with `room` bytes
    /// for the answer (`kernel_machine_request`).
    Request { id: u32, room: u32, piece: B },
    /// The owner takes up to `room` more bytes of the answer to request
    /// `id` (`kernel_machine_answer`).
    Answer { id: u32, room: u32 },
    /// The owner wants no more of the answer to request `id`
    /// (`kernel_machine_request_end`).
    RequestEnd { id: u32 },
    /// The host takes up to `room` bytes that programs wrote to terminal
    /// `pty` (`kernel_pty_master_read`).
    PtyRead { pty: u32, room: u32 },
}

/// What a task does at its place in the order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The kernel runs a call of the task.
    Call,
    /// The kernel runs that call again after it waited.
    Retry,
    /// The task takes a signal that it caught.
    Signal,
}

enum Entry {
    Reading(Reading),
    Step(Step),
    Event(Event<Vec<u8>>),
}

struct Replay {
    /// Fed bytes that do not yet make a whole entry.
    partial: Vec<u8>,
    readings: BTreeMap<(u32, u32), VecDeque<Reading>>,
    /// The task of each recorded step that is still to come, in order.
    order: VecDeque<(u32, u32)>,
    /// For each task of `order`, its steps.
    steps: BTreeMap<(u32, u32), VecDeque<Step>>,
    /// Tasks that asked for a turn and did not get it yet.
    waiting: BTreeSet<(u32, u32)>,
    /// Processes that ended while an order applied.
    ended: BTreeSet<u32>,
    /// Counts the dispatches taken from `order`.
    turn: u32,
    /// The event of each entry of `order` that names no task, with the
    /// readings that the kernel made for itself in it.
    events: VecDeque<(Event<Vec<u8>>, Moment)>,
    /// Whether the kernel runs an event that it took from `order`.
    in_event: bool,
    /// The readings of that event.
    moment: Moment,
    /// The last reading of each clock that the log gave.
    last: Moment,
    diverged: Option<(u32, u32)>,
}

enum State {
    Off,
    /// `in_event`: the kernel runs an event of its host. `settle_owed`:
    /// that event is a settle that read no clock yet, and has no entry.
    /// `moment`: the readings that the kernel made for itself in the event.
    Recording { log: VecDeque<u8>, overflowed: bool, in_event: bool, settle_owed: bool, moment: Moment },
    Replaying(Replay),
}

pub struct Replication(State);

fn entry(kind: u8, (pid, tid): (u32, u32), body_len: usize) -> Vec<u8> {
    let mut entry = Vec::with_capacity(HEADER_LEN + body_len);
    entry.push(kind);
    entry.extend(pid.to_le_bytes());
    entry.extend(tid.to_le_bytes());
    entry
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn i64_at(bytes: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// The first entry of `bytes` with its task and its length, or `None` when
/// `bytes` ends inside it. `EINVAL` for a kind this kernel does not know.
fn parse(bytes: &[u8]) -> Result<Option<((u32, u32), Entry, usize)>, Errno> {
    let Some(&kind) = bytes.first() else {
        return Ok(None);
    };
    let body_at = match kind {
        CLOCK => CLOCK_LEN,
        RANDOM | REQUEST_END => HEADER_LEN + 4,
        DISPATCH | RETRY | SETTLE | SIGNAL => HEADER_LEN,
        ANSWER | PTY_READ => HEADER_LEN + 8,
        REQUEST => HEADER_LEN + 12,
        _ => return Err(Errno::EINVAL),
    };
    if bytes.len() < body_at {
        return Ok(None);
    }
    let task = (u32_at(bytes, 1), u32_at(bytes, 5));
    let word = |index: usize| u32_at(bytes, HEADER_LEN + 4 * index);
    let entry = match kind {
        DISPATCH => Entry::Step(Step::Call),
        RETRY => Entry::Step(Step::Retry),
        SIGNAL => Entry::Step(Step::Signal),
        CLOCK => Entry::Reading(Reading::Clock {
            clock_id: word(0),
            sec: i64_at(bytes, HEADER_LEN + 4),
            nsec: i64_at(bytes, HEADER_LEN + 12),
        }),
        SETTLE => Entry::Event(Event::Settle),
        ANSWER => Entry::Event(Event::Answer { id: word(0), room: word(1) }),
        REQUEST_END => Entry::Event(Event::RequestEnd { id: word(0) }),
        PTY_READ => Entry::Event(Event::PtyRead { pty: word(0), room: word(1) }),
        _ => {
            let end = body_at + u32_at(bytes, body_at - 4) as usize;
            if bytes.len() < end {
                return Ok(None);
            }
            let body = bytes[body_at..end].to_vec();
            let entry = match kind {
                RANDOM => Entry::Reading(Reading::Random(body)),
                _ => Entry::Event(Event::Request { id: word(0), room: word(1), piece: body }),
            };
            return Ok(Some((task, entry, end)));
        }
    };
    Ok(Some((task, entry, body_at)))
}

impl Replay {
    /// What `pick` makes of the next reading of `task`. When it makes
    /// nothing, the reading stays and `task` has diverged.
    fn take<T>(&mut self, task: (u32, u32), pick: impl FnOnce(&Reading) -> Option<T>) -> Result<T, Errno> {
        let readings = self.readings.get_mut(&task);
        if let Some((value, readings)) = readings.and_then(|readings| Some((pick(readings.front()?)?, readings))) {
            readings.pop_front();
            return Ok(value);
        }
        self.diverged.get_or_insert(task);
        Err(Errno::EIO)
    }

    /// Whether `task` may run its dispatch now. See [`Replication::dispatch`].
    fn dispatch(&mut self, task: (u32, u32), retry: bool) -> bool {
        // A process that makes a call lives: its pid named one that ended.
        self.ended.remove(&task.0);
        let step = if retry { Step::Retry } else { Step::Call };
        while let Some(&next) = self.order.front() {
            let recorded = self.steps.get(&task).and_then(|steps| steps.front().copied());
            if retry && recorded != Some(Step::Retry) {
                break;
            }
            if next != task {
                self.waiting.insert(task);
                return false;
            }
            self.order.pop_front();
            self.steps.get_mut(&task).and_then(VecDeque::pop_front);
            self.turn = self.turn.wrapping_add(1);
            if recorded == Some(step) {
                break;
            }
        }
        self.waiting.remove(&task);
        true
    }

    /// `task` takes a signal. See [`Replication::signal`].
    fn signal(&mut self, task: (u32, u32)) {
        let Some(steps) = self.steps.get_mut(&task).filter(|steps| steps.front() == Some(&Step::Signal)) else {
            return;
        };
        steps.pop_front();
        let Some(place) = self.order.iter().position(|&next| next == task) else {
            return;
        };
        self.order.remove(place);
        if place == 0 {
            self.turn = self.turn.wrapping_add(1);
        }
    }

    /// The event that the log names next, taken from it.
    fn take_event(&mut self) -> Option<Event<Vec<u8>>> {
        if self.order.front() != Some(&KERNEL) {
            return None;
        }
        self.order.pop_front();
        self.turn = self.turn.wrapping_add(1);
        self.in_event = true;
        let (event, moment) = self.events.pop_front()?;
        self.last.extend(&moment);
        self.moment = moment;
        Some(event)
    }

    /// Whether the process of the task the log names next ended: the task
    /// cannot make the call.
    fn next_ended(&self) -> bool {
        self.order.front().is_some_and(|(pid, _)| self.ended.contains(pid))
    }
}

impl Replication {
    pub const fn new() -> Self {
        Self(State::Off)
    }

    /// Enter `mode` with an empty log. `EINVAL` for an unknown mode.
    pub fn set(&mut self, mode: u32) -> Result<(), Errno> {
        self.0 = match mode {
            MODE_OFF => State::Off,
            MODE_RECORD => State::Recording { log: VecDeque::new(), overflowed: false, in_event: false, settle_owed: false, moment: Moment::new() },
            MODE_REPLAY => State::Replaying(Replay {
                partial: Vec::new(),
                readings: BTreeMap::new(),
                order: VecDeque::new(),
                steps: BTreeMap::new(),
                waiting: BTreeSet::new(),
                ended: BTreeSet::new(),
                turn: 0,
                events: VecDeque::new(),
                in_event: false,
                moment: Moment::new(),
                last: Moment::new(),
                diverged: None,
            }),
            _ => return Err(Errno::EINVAL),
        };
        Ok(())
    }

    fn record(&mut self, entry: Vec<u8>) {
        let State::Recording { log, overflowed, .. } = &mut self.0 else {
            return;
        };
        if *overflowed || log.len() + entry.len() > LOG_LIMIT {
            *overflowed = true;
            *log = VecDeque::new();
            return;
        }
        log.extend(entry);
    }

    /// Move the oldest recorded bytes into `out`; returns how many. `EINVAL`
    /// when the machine does not record, `EOVERFLOW` when the recording
    /// passed [`LOG_LIMIT`].
    pub fn drain(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        let State::Recording { log, overflowed, .. } = &mut self.0 else {
            return Err(Errno::EINVAL);
        };
        if *overflowed {
            return Err(Errno::EOVERFLOW);
        }
        let count = out.len().min(log.len());
        for (to, from) in out.iter_mut().zip(log.drain(..count)) {
            *to = from;
        }
        Ok(count)
    }

    /// Append `bytes` of a drained log, cut at any byte. `EINVAL` when the
    /// machine does not replay or the bytes are not a log.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        let State::Replaying(replay) = &mut self.0 else {
            return Err(Errno::EINVAL);
        };
        replay.partial.extend_from_slice(bytes);
        let mut parsed = 0;
        while let Some((task, entry, len)) = parse(&replay.partial[parsed..])? {
            match entry {
                Entry::Reading(Reading::Clock { clock_id, sec, nsec }) if task == KERNEL => {
                    if let Some((_, moment)) = replay.events.back_mut() {
                        moment.insert(clock_id, (sec, nsec));
                    }
                }
                Entry::Reading(reading) => replay.readings.entry(task).or_default().push_back(reading),
                Entry::Step(step) => {
                    replay.order.push_back(task);
                    replay.steps.entry(task).or_default().push_back(step);
                }
                Entry::Event(event) => {
                    replay.order.push_back(KERNEL);
                    replay.events.push_back((event, Moment::new()));
                }
            }
            parsed += len;
        }
        replay.partial.drain(..parsed);
        Ok(())
    }

    /// The first task that asked for a reading the log did not hold next.
    pub fn diverged(&self) -> Option<(u32, u32)> {
        match &self.0 {
            State::Replaying(replay) => replay.diverged,
            _ => None,
        }
    }

    /// Whether the kernel may now run a call of `task`, or run it again
    /// after it waited (`retry`). A recording appends the dispatch to its
    /// log. A replay answers true when the log names this dispatch next, and
    /// false when another task is next: the caller asks again when the log
    /// names `task`.
    ///
    /// A replay also answers true, and takes no dispatch from the log, for a
    /// retry where the log holds a first dispatch of `task` next or none: the
    /// call needed fewer tries in the recording machine. A first dispatch
    /// passes over the recorded retries of `task`: the call before it needed
    /// more tries there. After the last recorded dispatch, and after
    /// [`Replication::abandon`], every answer is true.
    pub fn dispatch(&mut self, task: (u32, u32), retry: bool) -> bool {
        match &mut self.0 {
            State::Off => true,
            State::Recording { .. } => {
                self.record(entry(if retry { RETRY } else { DISPATCH }, task, 0));
                true
            }
            State::Replaying(replay) => replay.dispatch(task, retry),
        }
    }

    /// `task` takes a signal that it caught, at the end of a call. A
    /// recording appends that to its log: signals of one number that come
    /// before the task takes the first are one signal, so the moment decides
    /// how many the task gets. A replay runs no later event of its log
    /// before the task has taken the signal. The task does not wait for
    /// that turn: where the log names other tasks first, the replay takes
    /// the step out of its order. A first dispatch of the task passes over
    /// a recorded signal that the task did not take.
    pub fn signal(&mut self, task: (u32, u32)) {
        match &mut self.0 {
            State::Off => {}
            State::Recording { .. } => self.record(entry(SIGNAL, task, 0)),
            State::Replaying(replay) => replay.signal(task),
        }
    }

    /// Whether `event` may happen now, at the moment the host of the
    /// machine chose. A recording appends the event to its log, and a
    /// settle only with its first clock reading. A replay
    /// that follows an order answers false: the events of its host are not
    /// those of the recording machine. The kernel runs the events that the
    /// log names next instead ([`Replication::take_event`]). After the last
    /// recorded entry, and after [`Replication::abandon`], every answer is
    /// true.
    ///
    /// Until [`Replication::event_over`], the clock readings that the
    /// kernel makes for itself are those of this event. An event is one
    /// moment: a recording reads each clock once in it, and appends that
    /// reading.
    pub fn event(&mut self, event: Event<&[u8]>) -> bool {
        match &mut self.0 {
            State::Off => true,
            State::Recording { in_event, settle_owed, moment, .. } => {
                *in_event = true;
                *settle_owed = event == Event::Settle;
                moment.clear();
                self.record(match event {
                    Event::Settle => return true,
                    Event::Request { id, room, piece } => {
                        let mut entry = entry(REQUEST, KERNEL, 12 + piece.len());
                        entry.extend(id.to_le_bytes());
                        entry.extend(room.to_le_bytes());
                        entry.extend((piece.len() as u32).to_le_bytes());
                        entry.extend_from_slice(piece);
                        entry
                    }
                    Event::Answer { id, room } | Event::PtyRead { pty: id, room } => {
                        let kind = if matches!(event, Event::Answer { .. }) { ANSWER } else { PTY_READ };
                        let mut entry = entry(kind, KERNEL, 8);
                        entry.extend(id.to_le_bytes());
                        entry.extend(room.to_le_bytes());
                        entry
                    }
                    Event::RequestEnd { id } => {
                        let mut entry = entry(REQUEST_END, KERNEL, 4);
                        entry.extend(id.to_le_bytes());
                        entry
                    }
                });
                true
            }
            State::Replaying(replay) => replay.order.is_empty(),
        }
    }

    /// The event that the log of a replay names next, taken from the log:
    /// the kernel runs it now. Until [`Replication::event_over`], the
    /// kernel gets the clock readings that the recording machine made in
    /// this event.
    pub fn take_event(&mut self) -> Option<Event<Vec<u8>>> {
        match &mut self.0 {
            State::Replaying(replay) => replay.take_event(),
            _ => None,
        }
    }

    /// The event that [`Replication::event`] allowed or
    /// [`Replication::take_event`] gave is over.
    pub fn event_over(&mut self) {
        match &mut self.0 {
            State::Off => {}
            State::Recording { in_event, settle_owed, .. } => (*in_event, *settle_owed) = (false, false),
            State::Replaying(replay) => replay.in_event = false,
        }
    }

    /// Whether the log of a replay names an event of the host next.
    pub fn event_is_next(&self) -> bool {
        matches!(&self.0, State::Replaying(replay) if replay.order.front() == Some(&KERNEL))
    }

    /// Whether the log of a replay names next a retry of the call that
    /// `task` waits in. The call can begin to wait after the log named it:
    /// nothing then tells it of its turn.
    pub fn retry_is_next(&self, task: (u32, u32)) -> bool {
        matches!(&self.0, State::Replaying(replay) if replay.order.front() == Some(&task)
            && replay.steps.get(&task).and_then(VecDeque::front) == Some(&Step::Retry))
    }

    /// Whether a replay follows a recorded order now.
    pub fn follows_order(&self) -> bool {
        matches!(&self.0, State::Replaying(replay) if !replay.order.is_empty())
    }

    /// The reading of `clock_id` for the kernel itself: from `read`, the
    /// host's clock. Inside an event a recording appends its first reading
    /// of each clock, and a replay gives the recorded one. Where the event
    /// of a replay asks for a clock that the recorded event did not read,
    /// it gets the last reading of that clock that the log gave: the state
    /// that makes the kernel ask can follow from a step of the host that is
    /// not in the log, and no time of the copy's host may pass the time of
    /// the log. With no such reading the event has diverged, and reads the
    /// host.
    pub fn own_clock(
        &mut self,
        clock_id: u32,
        read: impl FnOnce() -> Result<(i64, i64), Errno>,
    ) -> Result<(i64, i64), Errno> {
        match &mut self.0 {
            State::Recording { in_event: true, settle_owed, moment, .. } => {
                if let Some(&reading) = moment.get(&clock_id) {
                    return Ok(reading);
                }
                if core::mem::take(settle_owed) {
                    self.record(entry(SETTLE, KERNEL, 0));
                }
                let reading = self.clock(KERNEL, clock_id, read)?;
                if let State::Recording { moment, .. } = &mut self.0 {
                    moment.insert(clock_id, reading);
                }
                Ok(reading)
            }
            State::Replaying(replay) if replay.in_event => {
                if let Some(&reading) = replay.moment.get(&clock_id).or(replay.last.get(&clock_id)) {
                    return Ok(reading);
                }
                replay.diverged.get_or_insert(KERNEL);
                read()
            }
            _ => read(),
        }
    }

    /// Counts the dispatches a replay took from its log. 0 in another mode.
    fn turn(&self) -> u32 {
        match &self.0 {
            State::Replaying(replay) => replay.turn,
            _ => 0,
        }
    }

    /// Stop following the recorded order: the task the log names next does
    /// not come, and is the first that diverged unless another was.
    pub fn abandon(&mut self) {
        let State::Replaying(replay) = &mut self.0 else {
            return;
        };
        let Some(&task) = replay.order.front() else {
            return;
        };
        replay.diverged.get_or_insert(task);
        replay.events.clear();
        replay.order.clear();
        replay.steps.clear();
        replay.turn = replay.turn.wrapping_add(1);
    }

    /// Process `pid` ended. Abandons the order when the log names one of its
    /// tasks next.
    pub fn process_ended(&mut self, pid: u32) {
        let State::Replaying(replay) = &mut self.0 else {
            return;
        };
        if replay.order.is_empty() {
            return;
        }
        replay.ended.insert(pid);
        if replay.next_ended() {
            self.abandon();
        }
    }

    /// The tasks whose calls go on now: the one the log names next, or every
    /// task that waits for a turn once no order applies. Abandons the order
    /// first when the process of the task the log names next ended.
    fn released(&mut self) -> Vec<(u32, u32)> {
        if matches!(&self.0, State::Replaying(replay) if replay.next_ended()) {
            self.abandon();
        }
        let State::Replaying(replay) = &mut self.0 else {
            return Vec::new();
        };
        match replay.order.front() {
            Some(&task) => alloc::vec![task],
            None => {
                replay.ended.clear();
                core::mem::take(&mut replay.waiting).into_iter().collect()
            }
        }
    }

    /// The reading of `clock_id` for `task`: from `read`, the host's clock,
    /// unless the machine replays.
    pub fn clock(
        &mut self,
        task: (u32, u32),
        clock_id: u32,
        read: impl FnOnce() -> Result<(i64, i64), Errno>,
    ) -> Result<(i64, i64), Errno> {
        if let State::Replaying(replay) = &mut self.0 {
            let reading = replay.take(task, |reading| match reading {
                Reading::Clock { clock_id: id, sec, nsec } if *id == clock_id => Some((*sec, *nsec)),
                _ => None,
            })?;
            replay.last.insert(clock_id, reading);
            return Ok(reading);
        }
        let (sec, nsec) = read()?;
        let mut entry = entry(CLOCK, task, 20);
        entry.extend(clock_id.to_le_bytes());
        entry.extend(sec.to_le_bytes());
        entry.extend(nsec.to_le_bytes());
        self.record(entry);
        Ok((sec, nsec))
    }

    /// Random bytes for `task` in `buf`, and how many: from `read`, the
    /// host's entropy source, unless the machine replays.
    pub fn random(
        &mut self,
        task: (u32, u32),
        buf: &mut [u8],
        read: impl FnOnce(&mut [u8]) -> Result<usize, Errno>,
    ) -> Result<usize, Errno> {
        if let State::Replaying(replay) = &mut self.0 {
            return replay.take(task, |reading| match reading {
                Reading::Random(bytes) if bytes.len() <= buf.len() => {
                    buf[..bytes.len()].copy_from_slice(bytes);
                    Some(bytes.len())
                }
                _ => None,
            });
        }
        let count = read(buf)?;
        let mut entry = entry(RANDOM, task, 4 + count);
        entry.extend((count as u32).to_le_bytes());
        entry.extend_from_slice(&buf[..count]);
        self.record(entry);
        Ok(count)
    }
}

struct Global(UnsafeCell<Replication>);

// SAFETY: every access happens with the kernel lock held, and no reference
// escapes `with`.
unsafe impl Sync for Global {}

#[cfg(not(test))]
static REPLICATION: Global = Global(UnsafeCell::new(Replication::new()));

// Native unit tests run in parallel; give each its own state.
#[cfg(test)]
std::thread_local! {
    static TEST_REPLICATION: core::cell::RefCell<Replication> = core::cell::RefCell::new(Replication::new());
}

pub fn with<R>(f: impl FnOnce(&mut Replication) -> R) -> R {
    #[cfg(test)]
    {
        return TEST_REPLICATION.with(|replication| f(&mut replication.borrow_mut()));
    }
    #[cfg(not(test))]
    f(unsafe { &mut *REPLICATION.0.get() })
}

/// The task whose call the kernel serves, or `None` for a read of the
/// kernel's own.
fn current_task() -> Option<(u32, u32)> {
    let pid = crate::process_table::current_pid();
    (pid != 0).then(|| crate::image_build_determinism::task_key(pid, crate::process_table::current_tid()))
}

/// Whether a change left the kernel Worker something to run since
/// [`take_worker_owed`]: a call that it keeps, an event of the host, or the
/// collection that follows the end of the order.
#[cfg(feature = "direct-entry")]
static WORKER_OWED: AtomicBool = AtomicBool::new(false);

/// Whether a thread that runs its call in its own Worker has to wake the
/// kernel Worker now. Answers true once for each change.
#[cfg(feature = "direct-entry")]
pub fn take_worker_owed() -> bool {
    WORKER_OWED.swap(false, Ordering::Relaxed)
}

/// Let the calls go on that `change` gave a turn: those the kernel Worker
/// keeps (`Parks::turn_came`), and those that sleep in their own Worker.
/// Tell the host when `change` ended the order.
fn release(change: impl FnOnce(&mut Replication)) {
    let (released, order_ended) = with(|replication| {
        let (turn, followed) = (replication.turn(), replication.follows_order());
        change(replication);
        let released = if replication.turn() == turn { Vec::new() } else { replication.released() };
        (released, followed && !replication.follows_order())
    });
    if order_ended {
        // The timers of this host end the waits from here: the host collects
        // what is decided and arms its timer again.
        crate::wakeup::push(0, wasm_posix_shared::wakeup_event_wire::TYPE_WAIT_COMPLETE);
    }
    if released.is_empty() && !order_ended {
        return;
    }
    #[cfg(feature = "direct-entry")]
    WORKER_OWED.store(true, Ordering::Relaxed);
    crate::wait_park::with(|parks| {
        for &(pid, tid) in &released {
            if (pid, tid) == KERNEL { parks.owe_event() } else { parks.turn_came(pid, tid) }
        }
    });
    // A thread sleeps in its own Worker until its turn, or in the call that
    // the log names a retry of: the recording machine ran that call again
    // here, whether or not something it waited for had changed.
    #[cfg(feature = "direct-entry")]
    for &(pid, tid) in &released {
        crate::sleepq::wake_task(pid, tid);
    }
}

/// Whether the machine neither records nor replays: no call asks
/// [`dispatch`], which costs every call a lookup of its task.
pub fn is_off() -> bool {
    with(|replication| matches!(replication.0, State::Off))
}

/// See [`Replication::dispatch`], for the task `tid` of `pid`. A call that
/// may not run waits until `Parks::turn_came` names its task.
pub fn dispatch(pid: u32, tid: u32, retry: bool) -> bool {
    let task = crate::image_build_determinism::task_key(pid, tid);
    let mut runs = false;
    release(|replication| runs = replication.dispatch(task, retry));
    runs
}

/// See [`Replication::signal`], for the task `tid` of `pid`.
pub fn signal_taken(pid: u32, tid: u32) {
    let task = crate::image_build_determinism::task_key(pid, tid);
    release(|replication| replication.signal(task));
}

/// See [`Replication::feed`]. The host hears of the event that the log
/// names first (`Parks::owe_event`).
pub fn feed(bytes: &[u8]) -> Result<(), Errno> {
    let event_next = with(|replication| {
        replication.feed(bytes)?;
        Ok(replication.event_is_next())
    })?;
    if event_next {
        crate::wait_park::with(|parks| parks.owe_event());
    }
    Ok(())
}

/// See [`Replication::event`].
pub fn event(event: Event<&[u8]>) -> bool {
    with(|replication| replication.event(event))
}

/// See [`Replication::take_event`].
pub fn take_event() -> Option<Event<Vec<u8>>> {
    let mut event = None;
    release(|replication| event = replication.take_event());
    event
}

/// See [`Replication::event_over`].
pub fn event_over() {
    with(Replication::event_over);
}

/// See [`Replication::event_is_next`].
pub fn event_is_next() -> bool {
    with(|replication| replication.event_is_next())
}

/// See [`Replication::retry_is_next`], for the task `tid` of `pid`.
pub fn retry_is_next(pid: u32, tid: u32) -> bool {
    let task = crate::image_build_determinism::task_key(pid, tid);
    with(|replication| replication.retry_is_next(task))
}

/// See [`Replication::follows_order`].
pub fn follows_order() -> bool {
    with(|replication| replication.follows_order())
}

/// See [`Replication::abandon`].
pub fn abandon() {
    release(Replication::abandon);
}

/// See [`Replication::process_ended`].
pub fn process_ended(pid: u32) {
    release(|replication| replication.process_ended(pid));
}

/// See [`Replication::clock`], and [`Replication::own_clock`] for a read of
/// the kernel's own.
pub fn clock_for_current_task(
    clock_id: u32,
    read: impl FnOnce() -> Result<(i64, i64), Errno>,
) -> Result<(i64, i64), Errno> {
    with(|replication| match current_task() {
        Some(task) => replication.clock(task, clock_id, read),
        None => replication.own_clock(clock_id, read),
    })
}

/// See [`Replication::clock`], for the task `tid` of `pid`: the kernel makes
/// the reading for a call of that task that is no longer bound.
pub fn clock_for_task(
    pid: u32,
    tid: u32,
    clock_id: u32,
    read: impl FnOnce() -> Result<(i64, i64), Errno>,
) -> Result<(i64, i64), Errno> {
    let task = crate::image_build_determinism::task_key(pid, tid);
    with(|replication| replication.clock(task, clock_id, read))
}

/// See [`Replication::random`]. A read of the kernel's own goes to `read`.
pub fn random_for_current_task(
    buf: &mut [u8],
    read: impl FnOnce(&mut [u8]) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    match current_task() {
        Some(task) => with(|replication| replication.random(task, buf, read)),
        None => read(buf),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOO: (u32, u32) = (7, 7);
    const BAR: (u32, u32) = (7, 8);

    fn no_clock() -> Result<(i64, i64), Errno> {
        panic!("a replay does not read the host's clock")
    }

    fn no_random(_: &mut [u8]) -> Result<usize, Errno> {
        panic!("a replay does not read the host's entropy source")
    }

    /// Everything `recording` holds, drained `step` bytes at a time.
    fn drained(recording: &mut Replication, step: usize) -> Vec<u8> {
        let mut log = Vec::new();
        let mut piece = alloc::vec![0u8; step];
        loop {
            let count = recording.drain(&mut piece).unwrap();
            if count == 0 {
                return log;
            }
            log.extend_from_slice(&piece[..count]);
        }
    }

    fn replaying(log: &[u8], step: usize) -> Replication {
        let mut replay = Replication::new();
        replay.set(MODE_REPLAY).unwrap();
        for piece in log.chunks(step) {
            replay.feed(piece).unwrap();
        }
        replay
    }

    #[test]
    fn a_machine_that_is_off_reads_the_host_and_keeps_no_log() {
        let mut off = Replication::new();
        assert_eq!(off.clock(FOO, 1, || Ok((3, 4))), Ok((3, 4)));
        let mut buf = [0u8; 2];
        assert_eq!(off.random(FOO, &mut buf, |buf| { buf.fill(9); Ok(2) }), Ok(2));
        assert_eq!(buf, [9, 9]);
        assert_eq!(off.drain(&mut buf), Err(Errno::EINVAL));
        assert_eq!(off.feed(&[CLOCK]), Err(Errno::EINVAL));
        assert!(off.dispatch(FOO, false));
        off.signal(FOO);
        off.abandon();
        off.process_ended(FOO.0);
        assert_eq!(off.released(), []);
        assert!(!off.retry_is_next(FOO));
        assert_eq!(off.diverged(), None);
        assert!(off.event(Event::Settle));
        assert_eq!(off.own_clock(PARK_CLOCK, || Ok((5, 6))), Ok((5, 6)));
        off.event_over();
        assert_eq!(off.take_event(), None);
        assert!(!off.follows_order());
        assert_eq!(off.set(3), Err(Errno::EINVAL));
    }

    #[test]
    fn a_replay_gives_each_task_its_recorded_readings_in_order() {
        for step in [1, 7, 4096] {
            let mut recording = Replication::new();
            recording.set(MODE_RECORD).unwrap();
            assert_eq!(recording.clock(FOO, 0, || Ok((100, 1))), Ok((100, 1)));
            assert_eq!(recording.clock(BAR, 1, || Ok((-5, 2))), Ok((-5, 2)));
            let mut buf = [0u8; 4];
            assert_eq!(recording.random(FOO, &mut buf, |buf| { buf[..3].copy_from_slice(&[1, 2, 3]); Ok(3) }), Ok(3));
            assert_eq!(recording.clock(FOO, 0, || Ok((100, 9))), Ok((100, 9)));
            assert_eq!(recording.clock(BAR, 1, || Err(Errno::EINVAL)), Err(Errno::EINVAL), "a failed read is not a reading");

            let mut replay = replaying(&drained(&mut recording, step), step);
            assert_eq!(replay.clock(BAR, 1, no_clock), Ok((-5, 2)), "another task's readings do not come first");
            assert_eq!(replay.clock(FOO, 0, no_clock), Ok((100, 1)));
            let mut buf = [0u8; 4];
            assert_eq!(replay.random(FOO, &mut buf, no_random), Ok(3));
            assert_eq!(buf, [1, 2, 3, 0]);
            assert_eq!(replay.clock(FOO, 0, no_clock), Ok((100, 9)));
            assert_eq!(replay.clock(BAR, 1, no_clock), Err(Errno::EIO), "the failed read left no reading");
        }
    }

    #[test]
    fn a_reading_the_log_does_not_hold_next_is_a_divergence() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        recording.clock(FOO, 0, || Ok((1, 0))).unwrap();
        recording.random(FOO, &mut [0u8; 4], |_| Ok(4)).unwrap();
        let mut replay = replaying(&drained(&mut recording, 64), 64);

        assert_eq!(replay.clock(FOO, 1, no_clock), Err(Errno::EIO), "another clock");
        assert_eq!(replay.random(FOO, &mut [0u8; 4], no_random), Err(Errno::EIO), "a clock reading is next");
        assert_eq!(replay.diverged(), Some(FOO));
        assert_eq!(replay.clock(FOO, 0, no_clock), Ok((1, 0)), "a refused reading stays");
        assert_eq!(replay.clock(FOO, 0, no_clock), Err(Errno::EIO), "random bytes are next");
        assert_eq!(replay.random(FOO, &mut [0u8; 3], no_random), Err(Errno::EIO), "more bytes than the task asked for");
        assert_eq!(replay.random(FOO, &mut [0u8; 4], no_random), Ok(4));
        assert_eq!(replay.random(FOO, &mut [0u8; 4], no_random), Err(Errno::EIO), "past the end of the log");
        assert_eq!(replay.clock(BAR, 0, no_clock), Err(Errno::EIO), "a task the log does not name");
        assert_eq!(replay.diverged(), Some(FOO), "the first task that diverged");
        replay.set(MODE_REPLAY).unwrap();
        assert_eq!(replay.diverged(), None, "a new replay starts with no divergence");
    }

    #[test]
    fn a_replay_serves_tasks_in_the_recorded_order() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        for (task, retry) in [(FOO, false), (BAR, false), (BAR, true), (FOO, false)] {
            assert!(recording.dispatch(task, retry));
        }
        let mut replay = replaying(&drained(&mut recording, 5), 5);

        assert!(!replay.dispatch(BAR, false), "the log names another task next");
        assert_eq!(replay.turn(), 0);
        assert!(replay.dispatch(FOO, false));
        assert_eq!(replay.released(), [BAR], "the task the log names next goes on");
        assert!(!replay.retry_is_next(BAR), "a first dispatch of the task is next");
        assert!(!replay.dispatch(FOO, false), "the second dispatch of a task waits as well");
        assert!(replay.dispatch(BAR, false));
        assert_eq!(replay.released(), [BAR], "also for the retry of the call it waits in");
        assert!(replay.retry_is_next(BAR));
        assert!(!replay.retry_is_next(FOO));
        assert!(replay.dispatch(BAR, true));
        assert!(replay.dispatch(FOO, false));
        assert_eq!(replay.released(), []);
        assert!(replay.dispatch(BAR, false), "no order applies after the last recorded dispatch");
        assert_eq!(replay.diverged(), None);
    }

    #[test]
    fn a_replay_allows_another_count_of_retries() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        for (task, retry) in [(FOO, false), (FOO, true), (FOO, true), (BAR, false), (FOO, false), (BAR, false)] {
            assert!(recording.dispatch(task, retry));
        }
        let mut replay = replaying(&drained(&mut recording, 64), 64);

        assert!(replay.dispatch(FOO, false));
        assert!(!replay.dispatch(FOO, false), "fewer tries: the recorded retries are passed over, another task is next");
        assert_eq!(replay.turn(), 3);
        assert!(replay.dispatch(BAR, false));
        assert!(replay.dispatch(BAR, true), "more tries: a retry the log does not hold takes no turn");
        assert_eq!(replay.turn(), 4);
        assert!(replay.dispatch(FOO, true), "a retry does not take the turn of a first dispatch");
        assert_eq!(replay.turn(), 4);
        assert!(replay.dispatch(FOO, false));
        assert!(replay.dispatch(BAR, false));
    }

    #[test]
    fn a_replay_runs_no_later_event_before_a_task_took_its_signal() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        assert!(recording.event(Event::RequestEnd { id: 1 }));
        recording.event_over();
        recording.signal(FOO);
        assert!(recording.event(Event::RequestEnd { id: 2 }));
        recording.event_over();
        assert!(recording.dispatch(BAR, false));
        recording.signal(FOO);
        recording.signal(BAR);
        assert!(recording.dispatch(BAR, false));
        assert!(recording.event(Event::RequestEnd { id: 3 }));
        recording.event_over();
        let mut replay = replaying(&drained(&mut recording, 5), 5);

        assert_eq!(replay.take_event(), Some(Event::RequestEnd { id: 1 }));
        assert_eq!(replay.take_event(), None, "the task takes its signal first");
        replay.signal(BAR);
        assert_eq!(replay.take_event(), None, "the log names no signal of that task next");
        replay.signal(FOO);
        assert_eq!(replay.released(), [KERNEL]);
        assert_eq!(replay.take_event(), Some(Event::RequestEnd { id: 2 }));
        let turn = replay.turn();
        replay.signal(FOO);
        assert_eq!(replay.turn(), turn, "a signal taken before its turn leaves the order");
        assert!(replay.dispatch(BAR, false));
        assert!(replay.dispatch(BAR, false), "a first dispatch passes over a signal that the task did not take");
        assert_eq!(replay.take_event(), Some(Event::RequestEnd { id: 3 }));
        assert_eq!(replay.diverged(), None);
    }

    #[test]
    fn a_replay_runs_the_events_of_the_host_in_the_recorded_order() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        assert_eq!(recording.own_clock(PARK_CLOCK, || Ok((1, 0))), Ok((1, 0)), "outside an event");
        assert!(recording.dispatch(FOO, false));
        assert!(recording.event(Event::Settle));
        assert_eq!(recording.own_clock(PARK_CLOCK, || Ok((20, 0))), Ok((20, 0)));
        assert_eq!(recording.own_clock(0, || Ok((7, 8))), Ok((7, 8)));
        assert_eq!(recording.own_clock(PARK_CLOCK, no_clock), Ok((20, 0)), "an event is one moment");
        assert!(recording.dispatch(BAR, true), "a call that the event runs again");
        recording.event_over();
        assert!(recording.event(Event::Settle));
        recording.event_over();
        assert!(recording.event(Event::Settle));
        assert_eq!(recording.own_clock(PARK_CLOCK, || Ok((30, 0))), Ok((30, 0)));
        recording.event_over();
        assert!(recording.dispatch(FOO, false));
        let mut replay = replaying(&drained(&mut recording, 5), 5);

        assert!(!replay.event(Event::Settle), "the log orders the events");
        assert_eq!(replay.take_event(), None, "the log names a task next");
        assert_eq!(replay.own_clock(PARK_CLOCK, || Ok((2, 0))), Ok((2, 0)), "outside an event");
        assert!(!replay.dispatch(BAR, true), "the retry waits for its event");
        assert!(replay.dispatch(FOO, false));
        assert_eq!(replay.released(), [KERNEL]);
        assert!(!replay.dispatch(FOO, false), "a task waits for the event");
        assert_eq!(replay.take_event(), Some(Event::Settle));
        assert_eq!(replay.own_clock(PARK_CLOCK, no_clock), Ok((20, 0)));
        assert_eq!(replay.own_clock(PARK_CLOCK, no_clock), Ok((20, 0)), "as often as the copy asks");
        assert!(replay.dispatch(BAR, true));
        replay.event_over();
        assert_eq!(replay.take_event(), Some(Event::Settle), "a settle that read no clock left no entry");
        assert_eq!(replay.own_clock(PARK_CLOCK, no_clock), Ok((30, 0)));
        assert_eq!(replay.own_clock(0, no_clock), Ok((7, 8)), "a clock the event did not read: its last reading");
        assert_eq!(replay.diverged(), None);
        assert_eq!(replay.own_clock(1, || Ok((3, 0))), Ok((3, 0)), "a clock the log never read");
        assert_eq!(replay.diverged(), Some(KERNEL));
        replay.event_over();
        assert_eq!(replay.take_event(), None);
        assert!(replay.follows_order());
        assert!(replay.dispatch(FOO, false));
        assert!(!replay.follows_order());
        assert!(replay.event(Event::Settle), "no order applies after the last recorded entry");
        assert_eq!(replay.own_clock(PARK_CLOCK, || Ok((4, 0))), Ok((4, 0)));
    }

    #[test]
    fn a_replay_gets_what_the_host_of_the_machine_gave() {
        let events = [
            Event::Request { id: 3, room: 64, piece: &b"foo"[..] },
            Event::Answer { id: 3, room: 32 },
            Event::Request { id: 4, room: 8, piece: &[][..] },
            Event::RequestEnd { id: 3 },
            Event::PtyRead { pty: 2, room: 4096 },
        ];
        for step in [1, 7, 4096] {
            let mut recording = Replication::new();
            recording.set(MODE_RECORD).unwrap();
            for event in events {
                assert!(recording.event(event));
                recording.event_over();
            }
            let mut replay = replaying(&drained(&mut recording, step), step);

            assert!(!replay.event(events[0]), "the host of a copy gives nothing");
            assert_eq!(replay.take_event(), Some(Event::Request { id: 3, room: 64, piece: b"foo".to_vec() }));
            assert_eq!(replay.take_event(), Some(Event::Answer { id: 3, room: 32 }));
            assert_eq!(replay.take_event(), Some(Event::Request { id: 4, room: 8, piece: Vec::new() }));
            assert_eq!(replay.take_event(), Some(Event::RequestEnd { id: 3 }));
            assert_eq!(replay.take_event(), Some(Event::PtyRead { pty: 2, room: 4096 }));
            assert_eq!(replay.take_event(), None);
            assert!(replay.event(events[0]), "after the last recorded entry it does");
        }
    }

    #[test]
    fn an_abandoned_replay_runs_the_events_of_its_own_host() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        assert!(recording.dispatch(FOO, false));
        assert!(recording.event(Event::Settle));
        assert_eq!(recording.own_clock(PARK_CLOCK, || Ok((20, 0))), Ok((20, 0)));
        recording.event_over();
        let mut replay = replaying(&drained(&mut recording, 64), 64);

        replay.abandon();
        assert_eq!(replay.take_event(), None);
        assert!(replay.event(Event::Settle));
        assert_eq!(replay.own_clock(PARK_CLOCK, || Ok((5, 0))), Ok((5, 0)), "the clock of its host");
    }

    #[test]
    fn an_abandoned_replay_follows_no_order() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        assert!(recording.dispatch(FOO, false));
        assert!(recording.dispatch(BAR, false));
        recording.abandon();
        let mut replay = replaying(&drained(&mut recording, 64), 64);

        assert!(!replay.dispatch(BAR, false));
        replay.abandon();
        assert_eq!(replay.released(), [BAR], "a waiting task goes on");
        assert_eq!(replay.diverged(), Some(FOO), "the task that did not come");
        assert!(replay.dispatch(BAR, false));
    }

    #[test]
    fn a_replay_abandons_the_order_when_the_process_of_its_next_task_ended() {
        const BAZ: (u32, u32) = (9, 9);
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        for task in [FOO, BAZ, FOO, BAZ, FOO] {
            assert!(recording.dispatch(task, false));
        }
        let log = drained(&mut recording, 64);

        let mut replay = replaying(&log, 64);
        replay.process_ended(BAZ.0);
        assert_eq!(replay.diverged(), None, "the log names another task next");
        assert!(replay.dispatch(FOO, false));
        assert_eq!(replay.released(), [], "no task waits");
        assert_eq!(replay.diverged(), Some(BAZ), "it ended before the turn came");

        let mut replay = replaying(&log, 64);
        assert!(replay.dispatch(FOO, false));
        assert!(!replay.dispatch(FOO, false));
        replay.process_ended(BAZ.0);
        assert_eq!(replay.diverged(), Some(BAZ), "it ended at its turn");
        assert_eq!(replay.released(), [FOO]);

        let mut replay = replaying(&log, 64);
        replay.process_ended(BAZ.0);
        assert!(replay.dispatch(FOO, false));
        assert!(replay.dispatch(BAZ, false), "a process that makes a call lives: its pid was used again");
        assert!(replay.dispatch(FOO, false));
        assert_eq!(replay.released(), [BAZ]);
        assert_eq!(replay.diverged(), None);
    }

    #[test]
    fn bytes_that_are_not_a_log_are_refused() {
        let mut replay = Replication::new();
        replay.set(MODE_REPLAY).unwrap();
        assert_eq!(replay.feed(&[0, 0, 0]), Err(Errno::EINVAL));
    }

    #[test]
    fn a_recording_that_passes_its_limit_drops_its_log() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        let mut buf = alloc::vec![0u8; LOG_LIMIT - HEADER_LEN - 4];
        assert_eq!(recording.random(FOO, &mut buf, |buf| Ok(buf.len())), Ok(buf.len()));
        assert_eq!(recording.drain(&mut [0u8; 1]), Ok(1), "a log at its limit is whole");
        recording.clock(FOO, 0, || Ok((1, 0))).unwrap();
        assert_eq!(recording.clock(FOO, 0, || Ok((2, 0))), Ok((2, 0)), "the task still gets its reading");
        assert_eq!(recording.drain(&mut [0u8; 1]), Err(Errno::EOVERFLOW));
        recording.set(MODE_RECORD).unwrap();
        assert_eq!(recording.drain(&mut [0u8; 1]), Ok(0), "a new recording starts empty");
    }
}
