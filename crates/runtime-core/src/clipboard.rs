//! `/dev/kandelo/clipboard` — host clipboard text offered to a guest agent.
//!
//! The device carries one thing: the clipboard text the host most recently
//! offered. A guest agent (kclipd on the Sway desktops) reads each offer
//! and turns it into the desktop's Wayland selection, then writes an
//! acknowledgement the host reads back. The record layout and constants
//! live in [`kandelo_shared::clipboard`].
//!
//! ## Semantics
//!
//! - **Latest wins.** The kernel holds at most one unread offer. A new offer
//!   replaces an unread one, because a clipboard is one value, not a queue;
//!   the replaced offer's acknowledgement reads back as `-ECANCELED`. Once the
//!   agent starts reading a record, that record is finished first: a reader
//!   never sees two offers interleaved.
//! - **One record per read.** A `read()` never crosses from one record into
//!   the next, and a buffer shorter than the record streams through it. The
//!   device, not the open file description, holds the record being read —
//!   like a FIFO, two descriptors of the owner share one stream. That keeps
//!   the state computer-wide (the kernel is one instance), so `fork()` needs
//!   no per-descriptor clipboard state.
//! - **Blocking.** With no record to read, `read()` fails with `EAGAIN`: the
//!   host returns that to an `O_NONBLOCK` caller and parks a blocking one,
//!   and the host's offer wakes parked readers. `poll()` reports `POLLIN`
//!   only when a record is readable.
//! - **Single owner.** One process at a time may hold the device open, so
//!   only the agent ever sees pasted text; another process gets `EBUSY`.
//!   When the owner closes its last descriptor or exits, the unread offer
//!   and any partly read record are dropped, so the text does not outlive
//!   its reader.
//!
//! ## Telling the owner of the computer
//!
//! An offer and a request for the desktop's next selection come with a request
//! of the owner ([`crate::computer_request`]). Each ends exactly once: when the
//! agent answers, when it goes away, when a newer offer replaces the first, or
//! when its deadline passes. A notice then says that the request can go on,
//! and [`outcome`] how it ended.
//!
//! The owner also hears, without the text, whether there is an agent and that
//! the desktop has a copy which no request asked for (`KIND_CLIPBOARD`).
//!
//! The kernel copies the text once from the host and frees it when the
//! agent has read it; it never logs it.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicI32, Ordering};

use kandelo_shared::clipboard::{
    ACK_NO_AGENT, ACK_SIZE, ACK_SUPERSEDED, DEFAULT_WAIT_MS, KIND_GUEST_TEXT, KIND_OFFER_TEXT, MAX_TEXT_BYTES,
    RECORD_HEADER_SIZE, RECORD_VERSION,
};
use kandelo_shared::device_notice_wire::{
    CLIPBOARD_ALONE, CLIPBOARD_COPIED, CLIPBOARD_SHARED, KIND_CLIPBOARD, KIND_COMPUTER_REQUEST,
};
use kandelo_shared::Errno;

use crate::process::HostIO;
use crate::wait_queue::MonotonicNs;

/// Owning pid of `/dev/kandelo/clipboard`, or `-1` if nobody holds it.
pub static CLIPBOARD_OWNER: AtomicI32 = AtomicI32::new(-1);

/// What a request waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// The agent's answer to the offer with this sequence number.
    Answer(u32),
    /// The desktop's next selection.
    Selection,
}

struct Waiter {
    /// The number of the owner's request.
    request: u32,
    wanted: Wanted,
    deadline: MonotonicNs,
}

struct State {
    /// The newest offer, waiting to be read: (seq, text).
    pending: Option<(u32, Vec<u8>)>,
    /// The record being read: header + payload, and how much was read.
    reading: Option<(Vec<u8>, usize)>,
    /// Sequence number of the newest offer, 0 before the first.
    latest_seq: u32,
    /// The desktop's latest selection as the agent reported it, for the
    /// owner to copy out.
    guest_text: Option<Vec<u8>>,
    /// What the owner was told last (`CLIPBOARD_*`), and of how many copies.
    told: i32,
    copies: u32,
    waiters: Vec<Waiter>,
    /// For requests that no longer wait and have not heard so: 0 or a negative
    /// errno.
    outcomes: BTreeMap<u32, i32>,
}

