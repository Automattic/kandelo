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
//! The network of the host is in the log as well. Its events are a change
//! of a connection that the host carries, a client that reached a port, a
//! datagram from outside, the steps of an HTTP request of the host, and each
//! time the kernel moves bytes between those connections and their
//! programs. What the host answers about such a connection is a reading
//! ([`Replication::net`]): of the task whose call asks, or of the kernel
//! itself inside an event. The host of a copy carries none of those
//! connections, and a replay does not ask it.
//!
//! A copy can follow the log while the recording machine still writes it
//! ([`MODE_FOLLOW`]). Such a log has no end: where it names nothing next,
//! no call runs and no event of the copy's host happens, until a feed
//! brings the next entries. The recording ends each drain with a mark, and
//! the copy takes the entries of a drain at that mark, so a dispatch never
//! comes without its readings. A reading that a task makes outside a
//! dispatch waits for its feed ([`Replication::awaits_reading`]).
//!
//! A copy can take the place of the machine that it follows. The freezes
//! of the host are events of the log ([`Event::Freeze`], [`Event::Thaw`]),
//! so the tasks of the copy park where the tasks of the machine parked. The
//! host of a frozen machine ends its log with a seal
//! ([`Replication::seal`]), and the machine records nothing after it. The
//! copy that ran every entry before the seal and is frozen holds the state
//! of the machine. It leaves the replay ([`Replication::take_over`]), and
//! its tasks read its own host from there.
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
//! answer about a connection has the question and the connection (`u32`),
//! the answer (`i64`), then the count of the received bytes and those bytes.
//! An event has pid 0 and tid 0, then the `u32` words of its variant; the
//! bytes that the host gave follow their count. A mark and a seal are a
//! header alone.
//!
//! Every function here requires the caller to hold the kernel lock.
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
#[cfg(feature = "direct-entry")]
use core::sync::atomic::{AtomicBool, Ordering};
use wasm_posix_shared::clock::{CLOCK_BOOTTIME, CLOCK_MONOTONIC};
use wasm_posix_shared::Errno;

pub const MODE_OFF: u32 = 0;
pub const MODE_RECORD: u32 = 1;
pub const MODE_REPLAY: u32 = 2;
/// A replay of a log that still grows: the recording machine runs, and its
/// host sends each drain to the host of this copy.
pub const MODE_FOLLOW: u32 = 3;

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
const NET: u8 = 11;
const NET_SETTLE: u8 = 12;
const NET_CHANGED: u8 = 13;
const NET_ACCEPT: u8 = 14;
const DATAGRAM: u8 = 15;
const HTTP_START: u8 = 16;
const HTTP_WRITE: u8 = 17;
const HTTP_READ: u8 = 18;
const HTTP_CLOSE: u8 = 19;
const MARK: u8 = 20;
const FREEZE: u8 = 21;
const THAW: u8 = 22;
const SEAL: u8 = 23;
/// The task of an entry of the kernel's own: no process has pid 0.
const KERNEL: (u32, u32) = (0, 0);
/// The clock id, in the log, of the monotonic clock in nanoseconds that
/// park deadlines are measured against (`wait_park::now_ns`). The reading
/// is in the seconds of its entry.
pub const PARK_CLOCK: u32 = u32::MAX;
const HEADER_LEN: usize = 9;

enum Reading {
    Clock { clock_id: u32, sec: i64, nsec: i64 },
    Random(Vec<u8>),
    /// What the host answered when the kernel asked `ask` about the
    /// connection `handle` that the host carries, with the bytes it gave.
    Net { ask: u32, handle: u32, answer: i64, bytes: Vec<u8> },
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
    /// The kernel moves bytes between the connections that the host
    /// carries and their programs (`net_stream::settle`).
    NetSettle,
    /// The host's end of connection `number` changed (`kernel_net_changed`).
    NetChanged { number: u32 },
    /// A client reached the host's port `port` (`kernel_net_accept`).
    /// Addresses are big-endian words.
    NetAccept { port: u32, local: u32, peer: u32, peer_port: u32 },
    /// A datagram for a socket of process `pid` came from outside
    /// (`kernel_inject_datagram`), through the interface `via`.
    Datagram { pid: u32, to: (u32, u32), from: (u32, u32), via: u32, data: B },
    /// The host begins an HTTP request to a server of the machine
    /// (`kernel_host_request_start`).
    HttpStart { address: u32, port: u32, description: u32, body: u64 },
    /// The host gives the next bytes of HTTP request `id`
    /// (`kernel_host_request_write`).
    HttpWrite { id: u32, data: B },
    /// The host takes up to `room` bytes of the answer to HTTP request `id`
    /// (`kernel_host_request_read`).
    HttpRead { id: u32, room: u32 },
    /// The host ends HTTP request `id` (`kernel_host_request_close`).
    HttpClose { id: u32 },
    /// The host arms a machine freeze (`kernel_freeze_arm`).
    Freeze,
    /// The host ends the machine freeze (`kernel_freeze_disarm`).
    Thaw,
}

