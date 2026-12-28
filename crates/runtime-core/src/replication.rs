//! Replication log: the clock readings and random bytes a machine gives its
//! tasks, recorded in one machine and given again in a copy of it.
//!
//! The memories of a frozen machine (`freeze`) hold the whole state of its
//! tasks. Two things a task reads are not in that state: the host's clock
//! and the host's entropy source. A machine that records appends each such
//! reading to a byte log, with the task that received it. A copy of the
//! machine that replays is fed that log and gives each task its own readings
//! in their recorded order, so the task computes what it computed in the
//! recording machine.
//!
//! Only a reading made for a task enters the log: one the kernel makes while
//! a call of that task is bound (`ProcessTable::bind_current_tid`). The
//! kernel's own reads, such as a park deadline checked when a host timer
//! fires, happen as often as the host's timers do, which no two hosts share.
//! They go to the host in every mode.
//!
//! The log does not hold the order in which the kernel serves tasks, nor
//! host events (input, timer expiry, network bytes). A task whose readings
//! follow from those asks for a reading the log does not hold next. That is
//! a divergence: the read fails with `EIO` and the host can ask which task
//! diverged first.
//!
//! The host carries the log as opaque bytes. Their format belongs to this
//! module: one entry is a kind byte, the pid and the tid as little-endian
//! `u32`, then for a clock reading the clock id (`u32`), seconds and
//! nanoseconds (`i64`), and for random bytes their count (`u32`) and the
//! bytes.
//!
//! Every function here requires the caller to hold the kernel lock.
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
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
const HEADER_LEN: usize = 9;
const CLOCK_LEN: usize = HEADER_LEN + 20;

enum Reading {
    Clock { clock_id: u32, sec: i64, nsec: i64 },
    Random(Vec<u8>),
}

struct Replay {
    /// Fed bytes that do not yet make a whole entry.
    partial: Vec<u8>,
    readings: BTreeMap<(u32, u32), VecDeque<Reading>>,
    diverged: Option<(u32, u32)>,
}

enum State {
    Off,
    Recording { log: VecDeque<u8>, overflowed: bool },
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
fn parse(bytes: &[u8]) -> Result<Option<((u32, u32), Reading, usize)>, Errno> {
    let Some(&kind) = bytes.first() else {
        return Ok(None);
    };
    if kind != CLOCK && kind != RANDOM {
        return Err(Errno::EINVAL);
    }
    let body_at = if kind == CLOCK { CLOCK_LEN } else { HEADER_LEN + 4 };
    if bytes.len() < body_at {
        return Ok(None);
    }
    let task = (u32_at(bytes, 1), u32_at(bytes, 5));
    if kind == CLOCK {
        let reading = Reading::Clock {
            clock_id: u32_at(bytes, HEADER_LEN),
            sec: i64_at(bytes, HEADER_LEN + 4),
            nsec: i64_at(bytes, HEADER_LEN + 12),
        };
        return Ok(Some((task, reading, CLOCK_LEN)));
    }
    let end = body_at + u32_at(bytes, HEADER_LEN) as usize;
    if bytes.len() < end {
        return Ok(None);
    }
    Ok(Some((task, Reading::Random(bytes[body_at..end].to_vec()), end)))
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
}

impl Replication {
    pub const fn new() -> Self {
        Self(State::Off)
    }

    /// Enter `mode` with an empty log. `EINVAL` for an unknown mode.
    pub fn set(&mut self, mode: u32) -> Result<(), Errno> {
        self.0 = match mode {
            MODE_OFF => State::Off,
            MODE_RECORD => State::Recording { log: VecDeque::new(), overflowed: false },
            MODE_REPLAY => {
                State::Replaying(Replay { partial: Vec::new(), readings: BTreeMap::new(), diverged: None })
            }
            _ => return Err(Errno::EINVAL),
        };
        Ok(())
    }

    fn record(&mut self, entry: Vec<u8>) {
        let State::Recording { log, overflowed } = &mut self.0 else {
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
        let State::Recording { log, overflowed } = &mut self.0 else {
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
        while let Some((task, reading, len)) = parse(&replay.partial[parsed..])? {
            replay.readings.entry(task).or_default().push_back(reading);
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

    /// The reading of `clock_id` for `task`: from `read`, the host's clock,
    /// unless the machine replays.
    pub fn clock(
        &mut self,
        task: (u32, u32),
        clock_id: u32,
        read: impl FnOnce() -> Result<(i64, i64), Errno>,
    ) -> Result<(i64, i64), Errno> {
        if let State::Replaying(replay) = &mut self.0 {
            return replay.take(task, |reading| match reading {
                Reading::Clock { clock_id: id, sec, nsec } if *id == clock_id => Some((*sec, *nsec)),
                _ => None,
            });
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

/// See [`Replication::clock`]. A read of the kernel's own goes to `read`.
pub fn clock_for_current_task(
    clock_id: u32,
    read: impl FnOnce() -> Result<(i64, i64), Errno>,
) -> Result<(i64, i64), Errno> {
    match current_task() {
        Some(task) => with(|replication| replication.clock(task, clock_id, read)),
        None => read(),
    }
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
        assert_eq!(off.diverged(), None);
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
    fn bytes_that_are_not_a_log_are_refused() {
        let mut replay = Replication::new();
        replay.set(MODE_REPLAY).unwrap();
        assert_eq!(replay.feed(&[3, 0, 0]), Err(Errno::EINVAL));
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