struct GlobalClipboard(UnsafeCell<State>);
// SAFETY: the kernel is single-threaded; this mirrors the other device
// globals (`mouse::GLOBAL`).
unsafe impl Sync for GlobalClipboard {}

static GLOBAL: GlobalClipboard = GlobalClipboard(UnsafeCell::new(State {
    pending: None,
    reading: None,
    latest_seq: 0,
    guest_text: None,
    told: CLIPBOARD_ALONE,
    copies: 0,
    waiters: Vec::new(),
    outcomes: BTreeMap::new(),
}));

fn state() -> &'static mut State {
    // SAFETY: see `GlobalClipboard`.
    unsafe { &mut *GLOBAL.0.get() }
}

/// End the wait of every request that `done` picks with `status`.
fn settle(status: i32, done: impl Fn(&Waiter) -> bool) {
    let State { waiters, outcomes, .. } = state();
    waiters.retain(|waiter| {
        let settled = done(waiter);
        if settled {
            outcomes.insert(waiter.request, status);
            crate::device_notice::push_once(KIND_COMPUTER_REQUEST, waiter.request);
        }
        !settled
    });
}

/// Tell the owner what its user can do now. Each copy is news.
fn tell(now: i32) {
    let st = state();
    if now == st.told && now != CLIPBOARD_COPIED {
        return;
    }
    st.told = now;
    st.copies = if now == CLIPBOARD_COPIED { next_id(st.copies) } else { st.copies };
    crate::device_notice::push(KIND_CLIPBOARD, st.copies, now);
}

/// How the wait of `request` ended, or `None` if it goes on.
pub fn outcome(request: u32) -> Option<i32> {
    state().outcomes.remove(&request)
}

/// Nobody wants to know any more what becomes of `request`. An offer stays.
pub fn forget(request: u32) {
    let st = state();
    st.waiters.retain(|waiter| waiter.request != request);
    st.outcomes.remove(&request);
}

/// `timeout_ms` from now, or the default wait for 0.
pub fn deadline(host: &mut dyn HostIO, timeout_ms: u32) -> Result<MonotonicNs, Errno> {
    let timeout_ms = if timeout_ms == 0 { DEFAULT_WAIT_MS } else { timeout_ms };
    let deadline = crate::wait_park::now_ns(host)?.saturating_add(i64::from(timeout_ms) * 1_000_000);
    crate::wakeup::push_timer_deadline_changed();
    Ok(deadline)
}

/// The next positive `i32` after `id`, which is what programs know.
fn next_id(id: u32) -> u32 {
    if id >= i32::MAX as u32 { 1 } else { id + 1 }
}

/// When the host has to come back for a waiter whose time is up.
pub fn next_deadline() -> Option<MonotonicNs> {
    state().waiters.iter().map(|waiter| waiter.deadline).min()
}

/// Answer the waiters whose time is up with `-ETIMEDOUT`.
pub fn expire(now: MonotonicNs) {
    settle(-(Errno::ETIMEDOUT as i32), |waiter| waiter.deadline <= now);
}

/// Let `request` wait for the next selection that the agent reports, until
/// `deadline`.
pub fn await_selection(request: u32, deadline: MonotonicNs) {
    state().waiters.push(Waiter { request, wanted: Wanted::Selection, deadline });
}

/// Whether an agent shares the host's clipboard with the desktop.
pub fn has_agent() -> bool {
    CLIPBOARD_OWNER.load(Ordering::SeqCst) != -1
}

/// Claim the device for `pid`. Re-opens by the owner are allowed.
pub fn acquire_or_busy(pid: u32) -> Result<(), Errno> {
    let pid = pid as i32;
    let owner = CLIPBOARD_OWNER.load(Ordering::SeqCst);
    if owner != -1 && owner != pid {
        return Err(Errno::EBUSY);
    }
    CLIPBOARD_OWNER.store(pid, Ordering::SeqCst);
    if owner == -1 {
        tell(CLIPBOARD_SHARED);
    }
    Ok(())
}

/// Release the device if `pid` owns it, dropping any text it had not read.
/// Idempotent: safe from `close` and from process exit.
pub fn release(pid: u32) {
    if CLIPBOARD_OWNER
        .compare_exchange(pid as i32, -1, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let st = state();
        st.pending = None;
        st.reading = None;
        st.guest_text = None;
        settle(ACK_NO_AGENT, |waiter| waiter.wanted != Wanted::Selection);
        tell(CLIPBOARD_ALONE);
    }
}