impl Event<&[u8]> {
    fn entry(self) -> Vec<u8> {
        let (kind, words, piece) = match self {
            Event::Settle => (SETTLE, alloc::vec![], None),
            Event::Request { id, room, piece } => (REQUEST, alloc::vec![id, room], Some(piece)),
            Event::Answer { id, room } => (ANSWER, alloc::vec![id, room], None),
            Event::RequestEnd { id } => (REQUEST_END, alloc::vec![id], None),
            Event::PtyRead { pty, room } => (PTY_READ, alloc::vec![pty, room], None),
            Event::NetSettle => (NET_SETTLE, alloc::vec![], None),
            Event::NetChanged { number } => (NET_CHANGED, alloc::vec![number], None),
            Event::NetAccept { port, local, peer, peer_port } => (NET_ACCEPT, alloc::vec![port, local, peer, peer_port], None),
            Event::Datagram { pid, to, from, via, data } => (DATAGRAM, alloc::vec![pid, to.0, to.1, from.0, from.1, via], Some(data)),
            Event::HttpStart { address, port, description, body } => {
                (HTTP_START, alloc::vec![address, port, description, body as u32, (body >> 32) as u32], None)
            }
            Event::HttpWrite { id, data } => (HTTP_WRITE, alloc::vec![id], Some(data)),
            Event::HttpRead { id, room } => (HTTP_READ, alloc::vec![id, room], None),
            Event::HttpClose { id } => (HTTP_CLOSE, alloc::vec![id], None),
            Event::Freeze => (FREEZE, alloc::vec![], None),
            Event::Thaw => (THAW, alloc::vec![], None),
        };
        entry(kind, KERNEL, &words, piece)
    }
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
    /// The end of a drain: every entry before it is whole, with the
    /// readings that its dispatch or its event made.
    Mark,
    /// The end of the log: the recording machine is frozen, and records
    /// nothing after it.
    Seal,
}

struct Replay {
    /// Whether the log still grows ([`MODE_FOLLOW`]). At the end of what was
    /// fed, the copy then waits for the next bytes.
    open: bool,
    /// Fed bytes that do not yet make a whole entry.
    partial: Vec<u8>,
    /// The entries of a log that still grows, fed after its last mark.
    staged: Vec<((u32, u32), Entry)>,
    /// Tasks that waited for what a feed brought.
    fed: Vec<(u32, u32)>,
    /// Whether a feed brought what a task waited for, named the first step
    /// of an order, or ended the log.
    fresh: bool,
    /// Whether the log ended with the seal of its recording machine.
    sealed: bool,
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
    /// clock readings that the kernel made for itself in it, and what the
    /// host answered about its connections in it.
    events: VecDeque<(Event<Vec<u8>>, Moment, VecDeque<Reading>)>,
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
    /// `marked`: the log ends with the mark of a drain. `told`: the host
    /// heard that the log holds bytes it did not drain. `sealed`: the log
    /// ended ([`Replication::seal`]), and the machine records nothing more.
    Recording {
        log: VecDeque<u8>,
        overflowed: bool,
        in_event: bool,
        settle_owed: bool,
        moment: Moment,
        marked: bool,
        told: bool,
        sealed: bool,
    },
    Replaying(Replay),
}

pub struct Replication(State);

/// An entry of `kind` for `task`: its `words`, then the count of the bytes
/// of `piece` and those bytes, if its kind has a piece.
fn entry(kind: u8, (pid, tid): (u32, u32), words: &[u32], piece: Option<&[u8]>) -> Vec<u8> {
    let mut entry = Vec::with_capacity(HEADER_LEN + 4 * words.len() + piece.map_or(0, |piece| 4 + piece.len()));
    entry.push(kind);
    for word in [pid, tid].iter().chain(words) {
        entry.extend(word.to_le_bytes());
    }
    if let Some(piece) = piece {
        entry.extend((piece.len() as u32).to_le_bytes());
        entry.extend_from_slice(piece);
    }
    entry
}

/// The two words of `value`, as [`entry`] takes them.
fn halves(value: i64) -> [u32; 2] {
    [value as u32, (value >> 32) as u32]
}