/// Offer `text` as the new clipboard contents, for `request`. Returns the
/// offer's sequence number. Its [`outcome`] is 0 once the agent installed the
/// selection, or a negative errno: the agent's own, [`ACK_SUPERSEDED`],
/// [`ACK_NO_AGENT`], or `-ETIMEDOUT` at `deadline`. Fails with `ENXIO` when no
/// agent holds the device, `EMSGSIZE` over [`MAX_TEXT_BYTES`], and `EINVAL`
/// for text that is not UTF-8.
pub fn offer(text: &[u8], request: u32, deadline: MonotonicNs) -> Result<u32, Errno> {
    if !has_agent() {
        return Err(Errno::ENXIO);
    }
    if text.len() > MAX_TEXT_BYTES as usize {
        return Err(Errno::EMSGSIZE);
    }
    if core::str::from_utf8(text).is_err() {
        return Err(Errno::EINVAL);
    }
    settle(ACK_SUPERSEDED, |waiter| waiter.wanted != Wanted::Selection);
    let st = state();
    let seq = next_id(st.latest_seq);
    st.latest_seq = seq;
    st.pending = Some((seq, text.to_vec()));
    st.waiters.push(Waiter { request, wanted: Wanted::Answer(seq), deadline });
    crate::epoll::notify(
        crate::epoll::Source::Device(crate::syscalls::VirtualDevice::Clipboard.host_handle()),
        0x41,
    );
    crate::wakeup::push_device_readable();
    Ok(seq)
}

/// True when a `read()` would return data: drives `POLLIN`.
pub fn has_data() -> bool {
    let st = state();
    st.reading.is_some() || st.pending.is_some()
}

/// Copy the next bytes of the current record into `buf`, starting the next
/// record if none is in progress. Fails with `EAGAIN` when there is nothing
/// to read, and never returns bytes from two records in one call.
pub fn read_into(buf: &mut [u8]) -> Result<usize, Errno> {
    let st = state();
    if st.reading.is_none() {
        let (seq, text) = st.pending.take().ok_or(Errno::EAGAIN)?;
        let mut record = Vec::with_capacity(RECORD_HEADER_SIZE as usize + text.len());
        for word in [RECORD_VERSION, KIND_OFFER_TEXT, seq, text.len() as u32] {
            record.extend_from_slice(&word.to_le_bytes());
        }
        record.extend_from_slice(&text);
        st.reading = Some((record, 0));
    }
    if buf.is_empty() {
        return Ok(0);
    }
    let (record, cursor) = st.reading.as_mut().expect("record in progress");
    let n = core::cmp::min(buf.len(), record.len() - *cursor);
    buf[..n].copy_from_slice(&record[*cursor..*cursor + n]);
    *cursor += n;
    if *cursor == record.len() {
        st.reading = None;
    }
    Ok(n)
}

/// A `write()` from the agent: an acknowledgement (`ACK_SIZE` bytes) or a
/// whole `KIND_GUEST_TEXT` record (header + text) reporting the desktop's
/// new selection. One write carries exactly one of them; anything else is
/// `EINVAL`, and text over the cap is `EMSGSIZE` (never truncated).
pub fn write_from_agent(buf: &[u8]) -> Result<usize, Errno> {
    if buf.len() == ACK_SIZE as usize {
        return write_ack(buf);
    }
    if buf.len() < RECORD_HEADER_SIZE as usize {
        return Err(Errno::EINVAL);
    }
    let word = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
    let (version, kind, len) = (word(0), word(1), word(3) as usize);
    if version != RECORD_VERSION
        || kind != KIND_GUEST_TEXT
        || len != buf.len() - RECORD_HEADER_SIZE as usize
    {
        return Err(Errno::EINVAL);
    }
    if len > MAX_TEXT_BYTES as usize {
        return Err(Errno::EMSGSIZE);
    }
    let text = &buf[RECORD_HEADER_SIZE as usize..];
    if core::str::from_utf8(text).is_err() {
        return Err(Errno::EINVAL);
    }
    let st = state();
    st.guest_text = Some(text.to_vec());
    let asked = st.waiters.iter().any(|waiter| waiter.wanted == Wanted::Selection);
    settle(0, |waiter| waiter.wanted == Wanted::Selection);
    tell(if asked { CLIPBOARD_SHARED } else { CLIPBOARD_COPIED });
    Ok(buf.len())
}

/// The desktop's latest selection, or `None` if the agent reported none or has
/// closed the device since.
pub fn selection() -> Option<&'static [u8]> {
    state().guest_text.as_deref()
}

/// The same for a user who asks for it now, and then has it.
pub fn take_copy() -> Option<&'static [u8]> {
    let text = selection();
    if text.is_some() {
        tell(CLIPBOARD_SHARED);
    }
    text
}

/// Take an acknowledgement `{u32 seq, i32 status}` from the agent. The
/// status must be 0 or a negative errno. An answer for an offer that already
/// ended (replaced, or out of time) is accepted and ignored.
pub fn write_ack(buf: &[u8]) -> Result<usize, Errno> {
    if buf.len() != ACK_SIZE as usize {
        return Err(Errno::EINVAL);
    }
    let seq = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let status = i32::from_le_bytes(buf[4..8].try_into().unwrap());
    if status > 0 {
        return Err(Errno::EINVAL);
    }
    settle(status, |waiter| waiter.wanted == Wanted::Answer(seq));
    // The desktop has the host's text now, not its own copy.
    if status == 0 && seq == state().latest_seq {
        tell(CLIPBOARD_SHARED);
    }
    Ok(buf.len())
}

/// Forget everything, including the sequence counter. Tests only.
#[cfg(test)]
pub fn reset_for_test() {
    CLIPBOARD_OWNER.store(-1, Ordering::SeqCst);
    let st = state();
    st.pending = None;
    st.reading = None;
    st.latest_seq = 0;
    st.guest_text = None;
    st.told = CLIPBOARD_ALONE;
    st.copies = 0;
    st.waiters.clear();
    st.outcomes.clear();
    let _ = crate::device_notice::take(usize::MAX);
}