/// How many words an entry of `kind` has after its header, and whether a
/// piece follows them. `EINVAL` for a kind this kernel does not know.
fn shape(kind: u8) -> Result<(usize, bool), Errno> {
    Ok(match kind {
        DISPATCH | RETRY | SIGNAL | SETTLE | NET_SETTLE | MARK | FREEZE | THAW | SEAL => (0, false),
        RANDOM => (0, true),
        REQUEST_END | NET_CHANGED | HTTP_CLOSE => (1, false),
        HTTP_WRITE => (1, true),
        ANSWER | PTY_READ | HTTP_READ => (2, false),
        REQUEST => (2, true),
        NET_ACCEPT => (4, false),
        NET => (4, true),
        CLOCK | HTTP_START => (5, false),
        DATAGRAM => (6, true),
        _ => return Err(Errno::EINVAL),
    })
}

/// The first entry of `bytes` with its task and its length, or `None` when
/// `bytes` ends inside it. `EINVAL` for a kind this kernel does not know.
fn parse(bytes: &[u8]) -> Result<Option<((u32, u32), Entry, usize)>, Errno> {
    let Some(&kind) = bytes.first() else {
        return Ok(None);
    };
    let (words, has_piece) = shape(kind)?;
    let words_end = HEADER_LEN + 4 * words;
    let piece_at = words_end + if has_piece { 4 } else { 0 };
    if bytes.len() < piece_at {
        return Ok(None);
    }
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let end = piece_at + if has_piece { u32_at(words_end) as usize } else { 0 };
    if bytes.len() < end {
        return Ok(None);
    }
    let task = (u32_at(1), u32_at(5));
    let word = |index: usize| u32_at(HEADER_LEN + 4 * index);
    let wide = |index: usize| (u64::from(word(index)) | u64::from(word(index + 1)) << 32) as i64;
    let piece = || bytes[piece_at..end].to_vec();
    let entry = match kind {
        DISPATCH => Entry::Step(Step::Call),
        RETRY => Entry::Step(Step::Retry),
        SIGNAL => Entry::Step(Step::Signal),
        CLOCK => Entry::Reading(Reading::Clock { clock_id: word(0), sec: wide(1), nsec: wide(3) }),
        RANDOM => Entry::Reading(Reading::Random(piece())),
        NET => Entry::Reading(Reading::Net { ask: word(0), handle: word(1), answer: wide(2), bytes: piece() }),
        SETTLE => Entry::Event(Event::Settle),
        REQUEST => Entry::Event(Event::Request { id: word(0), room: word(1), piece: piece() }),
        ANSWER => Entry::Event(Event::Answer { id: word(0), room: word(1) }),
        REQUEST_END => Entry::Event(Event::RequestEnd { id: word(0) }),
        PTY_READ => Entry::Event(Event::PtyRead { pty: word(0), room: word(1) }),
        NET_SETTLE => Entry::Event(Event::NetSettle),
        NET_CHANGED => Entry::Event(Event::NetChanged { number: word(0) }),
        NET_ACCEPT => {
            Entry::Event(Event::NetAccept { port: word(0), local: word(1), peer: word(2), peer_port: word(3) })
        }
        DATAGRAM => Entry::Event(Event::Datagram {
            pid: word(0),
            to: (word(1), word(2)),
            from: (word(3), word(4)),
            via: word(5),
            data: piece(),
        }),
        HTTP_START => Entry::Event(Event::HttpStart {
            address: word(0),
            port: word(1),
            description: word(2),
            body: wide(3) as u64,
        }),
        HTTP_WRITE => Entry::Event(Event::HttpWrite { id: word(0), data: piece() }),
        HTTP_READ => Entry::Event(Event::HttpRead { id: word(0), room: word(1) }),
        MARK => Entry::Mark,
        FREEZE => Entry::Event(Event::Freeze),
        THAW => Entry::Event(Event::Thaw),
        SEAL => Entry::Seal,
        _ => Entry::Event(Event::HttpClose { id: word(0) }),
    };
    Ok(Some((task, entry, end)))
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
        loop {
            let recorded = self.steps.get(&task).and_then(|steps| steps.front().copied());
            if retry && recorded.is_some_and(|recorded| recorded != Step::Retry) {
                break;
            }
            let Some(&next) = self.order.front().filter(|_| !retry || recorded.is_some()) else {
                if self.open {
                    self.waiting.insert(task);
                    return false;
                }
                break;
            };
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

    /// Give the tasks the entries `staged` holds, and note those that waited
    /// for one.
    fn publish(&mut self) {
        let named = self.order.front().copied();
        for (task, entry) in core::mem::take(&mut self.staged) {
            match entry {
                Entry::Reading(Reading::Clock { clock_id, sec, nsec }) if task == KERNEL => {
                    if let Some((_, moment, _)) = self.events.back_mut() {
                        moment.insert(clock_id, (sec, nsec));
                    }
                    continue;
                }
                Entry::Reading(reading) if task == KERNEL => {
                    if let Some((_, _, answers)) = self.events.back_mut() {
                        answers.push_back(reading);
                    }
                    continue;
                }
                Entry::Reading(reading) => self.readings.entry(task).or_default().push_back(reading),
                Entry::Step(step) => {
                    self.order.push_back(task);
                    self.steps.entry(task).or_default().push_back(step);
                }
                Entry::Event(event) => {
                    self.order.push_back(KERNEL);
                    self.events.push_back((event, Moment::new(), VecDeque::new()));
                    continue;
                }
                Entry::Mark => continue,
                Entry::Seal => {
                    (self.sealed, self.open, self.fresh) = (true, false, true);
                    break;
                }
            }
            if self.waiting.remove(&task) {
                self.fed.push(task);
            }
        }
        self.fresh |= !self.fed.is_empty() || named != self.order.front().copied();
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
        let (event, moment, answers) = self.events.pop_front()?;
        self.last.extend(&moment);
        self.moment = moment;
        self.readings.insert(KERNEL, answers);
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
            MODE_RECORD => State::Recording {
                log: VecDeque::new(),
                overflowed: false,
                in_event: false,
                settle_owed: false,
                moment: Moment::new(),
                marked: false,
                told: false,
                sealed: false,
            },
            MODE_REPLAY | MODE_FOLLOW => State::Replaying(Replay {
                open: mode == MODE_FOLLOW,
                partial: Vec::new(),
                staged: Vec::new(),
                fed: Vec::new(),
                fresh: false,
                sealed: false,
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
        let State::Recording { log, overflowed, marked, told, sealed: false, .. } = &mut self.0 else {
            return;
        };
        if *overflowed || log.len() + entry.len() > LOG_LIMIT {
            *overflowed = true;
            *log = VecDeque::new();
            return;
        }
        log.extend(entry);
        *marked = false;
        if core::mem::replace(told, true) {
            return;
        }
        // The host that sends the log to a copy drains it when it comes.
        crate::wakeup::push_log_ready();
        #[cfg(feature = "direct-entry")]
        WORKER_OWED.store(true, Ordering::Relaxed);
    }

    /// Move the oldest recorded bytes into `out`; returns how many. `EINVAL`
    /// when the machine does not record, `EOVERFLOW` when the recording
    /// passed [`LOG_LIMIT`].
    ///
    /// The kernel lock orders a drain between two entries of the kernel, so
    /// the log holds each dispatch and each event with all its readings. A
    /// mark says so to a copy that follows the log while it grows: the bytes
    /// can reach that copy cut at any place.
    pub fn drain(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        let State::Recording { log, overflowed, marked, told, .. } = &mut self.0 else {
            return Err(Errno::EINVAL);
        };
        if *overflowed {
            return Err(Errno::EOVERFLOW);
        }
        if !log.is_empty() && !core::mem::replace(marked, true) {
            log.extend(entry(MARK, KERNEL, &[], None));
        }
        let count = out.len().min(log.len());
        *told = count < log.len();
        for (to, from) in out.iter_mut().zip(log.drain(..count)) {
            *to = from;
        }
        Ok(count)
    }

    /// End the log of a machine that is frozen: the seal is its last entry,
    /// and the machine records nothing after it. A copy that reaches the
    /// seal holds the state of this machine, and can take its place
    /// ([`Replication::take_over`]). `EINVAL` when the machine does not
    /// record, or its log has ended.
    pub fn seal(&mut self) -> Result<(), Errno> {
        if !matches!(&self.0, State::Recording { sealed: false, .. }) {
            return Err(Errno::EINVAL);
        }
        self.record(entry(SEAL, KERNEL, &[], None));
        if let State::Recording { sealed, .. } = &mut self.0 {
            *sealed = true;
        }
        Ok(())
    }

    /// A copy that reached the seal of its log leaves the replay and enters
    /// `mode`, off or record: from here its tasks read its own host. Returns
    /// the last monotonic reading that the log gave, in nanoseconds: the
    /// clock of the machine continues from it. `frozen` says whether every
    /// task of the copy has parked in the freeze of its log. `EINVAL` when
    /// the machine does not replay or `mode` is another one, `EIO` when the
    /// copy diverged, `EAGAIN` while the copy has not reached the seal or is
    /// not frozen.
    pub fn take_over(&mut self, mode: u32, frozen: bool) -> Result<Option<i64>, Errno> {
        let State::Replaying(replay) = &self.0 else {
            return Err(Errno::EINVAL);
        };
        if !matches!(mode, MODE_OFF | MODE_RECORD) {
            return Err(Errno::EINVAL);
        }
        if replay.diverged.is_some() {
            return Err(Errno::EIO);
        }
        if !replay.sealed || !replay.order.is_empty() || !frozen {
            return Err(Errno::EAGAIN);
        }
        let last = replay
            .last
            .iter()
            .filter_map(|(&clock_id, &(sec, nsec))| match clock_id {
                PARK_CLOCK => Some(sec),
                CLOCK_MONOTONIC | CLOCK_BOOTTIME => Some(sec * 1_000_000_000 + nsec),
                _ => None,
            })
            .max();
        self.set(mode)?;
        Ok(last)
    }

    /// Append `bytes` of a drained log, cut at any byte. `EINVAL` when the
    /// machine does not replay or the bytes are not a log. A log that still
    /// grows gives its entries at each mark of a drain, so a task never
    /// finds a dispatch without the readings of that dispatch.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        let State::Replaying(replay) = &mut self.0 else {
            return Err(Errno::EINVAL);
        };
        replay.partial.extend_from_slice(bytes);
        let mut parsed = 0;
        while let Some((task, entry, len)) = parse(&replay.partial[parsed..])? {
            let whole = matches!(entry, Entry::Mark | Entry::Seal);
            replay.staged.push((task, entry));
            if whole {
                replay.publish();
            }
            parsed += len;
        }
        replay.partial.drain(..parsed);
        if !replay.open {
            replay.publish();
        }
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
    ///
    /// A log that still grows ([`MODE_FOLLOW`]) has no last dispatch. Where
    /// it names nothing next, the answer is false until a feed names `task`.
    /// So is the answer for a retry while the log holds no step of `task`:
    /// the next feed tells whether the recording machine ran the call again.
    pub fn dispatch(&mut self, task: (u32, u32), retry: bool) -> bool {
        match &mut self.0 {
            State::Off => true,
            State::Recording { .. } => {
                self.record(entry(if retry { RETRY } else { DISPATCH }, task, &[], None));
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
            State::Recording { .. } => self.record(entry(SIGNAL, task, &[], None)),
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
    /// true. A log that still grows has no last entry.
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
                if event != Event::Settle {
                    self.record(event.entry());
                }
                true
            }
            State::Replaying(replay) => replay.order.is_empty() && !replay.open,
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

    /// Whether a replay follows a recorded order now: its log names a step
    /// next, or still grows.
    pub fn follows_order(&self) -> bool {
        matches!(&self.0, State::Replaying(replay) if replay.open || !replay.order.is_empty())
    }

    /// Whether `task` has to wait for a reading: the log still grows and
    /// holds none for it. The next feed that brings an entry of `task` lets
    /// it go on. For a reading that a task makes outside a dispatch, which
    /// a drain can cut from the entries before it.
    pub fn awaits_reading(&mut self, task: (u32, u32)) -> bool {
        let State::Replaying(replay) = &mut self.0 else {
            return false;
        };
        let waits = replay.open && replay.readings.get(&task).is_none_or(VecDeque::is_empty);
        if waits {
            replay.waiting.insert(task);
        }
        waits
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
                    self.record(Event::Settle.entry());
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

    /// Whether a feed changed which calls go on since the last answer.
    fn take_fresh(&mut self) -> bool {
        match &mut self.0 {
            State::Replaying(replay) => core::mem::take(&mut replay.fresh),
            _ => false,
        }
    }

    /// Stop following the recorded order: the task the log names next does
    /// not come, and is the first that diverged unless another was. A log
    /// that still grows ends here: the copy takes no later bytes into its
    /// order.
    pub fn abandon(&mut self) {
        let State::Replaying(replay) = &mut self.0 else {
            return;
        };
        if !core::mem::take(&mut replay.open) && replay.order.is_empty() {
            return;
        }
        if let Some(&task) = replay.order.front() {
            replay.diverged.get_or_insert(task);
        }
        replay.staged.clear();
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
        if replay.order.is_empty() && !replay.open {
            return;
        }
        replay.ended.insert(pid);
        if replay.next_ended() {
            self.abandon();
        }
    }

    /// The tasks whose calls go on now: the one the log names next, those
    /// that waited for what a feed brought, or every task that waits for a
    /// turn once no order applies. Abandons the order first when the process
    /// of the task the log names next ended.
    fn released(&mut self) -> Vec<(u32, u32)> {
        if matches!(&self.0, State::Replaying(replay) if replay.next_ended()) {
            self.abandon();
        }
        let State::Replaying(replay) = &mut self.0 else {
            return Vec::new();
        };
        let mut released = core::mem::take(&mut replay.fed);
        match replay.order.front() {
            Some(&task) => released.push(task),
            None if replay.open => {}
            None => {
                replay.ended.clear();
                released.extend(core::mem::take(&mut replay.waiting));
            }
        }
        released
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
        let ([sec_low, sec_high], [nsec_low, nsec_high]) = (halves(sec), halves(nsec));
        self.record(entry(CLOCK, task, &[clock_id, sec_low, sec_high, nsec_low, nsec_high], None));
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
        self.record(entry(RANDOM, task, &[], Some(&buf[..count])));
        Ok(count)
    }

    /// What the host answers when the kernel asks `ask` about the
    /// connection `handle` that the host carries: from `read`, the host,
    /// which can put bytes in `buf` and then answers their count. The
    /// answer is a reading of `task`, or of the kernel itself inside an
    /// event. A recording appends it with those bytes. A replay gives the
    /// recorded answer, and `-EIO` where the log does not hold next an
    /// answer to this question that fits `buf`: its host carries no
    /// connection of the recording machine. An answer that the kernel asks
    /// for itself outside an event comes from the host in every mode.
    pub fn net(
        &mut self,
        task: Option<(u32, u32)>,
        ask: u32,
        handle: u32,
        buf: &mut [u8],
        read: impl FnOnce(&mut [u8]) -> i64,
    ) -> i64 {
        let in_event = match &self.0 {
            State::Off => false,
            State::Recording { in_event, .. } => *in_event,
            State::Replaying(replay) => replay.in_event,
        };
        let Some(task) = task.or(in_event.then_some(KERNEL)) else {
            return read(buf);
        };
        match &mut self.0 {
            State::Off => read(buf),
            State::Recording { .. } => {
                let answer = read(buf);
                let given = usize::try_from(answer).map_or(0, |count| count.min(buf.len()));
                let [low, high] = halves(answer);
                self.record(entry(NET, task, &[ask, handle, low, high], Some(&buf[..given])));
                answer
            }
            State::Replaying(replay) => replay
                .take(task, |reading| match reading {
                    Reading::Net { ask: asked, handle: of, answer, bytes }
                        if (*asked, *of) == (ask, handle) && bytes.len() <= buf.len() =>
                    {
                        buf[..bytes.len()].copy_from_slice(bytes);
                        Some(*answer)
                    }
                    _ => None,
                })
                .unwrap_or(-(Errno::EIO as i64)),
        }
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
        let changed = replication.take_fresh() || replication.turn() != turn;
        let released = if changed { replication.released() } else { Vec::new() };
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
/// names first (`Parks::owe_event`), and the calls go on that waited for
/// what these bytes hold.
pub fn feed(bytes: &[u8]) -> Result<(), Errno> {
    let mut fed = Ok(());
    release(|replication| fed = replication.feed(bytes));
    fed
}

/// See [`Replication::awaits_reading`], for the task `tid` of `pid`.
pub fn awaits_reading(pid: u32, tid: u32) -> bool {
    let task = crate::image_build_determinism::task_key(pid, tid);
    with(|replication| replication.awaits_reading(task))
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

/// See [`Replication::net`].
pub fn net_for_current_task(ask: u32, handle: u32, buf: &mut [u8], read: impl FnOnce(&mut [u8]) -> i64) -> i64 {
    with(|replication| replication.net(current_task(), ask, handle, buf, read))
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
        assert_eq!(off.net(Some(FOO), 1, 2, &mut [], |_| 3), 3);
        assert!(!off.follows_order());
        assert!(!off.awaits_reading(FOO));
        assert_eq!(off.set(4), Err(Errno::EINVAL));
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
            Event::NetSettle,
            Event::NetChanged { number: 5 },
            Event::NetAccept { port: 80, local: 6, peer: 7, peer_port: 8 },
            Event::Datagram { pid: 9, to: (10, 11), from: (12, 13), via: 14, data: &b"bar"[..] },
            Event::HttpStart { address: 15, port: 16, description: 17, body: u64::MAX - 1 },
            Event::HttpWrite { id: 18, data: &b"baz"[..] },
            Event::HttpRead { id: 18, room: 19 },
            Event::HttpClose { id: 18 },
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
            assert_eq!(replay.take_event(), Some(Event::NetSettle));
            assert_eq!(replay.take_event(), Some(Event::NetChanged { number: 5 }));
            assert_eq!(replay.take_event(), Some(Event::NetAccept { port: 80, local: 6, peer: 7, peer_port: 8 }));
            assert_eq!(
                replay.take_event(),
                Some(Event::Datagram { pid: 9, to: (10, 11), from: (12, 13), via: 14, data: b"bar".to_vec() }),
            );
            assert_eq!(
                replay.take_event(),
                Some(Event::HttpStart { address: 15, port: 16, description: 17, body: u64::MAX - 1 }),
            );
            assert_eq!(replay.take_event(), Some(Event::HttpWrite { id: 18, data: b"baz".to_vec() }));
            assert_eq!(replay.take_event(), Some(Event::HttpRead { id: 18, room: 19 }));
            assert_eq!(replay.take_event(), Some(Event::HttpClose { id: 18 }));
            assert_eq!(replay.take_event(), None);
            assert!(replay.event(events[0]), "after the last recorded entry it does");
        }
    }

    #[test]
    fn a_replay_gets_what_the_host_of_the_machine_answered_about_its_connections() {
        fn no_host(_: &mut [u8]) -> i64 {
            panic!("a replay does not ask its host about a connection of the recording machine")
        }
        for step in [1, 7, 4096] {
            let mut recording = Replication::new();
            recording.set(MODE_RECORD).unwrap();
            assert_eq!(recording.net(Some(FOO), 1, 3, &mut [], |_| 0), 0);
            assert_eq!(recording.net(None, 2, 3, &mut [], |_| 5), 5, "the kernel's own, outside an event");
            assert!(recording.event(Event::NetSettle));
            let mut buf = [0u8; 8];
            assert_eq!(recording.net(None, 2, 3, &mut buf, |buf| { buf[..3].copy_from_slice(b"foo"); 3 }), 3);
            assert_eq!(recording.net(None, 2, 3, &mut buf, |_| -11), -11);
            assert_eq!(recording.net(None, 4, 3, &mut [], |_| i64::MAX), i64::MAX);
            recording.event_over();
            assert!(recording.event(Event::NetSettle));
            recording.event_over();
            assert_eq!(recording.net(Some(FOO), 3, 3, &mut [], |_| 2), 2);

            let mut replay = replaying(&drained(&mut recording, step), step);
            assert_eq!(replay.net(None, 2, 3, &mut [], |_| 6), 6, "outside an event: its own host");
            assert_eq!(replay.net(Some(FOO), 1, 3, &mut [], no_host), 0);
            assert_eq!(replay.take_event(), Some(Event::NetSettle));
            let mut buf = [0u8; 8];
            assert_eq!(replay.net(None, 2, 4, &mut buf, no_host), -(Errno::EIO as i64), "another connection");
            assert_eq!(replay.net(None, 2, 3, &mut buf[..2], no_host), -(Errno::EIO as i64), "less room");
            assert_eq!(replay.diverged(), Some(KERNEL));
            assert_eq!(replay.net(None, 2, 3, &mut buf, no_host), 3);
            assert_eq!(&buf[..3], b"foo");
            assert_eq!(replay.net(None, 2, 3, &mut buf, no_host), -11);
            assert_eq!(replay.net(None, 4, 3, &mut [], no_host), i64::MAX);
            assert_eq!(replay.net(None, 4, 3, &mut [], no_host), -(Errno::EIO as i64), "the event asked no more");
            replay.event_over();
            assert_eq!(replay.take_event(), Some(Event::NetSettle));
            assert_eq!(replay.net(None, 2, 3, &mut buf, no_host), -(Errno::EIO as i64), "an event without answers");
            replay.event_over();
            assert_eq!(replay.net(Some(FOO), 2, 3, &mut [], no_host), -(Errno::EIO as i64), "another question");
            assert_eq!(replay.net(Some(FOO), 3, 3, &mut [], no_host), 2);
            assert_eq!(replay.net(Some(BAR), 3, 3, &mut [], no_host), -(Errno::EIO as i64), "another task");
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
    fn a_copy_that_follows_a_log_waits_where_the_log_ends_until_it_grows() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        let mut follow = Replication::new();
        follow.set(MODE_FOLLOW).unwrap();
        assert!(follow.follows_order(), "a log that grows has no end");
        assert!(!follow.event(Event::Settle), "no event of its own host");
        assert!(!follow.dispatch(FOO, false), "the log names nothing yet");
        assert!(follow.awaits_reading(BAR));

        assert!(recording.dispatch(FOO, false));
        assert_eq!(recording.clock(FOO, 1, || Ok((3, 4))), Ok((3, 4)));
        let first = drained(&mut recording, 64);
        assert!(recording.dispatch(BAR, false));
        assert_eq!(recording.clock(BAR, 1, || Ok((5, 6))), Ok((5, 6)));
        assert_eq!(recording.clock(BAR, 1, || Ok((7, 8))), Ok((7, 8)));
        let second = drained(&mut recording, 64);
        assert!(drained(&mut recording, 64).is_empty(), "an empty log gets no mark");

        let cut = first.len() - 1;
        follow.feed(&first[..cut]).unwrap();
        assert!(!follow.take_fresh(), "a drain is whole at its mark");
        assert!(!follow.dispatch(FOO, false));
        follow.feed(&first[cut..]).unwrap();
        assert!(follow.take_fresh());
        assert_eq!(follow.released(), [FOO, FOO], "it waited, and the log names it next");
        assert!(follow.dispatch(FOO, false));
        assert_eq!(follow.clock(FOO, 1, no_clock), Ok((3, 4)));
        assert!(!follow.dispatch(FOO, true), "the log does not yet tell whether the call ran again");

        follow.feed(&second).unwrap();
        assert!(follow.take_fresh());
        assert_eq!(follow.released(), [BAR, BAR]);
        assert!(follow.dispatch(BAR, false));
        assert_eq!(follow.clock(BAR, 1, no_clock), Ok((5, 6)));
        assert!(!follow.awaits_reading(BAR));
        assert_eq!(follow.clock(BAR, 1, no_clock), Ok((7, 8)));
        assert!(follow.awaits_reading(BAR));
        assert_eq!(follow.diverged(), None);

        follow.abandon();
        assert!(!follow.follows_order(), "the log ends where its copy abandons it");
        assert_eq!(follow.released(), [FOO, BAR]);
        assert!(follow.dispatch(FOO, true));
        assert!(!follow.awaits_reading(BAR));
        assert_eq!(follow.diverged(), None, "the log named no task next");
    }

    #[test]
    fn a_copy_takes_over_at_the_seal_of_its_log_once_it_is_frozen() {
        let mut recording = Replication::new();
        assert_eq!(recording.seal(), Err(Errno::EINVAL), "the machine does not record");
        recording.set(MODE_RECORD).unwrap();
        assert!(recording.dispatch(FOO, false));
        assert_eq!(recording.clock(FOO, CLOCK_MONOTONIC, || Ok((3, 4))), Ok((3, 4)));
        assert!(recording.event(Event::Freeze));
        recording.event_over();
        assert!(recording.event(Event::Settle));
        assert_eq!(recording.own_clock(PARK_CLOCK, || Ok((5_000_000_000, 0))), Ok((5_000_000_000, 0)));
        recording.event_over();
        recording.seal().unwrap();
        assert_eq!(recording.seal(), Err(Errno::EINVAL), "the log has ended");
        assert!(recording.dispatch(BAR, false));
        assert_eq!(recording.clock(BAR, 1, || Ok((9, 9))), Ok((9, 9)), "a sealed machine reads its host");
        let log = drained(&mut recording, 64);
        assert!(drained(&mut recording, 64).is_empty(), "and records nothing");

        let mut follow = Replication::new();
        assert_eq!(follow.take_over(MODE_OFF, true), Err(Errno::EINVAL), "the machine does not replay");
        follow.set(MODE_FOLLOW).unwrap();
        assert_eq!(follow.take_over(MODE_OFF, true), Err(Errno::EAGAIN), "the log has no seal yet");
        follow.feed(&log).unwrap();
        assert!(follow.take_fresh());
        assert_eq!(follow.take_over(MODE_REPLAY, true), Err(Errno::EINVAL));
        assert_eq!(follow.take_over(MODE_OFF, true), Err(Errno::EAGAIN), "the log names a dispatch next");
        assert!(follow.dispatch(FOO, false));
        assert_eq!(follow.clock(FOO, CLOCK_MONOTONIC, no_clock), Ok((3, 4)));
        assert_eq!(follow.take_event(), Some(Event::Freeze));
        follow.event_over();
        assert_eq!(follow.take_event(), Some(Event::Settle));
        follow.event_over();
        assert!(!follow.follows_order(), "a sealed log has an end");
        assert_eq!(follow.take_over(MODE_OFF, false), Err(Errno::EAGAIN), "a task has not parked");
        assert_eq!(follow.take_over(MODE_RECORD, true), Ok(Some(5_000_000_000)), "the last monotonic reading");
        assert_eq!(follow.clock(FOO, CLOCK_MONOTONIC, || Ok((6, 0))), Ok((6, 0)), "its own host from here");
        assert_eq!(drained(&mut follow, 64).first(), Some(&CLOCK), "and it records");
    }

    #[test]
    fn a_copy_that_diverged_does_not_take_over() {
        let mut recording = Replication::new();
        recording.set(MODE_RECORD).unwrap();
        recording.seal().unwrap();
        let mut follow = Replication::new();
        follow.set(MODE_FOLLOW).unwrap();
        follow.feed(&drained(&mut recording, 64)).unwrap();
        assert_eq!(follow.clock(FOO, 1, no_clock), Err(Errno::EIO));
        assert_eq!(follow.take_over(MODE_OFF, true), Err(Errno::EIO));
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