/// The device state is computer-global, so every test that touches it —
/// here and in `syscalls` — takes this lock.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use super::TEST_LOCK as LOCK;

    const SOON: MonotonicNs = 1_000;

    /// The requests that can go on since the last call, and how each ended.
    fn ended() -> Vec<(u32, i32)> {
        crate::device_notice::take(usize::MAX)
            .into_iter()
            .filter(|notice| notice.kind != KIND_CLIPBOARD)
            .map(|notice| {
                assert_eq!((notice.kind, notice.status), (KIND_COMPUTER_REQUEST, 0));
                (notice.id, outcome(notice.id).expect("it has ended"))
            })
            .collect()
    }

    /// What the owner heard since the last call, as (`CLIPBOARD_*`, copy).
    fn told() -> Vec<(i32, u32)> {
        crate::device_notice::take(usize::MAX)
            .into_iter()
            .filter(|notice| notice.kind == KIND_CLIPBOARD)
            .map(|notice| (notice.status, notice.id))
            .collect()
    }

    fn header(buf: &[u8]) -> [u32; 4] {
        let w = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
        [w(0), w(1), w(2), w(3)]
    }

    #[test]
    fn offer_without_an_owner_is_enxio() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert_eq!(offer(b"x", 1, SOON), Err(Errno::ENXIO));
    }

    #[test]
    fn offer_reads_as_one_framed_record() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        let seq = offer("héllo".as_bytes(), 1, SOON).unwrap();
        assert!(has_data());
        let mut buf = [0u8; 64];
        let n = read_into(&mut buf).unwrap();
        assert_eq!(n, 16 + "héllo".len());
        assert_eq!(header(&buf), [RECORD_VERSION, KIND_OFFER_TEXT, seq, 6]);
        assert_eq!(&buf[16..n], "héllo".as_bytes());
        assert!(!has_data());
        assert_eq!(read_into(&mut buf), Err(Errno::EAGAIN));
    }

    #[test]
    fn a_short_buffer_streams_through_the_record() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        offer(b"abcdefgh", 1, SOON).unwrap();
        let mut got = Vec::new();
        let mut chunk = [0u8; 5];
        while let Ok(n) = read_into(&mut chunk) {
            got.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(got.len(), 24);
        assert_eq!(&got[16..], b"abcdefgh");
    }

    #[test]
    fn latest_wins_and_a_record_is_never_interleaved() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        offer(b"first", 1, SOON).unwrap();
        offer(b"second", 2, SOON).unwrap();
        assert_eq!(ended(), [(1, ACK_SUPERSEDED)]);

        // Start reading `second`, then a third offer arrives mid-record.
        let mut part = [0u8; 10];
        assert_eq!(read_into(&mut part).unwrap(), 10);
        let third = offer(b"third", 3, SOON).unwrap();
        // The rest of `second` comes first, and stops at its end.
        let mut rest = [0u8; 64];
        let n = read_into(&mut rest).unwrap();
        assert_eq!(&rest[n - 6..n], b"second");
        assert_eq!(n, 16 + 6 - 10);
        // Then `third`, whole.
        let n = read_into(&mut rest).unwrap();
        assert_eq!(header(&rest)[2], third);
        assert_eq!(&rest[16..n], b"third");
        assert_eq!(ended(), [(2, ACK_SUPERSEDED)]);
    }

    fn guest_record(text: &[u8]) -> Vec<u8> {
        let mut r = Vec::new();
        for w in [RECORD_VERSION, KIND_GUEST_TEXT, 0, text.len() as u32] {
            r.extend_from_slice(&w.to_le_bytes());
        }
        r.extend_from_slice(text);
        r
    }

    #[test]
    fn agent_reports_the_desktop_selection_for_copy_out() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        assert_eq!(selection(), None);
        await_selection(9, SOON);
        let rec = guest_record("copied in foot ✓".as_bytes());
        assert_eq!(write_from_agent(&rec), Ok(rec.len()));
        assert_eq!(ended(), [(9, 0)]);
        assert_eq!(selection(), Some("copied in foot ✓".as_bytes()));
        // A second report replaces the first; nobody waits for it.
        write_from_agent(&guest_record(b"second")).unwrap();
        assert_eq!(ended(), []);
        assert_eq!(selection(), Some(&b"second"[..]));
        // Acknowledgements still go through the same write.
        let seq = offer(b"x", 1, SOON).unwrap();
        let mut ack = [0u8; 8];
        ack[..4].copy_from_slice(&seq.to_le_bytes());
        assert_eq!(write_from_agent(&ack), Ok(8));
        assert_eq!(ended(), [(1, 0)]);
        // The agent going away drops the text it reported.
        release(7);
        assert_eq!(selection(), None);
    }

    #[test]
    fn the_owner_hears_of_an_agent_and_of_copies_it_did_not_ask_for() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        acquire_or_busy(7).unwrap();
        assert_eq!(told(), [(CLIPBOARD_SHARED, 0)]);
        // A copy key asked for this one.
        await_selection(9, SOON);
        write_from_agent(&guest_record(b"by key")).unwrap();
        assert_eq!(told(), []);
        // Nobody asked for these. Each is news, also with the same text.
        write_from_agent(&guest_record(b"by menu")).unwrap();
        write_from_agent(&guest_record(b"by menu")).unwrap();
        assert_eq!(told(), [(CLIPBOARD_COPIED, 1), (CLIPBOARD_COPIED, 2)]);
        assert_eq!(take_copy(), Some(&b"by menu"[..]));
        assert_eq!(told(), [(CLIPBOARD_SHARED, 2)]);
        // A text of the host takes the place of a copy, once it is there.
        write_from_agent(&guest_record(b"by menu")).unwrap();
        let seq = offer(b"of the host", 1, SOON).unwrap();
        assert_eq!(told(), [(CLIPBOARD_COPIED, 3)]);
        write_ack(&[seq.to_le_bytes(), 0u32.to_le_bytes()].concat()).unwrap();
        assert_eq!(told(), [(CLIPBOARD_SHARED, 3)]);
        // With the agent goes the copy.
        write_from_agent(&guest_record(b"by menu")).unwrap();
        release(7);
        assert_eq!(told(), [(CLIPBOARD_COPIED, 4), (CLIPBOARD_ALONE, 4)]);
        assert_eq!(take_copy(), None);
        assert_eq!(told(), []);
    }

    #[test]
    fn malformed_agent_writes_are_refused() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        await_selection(9, SOON);
        let mut rec = guest_record(b"abc");
        assert_eq!(write_from_agent(&rec[..10]), Err(Errno::EINVAL));
        rec[12] = 9; // len no longer matches the payload
        assert_eq!(write_from_agent(&rec), Err(Errno::EINVAL));
        let mut wrong_kind = guest_record(b"abc");
        wrong_kind[4] = KIND_OFFER_TEXT as u8;
        assert_eq!(write_from_agent(&wrong_kind), Err(Errno::EINVAL));
        assert_eq!(write_from_agent(&guest_record(&[0xff, 0xfe])), Err(Errno::EINVAL));
        let big = alloc::vec![b'a'; MAX_TEXT_BYTES as usize + 1];
        assert_eq!(write_from_agent(&guest_record(&big)), Err(Errno::EMSGSIZE));
        assert_eq!(ended(), []);
    }

    #[test]
    fn ack_round_trip() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        let seq = offer(b"x", 1, SOON).unwrap();
        assert_eq!(ended(), []);
        let mut ack = [0u8; 8];
        ack[..4].copy_from_slice(&seq.to_le_bytes());
        ack[4..].copy_from_slice(&0i32.to_le_bytes());
        assert_eq!(write_ack(&ack), Ok(8));
        assert_eq!(ended(), [(1, 0)]);
        // A failure status is reported as given.
        let seq2 = offer(b"y", 2, SOON).unwrap();
        ack[..4].copy_from_slice(&seq2.to_le_bytes());
        ack[4..].copy_from_slice(&(-(Errno::EIO as i32)).to_le_bytes());
        write_ack(&ack).unwrap();
        assert_eq!(ended(), [(2, -(Errno::EIO as i32))]);
        // Malformed acknowledgements are refused.
        assert_eq!(write_ack(&ack[..7]), Err(Errno::EINVAL));
        ack[4..].copy_from_slice(&5i32.to_le_bytes());
        assert_eq!(write_ack(&ack), Err(Errno::EINVAL));
        // An answer to an offer that has ended, or never was, says nothing.
        ack[4..].copy_from_slice(&0i32.to_le_bytes());
        for seq in [0, seq2, seq2 + 1] {
            ack[..4].copy_from_slice(&seq.to_le_bytes());
            assert_eq!(write_ack(&ack), Ok(8));
        }
        assert_eq!(ended(), []);
    }

    #[test]
    fn a_question_nobody_answers_ends_at_its_deadline() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        assert_eq!(next_deadline(), None);
        await_selection(9, 30);
        let seq = offer(b"x", 1, 20).unwrap();
        assert_eq!(next_deadline(), Some(20));
        expire(19);
        assert_eq!(ended(), []);
        expire(20);
        assert_eq!(ended(), [(1, -(Errno::ETIMEDOUT as i32))]);
        assert_eq!(next_deadline(), Some(30));
        // The agent may still take the text; its late answer is ignored.
        assert!(has_data());
        let mut ack = [0u8; 8];
        ack[..4].copy_from_slice(&seq.to_le_bytes());
        assert_eq!(write_ack(&ack), Ok(8));
        expire(31);
        assert_eq!(ended(), [(9, -(Errno::ETIMEDOUT as i32))]);
        assert_eq!(next_deadline(), None);
    }

    #[test]
    fn a_request_that_ended_hears_nothing() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        await_selection(9, SOON);
        offer(b"x", 1, SOON).unwrap();
        forget(9);
        forget(1);
        assert_eq!(next_deadline(), None);
        write_from_agent(&guest_record(b"abc")).unwrap();
        assert_eq!(ended(), []);
        assert!(has_data(), "the offer stays");
    }

    #[test]
    fn cap_and_utf8_are_enforced() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        let big = alloc::vec![b'a'; MAX_TEXT_BYTES as usize + 1];
        assert_eq!(offer(&big, 1, SOON), Err(Errno::EMSGSIZE));
        assert!(offer(&big[..MAX_TEXT_BYTES as usize], 1, SOON).is_ok());
        assert_eq!(offer(&[0xff, 0xfe], 1, SOON), Err(Errno::EINVAL));
    }

    #[test]
    fn single_owner_and_release_drops_unread_text() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        acquire_or_busy(7).unwrap();
        acquire_or_busy(7).unwrap();
        assert_eq!(acquire_or_busy(8), Err(Errno::EBUSY));
        offer(b"secret", 1, SOON).unwrap();
        release(8); // not the owner: no effect
        assert!(has_data());
        release(7);
        assert!(!has_data());
        assert_eq!(ended(), [(1, ACK_NO_AGENT)]);
        assert_eq!(offer(b"x", 1, SOON), Err(Errno::ENXIO));
        acquire_or_busy(8).unwrap();
        let mut buf = [0u8; 32];
        assert_eq!(read_into(&mut buf), Err(Errno::EAGAIN));
    }
}
