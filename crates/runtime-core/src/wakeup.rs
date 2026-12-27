//! Wakeup event buffer for kernel-driven poll/select notification.
//!
//! When pipe operations, listener accept queues, or AF_UNIX datagram send
//! state changes readiness, events are pushed into a global buffer. The host
//! drains this buffer after each syscall and wakes targeted waiters where an
//! identity is available or performs a bounded broad retry otherwise.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use wasm_posix_shared::wakeup_event_wire;

/// Pipe became readable (data was written, or write-end closed).
pub const WAKE_READABLE: u8 = wakeup_event_wire::TYPE_READABLE;

/// Pipe became writable (data was read, or read-end closed).
pub const WAKE_WRITABLE: u8 = wakeup_event_wire::TYPE_WRITABLE;

/// Listener accept queue received a pending connection.
pub const WAKE_ACCEPT: u8 = wakeup_event_wire::TYPE_ACCEPT;

/// AF_UNIX datagram send readiness or its immediate result changed.
///
/// Datagram writers do not have a pipe index that the host can target. The
/// host therefore retries untargeted blocked sends and issues a broad
/// readiness wake for poll/select/epoll operations when capacity,
/// associations, shutdown, close, or pathname state changes.
pub const WAKE_DATAGRAM_WRITABLE: u8 = wakeup_event_wire::TYPE_DATAGRAM_WRITABLE;

/// Advisory-lock state changed in a way that may unblock F_SETLKW waiters.
/// The host only reschedules parked channels; lock state remains in Rust.
pub const WAKE_ADVISORY_LOCK: u8 = wakeup_event_wire::TYPE_ADVISORY_LOCK;

/// A readiness change event.
#[derive(Debug, Clone, Copy)]
pub struct WakeupEvent {
    pub idx: u32,
    pub wake_type: u8,
}

struct WakeupBuffer {
    #[cfg(not(test))]
    events: UnsafeCell<Vec<WakeupEvent>>,
    next_accept_idx: UnsafeCell<u32>,
    #[cfg(not(test))]
    exchange_pending: UnsafeCell<bool>,
    #[cfg(not(test))]
    maybe_stopped: UnsafeCell<bool>,
    /// Set with `exchange_pending`; see [`take_unannounced_reports`].
    #[cfg(feature = "direct-entry")]
    exchange_unannounced: UnsafeCell<bool>,
}

unsafe impl Sync for WakeupBuffer {}

static WAKEUP_BUFFER: WakeupBuffer = WakeupBuffer {
    #[cfg(not(test))]
    events: UnsafeCell::new(Vec::new()),
    next_accept_idx: UnsafeCell::new(1),
    #[cfg(not(test))]
    exchange_pending: UnsafeCell::new(false),
    #[cfg(not(test))]
    maybe_stopped: UnsafeCell::new(false),
    #[cfg(feature = "direct-entry")]
    exchange_unannounced: UnsafeCell::new(false),
};

// Kernel Wasm execution is serialized, but native unit tests run in parallel.
// Isolate their event queues so one test cannot drain another test's wakeups.
#[cfg(test)]
std::thread_local! {
    static TEST_WAKEUP_EVENTS: core::cell::RefCell<Vec<WakeupEvent>> =
        core::cell::RefCell::new(Vec::new());
    static TEST_PTY_READINESS_CHANGED: core::cell::Cell<bool> =
        const { core::cell::Cell::new(false) };
}

/// PTYs have separate master/slave queues, rather than pipe identities. Retain
/// one coalesced readiness notification until the host takes it. This covers
/// guest-created pairs as well as the host's terminal, including hangups.
pub fn push_pty_readiness() {
    crate::wait_park::note_readiness();
    #[cfg(test)]
    TEST_PTY_READINESS_CHANGED.with(|changed| changed.set(true));
}

#[cfg(test)]
pub fn take_pty_readiness_changed() -> bool {
    TEST_PTY_READINESS_CHANGED.with(|changed| changed.replace(false))
}

#[cfg(test)]
std::thread_local! {
    static TEST_EXCHANGE_PENDING: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Kandelo exchange has notifications for the host. Coalesced like the PTY
/// flag: the host takes it only while it has exchange activity, so idle
/// machines pay nothing per syscall.
pub fn push_exchange_pending() {
    #[cfg(test)]
    TEST_EXCHANGE_PENDING.with(|pending| pending.set(true));
    #[cfg(not(test))]
    unsafe {
        *WAKEUP_BUFFER.exchange_pending.get() = true;
        #[cfg(feature = "direct-entry")]
        {
            *WAKEUP_BUFFER.exchange_unannounced.get() = true;
        }
    }
}

/// Whether this direct call must ring the kernel Worker for a report to the
/// host that is no wake record: exchange notifications, or file changes that
/// something watches. The Worker otherwise looks for them only when it is
/// entered for another reason, which may never happen.
///
/// Exchange notifications are announced once, because a host without exchange
/// activity leaves them pending.
#[cfg(all(feature = "direct-entry", not(test)))]
#[inline]
pub fn take_unannounced_reports() -> bool {
    // Every direct call asks, so the usual answer costs two loads.
    let exchange = WAKEUP_BUFFER.exchange_unannounced.get();
    if unsafe { *exchange } {
        unsafe { *exchange = false };
        return true;
    }
    crate::fs_changes::has_pending()
}

pub fn take_exchange_pending() -> bool {
    #[cfg(test)]
    return TEST_EXCHANGE_PENDING.with(|pending| pending.replace(false));
    #[cfg(not(test))]
    unsafe {
        core::mem::replace(&mut *WAKEUP_BUFFER.exchange_pending.get(), false)
    }
}

#[cfg(test)]
std::thread_local! {
    static TEST_MAYBE_STOPPED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Whether a process may be stopped. Set by every stop, and cleared by
/// whoever looked at the process table and found none, so that a machine
/// without stopped processes never looks.
pub fn maybe_stopped() -> bool {
    #[cfg(test)]
    return TEST_MAYBE_STOPPED.with(|stopped| stopped.get());
    #[cfg(not(test))]
    unsafe {
        *WAKEUP_BUFFER.maybe_stopped.get()
    }
}

pub fn set_maybe_stopped(value: bool) {
    #[cfg(test)]
    TEST_MAYBE_STOPPED.with(|stopped| stopped.set(value));
    #[cfg(not(test))]
    unsafe {
        *WAKEUP_BUFFER.maybe_stopped.get() = value;
    }
}

/// Allocate a host-visible readiness token for a listening socket.
pub fn alloc_accept_wake_idx() -> u32 {
    let next = unsafe { &mut *WAKEUP_BUFFER.next_accept_idx.get() };
    if *next == 0 {
        *next = 1;
    }
    let idx = *next;
    *next = if idx >= i32::MAX as u32 { 1 } else { idx + 1 };
    idx
}

/// Push a wakeup event into the global buffer.
pub fn push(idx: u32, wake_type: u8) {
    use wasm_posix_shared::epoll::*;
    if wake_type == wakeup_event_wire::TYPE_PROCESS_STOPPED {
        set_maybe_stopped(true);
    }
    // A pipe's readiness changed: a transfer parked on it re-executes on the
    // next settle (`crate::wait_retry`). The host still receives the event
    // for the waits it continues to own.
    if wake_type == WAKE_READABLE || wake_type == WAKE_WRITABLE {
        crate::wait_park::note_pipe_ready(idx);
        // In-thread kernel: threads sleeping inside a direct syscall on this
        // pipe re-run it. Same event, same producers, so no path that changes
        // pipe readiness can miss them.
        #[cfg(feature = "direct-entry")]
        crate::sleepq::wake_pipe(idx);
    }
    if wake_type == WAKE_ACCEPT {
        crate::wait_park::note_source_ready(crate::wait_queue::WakeSource::Accept(idx));
        #[cfg(feature = "direct-entry")]
        crate::sleepq::wake_channel(crate::sleepq::WaitChannel::Accept(idx));
    }
    let (source, events) = match wake_type {
        WAKE_READABLE => (
            crate::epoll::Source::Pipe(idx, wake_type),
            EPOLLIN | EPOLLRDNORM | EPOLLRDHUP,
        ),
        WAKE_WRITABLE => (
            crate::epoll::Source::Pipe(idx, wake_type),
            EPOLLOUT | EPOLLWRNORM | EPOLLWRBAND,
        ),
        WAKE_ACCEPT => (crate::epoll::Source::Accept(idx), EPOLLIN | EPOLLRDNORM),
        _ => (crate::epoll::Source::Accept(0), 0),
    };
    if events != 0 {
        crate::epoll::notify(source, events);
    }
    // Kandelo exchange streams are FIFOs whose other end is the host; a
    // change to one is an exchange notification too. One relaxed load when
    // no stream exists.
    crate::exchange::streams::on_wake(idx, wake_type);
    // So may a change of any other pipe whose far end is outside the machine.
    if crate::outside_pipes::on_wake(idx, wake_type) {
        return;
    }
    #[cfg(test)]
    {
        TEST_WAKEUP_EVENTS.with(|events| {
            events.borrow_mut().push(WakeupEvent { idx, wake_type });
        });
        return;
    }

    #[cfg(not(test))]
    let events = unsafe { &mut *WAKEUP_BUFFER.events.get() };
    #[cfg(not(test))]
    events.push(WakeupEvent { idx, wake_type });
}

/// A fence signaled, a DRM sync object gained a fence, or a sync-object
/// eventfd fired: parked waiters on those objects must retry. Carried as a
/// `TYPE_READABLE` record whose reserved index names no pipe, so it has none
/// of a pipe event's side effects and hosts apply only their broad retry.
pub fn push_fence_ready() {
    append_coalesced(wakeup_event_wire::IDX_FENCE_READY, WAKE_READABLE);
}

/// A timerfd expired. Its waiters may be blocked in host-owned
/// epoll/poll/select/read retries that no pipe token identifies, so this
/// travels as the same untargeted record as [`push_fence_ready`]: hosts
/// apply only their broad retry, and each retried wait re-evaluates the
/// timerfd's real expiration count in the kernel.
pub fn push_timer_expired() {
    append_coalesced(wakeup_event_wire::IDX_FENCE_READY, WAKE_READABLE);
    set_timer_expiry_unreported(true);
}

/// An indexed candidate reached the epoll with backing index `instance`,
/// which has a waiter, including nested/sibling-only targets or a concurrent
/// ADD to an empty set. Reuse the existing coalesced broad-readiness record:
/// the host need not mirror or enumerate registrations to arrange a retry.
/// This does not notify epoll again. Threads asleep in an in-thread
/// `epoll_wait` on this instance wake here.
pub fn push_epoll_ready(instance: usize) {
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_channel(crate::sleepq::WaitChannel::Epoll(instance as u32));
    #[cfg(not(feature = "direct-entry"))]
    let _ = instance;
    crate::wait_park::with(|parks| parks.note_epoll_ready());
    append_coalesced(wakeup_event_wire::IDX_FENCE_READY, WAKE_READABLE);
}

/// The counter of eventfd backing `idx` changed in a way a blocked reader or
/// writer can observe. Like a timer expiry it has no pipe token, so it is the
/// same untargeted record: hosts apply their broad retry. It is raised inside
/// the syscall that changed the counter, so that syscall's own completion
/// drains it. Threads asleep on this eventfd in the in-thread kernel wake
/// here, as a pipe's do in [`push`].
pub fn push_eventfd_changed(idx: usize) {
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_eventfd(idx as u32);
    crate::wait_park::note_source_ready(crate::wait_queue::WakeSource::EventFd(idx as u32));
    push_device_readable();
}

/// A kernel device with no pipe token can now satisfy a parked read or poll.
pub fn push_device_readable() {
    append_coalesced(wakeup_event_wire::IDX_FENCE_READY, WAKE_READABLE);
}

/// The kernel queued a signal for another process, in whose name the host may
/// still hold a poll. The kernel can do so while the host collects wait
/// completions, so it asks for a drain as a timer expiry does.
pub fn push_signal_queued() {
    push_device_readable();
    set_timer_expiry_unreported(true);
}

/// [`crate::device_notice`] has something for the host. A notice queued while
/// the host collects wait completions (a deadline that passed) has no later
/// drain to wait for, so it asks for one as a timer expiry does.
pub fn push_device_notice() {
    append_coalesced(wakeup_event_wire::IDX_DEVICE_NOTICE, WAKE_READABLE);
    set_timer_expiry_unreported(true);
}

/// The kernel did itself all that [`push_device_notice`] asked for.
pub fn withdraw_device_notice() {
    let withdraw = |events: &mut Vec<WakeupEvent>| {
        let before = events.len();
        events.retain(|e| e.idx != wakeup_event_wire::IDX_DEVICE_NOTICE);
        if events.len() < before && !asks_for_a_drain(events) {
            set_timer_expiry_unreported(false);
        }
    };
    #[cfg(test)]
    TEST_WAKEUP_EVENTS.with(|events| withdraw(&mut events.borrow_mut()));
    #[cfg(not(test))]
    withdraw(unsafe { &mut *WAKEUP_BUFFER.events.get() });
}

/// Whether one of `events` is a report that [`take_unreported_timer_expiry`]
/// stands for.
fn asks_for_a_drain(events: &[WakeupEvent]) -> bool {
    events.iter().any(|e| e.idx >= wakeup_event_wire::IDX_DEVICE_NOTICE && e.wake_type == WAKE_READABLE)
}

#[cfg(test)]
std::thread_local! {
    static TEST_TIMER_EXPIRY_UNREPORTED: core::cell::Cell<bool> =
        const { core::cell::Cell::new(false) };
}
#[cfg(not(test))]
struct TimerExpiryFlag(UnsafeCell<bool>);
#[cfg(not(test))]
unsafe impl Sync for TimerExpiryFlag {}
#[cfg(not(test))]
static TIMER_EXPIRY_UNREPORTED: TimerExpiryFlag = TimerExpiryFlag(UnsafeCell::new(false));

fn set_timer_expiry_unreported(value: bool) {
    #[cfg(test)]
    TEST_TIMER_EXPIRY_UNREPORTED.with(|flag| flag.set(value));
    #[cfg(not(test))]
    unsafe {
        *TIMER_EXPIRY_UNREPORTED.0.get() = value;
    }
}

/// Consume the note that a timer expiry's wake record is queued and the
/// host has not been told to come back for it.
///
/// WHY: expiries are accounted while the host collects wait completions,
/// and the host also collects them right after draining a batch of wake
/// records (on `TYPE_WAIT_COMPLETE`). A record queued there would sit until
/// some later syscall drains the queue, while the waiter it should wake
/// stays blocked. `kernel_wait_next_timeout_ns` therefore answers 0 once for
/// it, so the host's kernel timer re-enters at once and drains it. Once, not
/// for as long as the record is queued: a host that collects completions on
/// that timer without also draining wake records must not be made to spin.
/// Draining the record clears the note as well.
pub fn take_unreported_timer_expiry() -> bool {
    #[cfg(test)]
    let was = TEST_TIMER_EXPIRY_UNREPORTED.with(|flag| flag.replace(false));
    #[cfg(not(test))]
    let was = unsafe { core::mem::replace(&mut *TIMER_EXPIRY_UNREPORTED.0.get(), false) };
    was
}

/// A timer deadline was armed that may be earlier than the one the host's
/// single kernel timer is waiting for. `TYPE_WAIT_COMPLETE` makes the host
/// collect wait completions, which ends by re-reading
/// `kernel_wait_next_timeout_ns` and re-arming that timer; with nothing
/// decided, the collection itself is a no-op.
pub fn push_timer_deadline_changed() {
    append_coalesced(0, wakeup_event_wire::TYPE_WAIT_COMPLETE);
}

/// A GPU device drained records from its outbox, or lost a context: a
/// `kandelo.kgpu.v2` request that waits (for room, or a renderer) may now
/// succeed or fail for good. Like [`push_fence_ready`] it names nothing, and
/// the request runs again from the start.
pub fn push_kgpu_outbox_changed() {
    append_coalesced(wakeup_event_wire::IDX_FENCE_READY, WAKE_READABLE);
}

/// Append one record unless an identical one is already queued. Safe from
/// destructors that run while a test thread's storage is torn down.
fn append_coalesced(idx: u32, wake_type: u8) {
    if idx == wakeup_event_wire::IDX_FENCE_READY {
        crate::wait_park::note_readiness();
    }
    let add = |events: &mut Vec<WakeupEvent>| {
        if !events.iter().any(|e| e.idx == idx && e.wake_type == wake_type) {
            events.push(WakeupEvent { idx, wake_type });
        }
    };
    #[cfg(test)]
    {
        let _ = TEST_WAKEUP_EVENTS.try_with(|events| add(&mut events.borrow_mut()));
    }
    #[cfg(not(test))]
    add(unsafe { &mut *WAKEUP_BUFFER.events.get() });
}

/// Urgent input schedules receive-side waits and reports priority to epoll.
pub(crate) fn push_urgent(pipe_idx: u32) {
    crate::wait_park::note_pipe_ready(pipe_idx);
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_pipe(pipe_idx);
    crate::epoll::notify(
        crate::epoll::Source::Pipe(pipe_idx, WAKE_READABLE),
        wasm_posix_shared::epoll::EPOLLPRI,
    );
    append_coalesced(pipe_idx, WAKE_READABLE);
}

/// Push an accept-readiness event for a listening socket.
pub fn push_accept(accept_idx: u32) {
    push(accept_idx, WAKE_ACCEPT);
}

/// Notify the host that AF_UNIX datagram send readiness or its immediate
/// outcome may have changed.
pub fn push_datagram_writable() {
    crate::wait_park::note_readiness();
    push(0, WAKE_DATAGRAM_WRITABLE);
}

/// Notify runtimes that parked advisory-lock requests should be retried.
pub fn push_advisory_lock() {
    push(0, WAKE_ADVISORY_LOCK);
    // Kernel-parked lock requests re-execute on the next settle.
    crate::wait_park::note_advisory_lock_changed();
}

/// In-thread kernel: drop queued pipe readiness and advisory-lock records
/// when no wait can consume them (the host reported no parked request and
/// the kernel holds no park). Their in-kernel effects (direct sleepers,
/// kernel parks, epoll candidates) happened at push time; the records only
/// drive retries of parked requests. Other records stay queued for the host,
/// device notices among them: those are for the host itself, not for a wait.
#[cfg(all(feature = "direct-entry", not(test)))]
pub fn discard_unconsumed_wait_events() {
    let events = unsafe { &mut *WAKEUP_BUFFER.events.get() };
    events.retain(|e| {
        e.idx == wakeup_event_wire::IDX_DEVICE_NOTICE
            || !matches!(e.wake_type, WAKE_READABLE | WAKE_WRITABLE | WAKE_ADVISORY_LOCK)
    });
}

/// Number of queued wake records, without draining them.

pub fn pending() -> u32 {
    #[cfg(test)]
    {
        return TEST_WAKEUP_EVENTS.with(|events| events.borrow().len() as u32);
    }

    #[cfg(not(test))]
    return unsafe { &*WAKEUP_BUFFER.events.get() }.len() as u32;
}

/// Drain all pending wakeup events, writing them to the output buffer.
/// Returns the number of events written.
///
/// Each event uses [`wakeup_event_wire`]: idx (u32 LE) + wake_type (u8).
pub fn drain(out: &mut [u8], max_events: u32) -> u32 {
    #[cfg(test)]
    {
        return TEST_WAKEUP_EVENTS.with(|events| {
            drain_events(&mut events.borrow_mut(), out, max_events)
        });
    }

    #[cfg(not(test))]
    let events = unsafe { &mut *WAKEUP_BUFFER.events.get() };
    #[cfg(not(test))]
    return drain_events(events, out, max_events);
}

fn drain_events(events: &mut Vec<WakeupEvent>, out: &mut [u8], max_events: u32) -> u32 {
    let count = events.len().min(max_events as usize);
    let max_by_buf = out.len() / wakeup_event_wire::RECORD_BYTES;
    let count = count.min(max_by_buf);

    for i in 0..count {
        let ev = &events[i];
        let offset = i * wakeup_event_wire::RECORD_BYTES;
        let idx_bytes = ev.idx.to_le_bytes();
        out[offset + wakeup_event_wire::IDX_OFFSET
            ..offset + wakeup_event_wire::IDX_OFFSET + wakeup_event_wire::IDX_BYTES]
            .copy_from_slice(&idx_bytes);
        out[offset + wakeup_event_wire::TYPE_OFFSET] = ev.wake_type;
    }

    // Preserve events that did not fit this host drain. Lifecycle wakeups
    // share this channel with readiness events, so dropping overflow could
    // strand a stopped or resumed process indefinitely.
    events.drain(..count);
    if !asks_for_a_drain(events) {
        set_timer_expiry_unreported(false);
    }
    count as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset() {
        TEST_WAKEUP_EVENTS.with(|events| events.borrow_mut().clear());
        let next = unsafe { &mut *WAKEUP_BUFFER.next_accept_idx.get() };
        *next = 1;
    }

    #[test]
    fn a_pipe_that_the_kernel_serves_itself_is_none_of_the_hosts_business() {
        use crate::outside_pipes::{self, Owner};
        reset();
        let watched = [(910_001, WAKE_READABLE), (910_002, WAKE_WRITABLE)];
        let told = || {
            for pipe in [910_001, 910_002] {
                push(pipe, WAKE_READABLE);
                push(pipe, WAKE_WRITABLE);
            }
            TEST_WAKEUP_EVENTS.with(|events| events.borrow().iter().filter(|event| event.idx / 10 == 91_000).count())
        };
        outside_pipes::watch(watched, Owner::Host(910_000));
        assert_eq!(told(), 0);
        outside_pipes::unwatch(watched);
        assert_eq!(told(), 4);
    }

    #[test]
    fn a_withdrawn_notice_asks_for_nothing() {
        reset();
        take_unreported_timer_expiry();
        push_device_notice();
        withdraw_device_notice();
        assert_eq!(pending(), 0);
        assert!(!take_unreported_timer_expiry());

        // Another report still asks for a drain.
        push_device_notice();
        push_timer_expired();
        withdraw_device_notice();
        assert_eq!(pending(), 1);
        assert!(take_unreported_timer_expiry());
    }

    #[test]
    fn test_push_and_drain() {
        reset();

        push(5, WAKE_READABLE);
        push(10, WAKE_WRITABLE);
        push_accept(12);
        push_datagram_writable();
        push_advisory_lock();

        let mut buf = [0u8; 25];
        let count = drain(&mut buf, 10);
        assert_eq!(count, 5);

        // Event 0: pipe_idx=5, WAKE_READABLE
        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 5);
        assert_eq!(buf[4], WAKE_READABLE);

        // Event 1: pipe_idx=10, WAKE_WRITABLE
        assert_eq!(u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]), 10);
        assert_eq!(buf[9], WAKE_WRITABLE);

        // Event 2: idx=12, WAKE_ACCEPT
        assert_eq!(u32::from_le_bytes([buf[10], buf[11], buf[12], buf[13]]), 12);
        assert_eq!(buf[14], WAKE_ACCEPT);

        // Event 3: broad datagram-writable readiness change.
        assert_eq!(u32::from_le_bytes([buf[15], buf[16], buf[17], buf[18]]), 0);
        assert_eq!(buf[19], WAKE_DATAGRAM_WRITABLE);

        // Event 4: machine-wide advisory lock state changed.
        assert_eq!(u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]), 0);
        assert_eq!(buf[24], WAKE_ADVISORY_LOCK);

        // Buffer should be empty now
        let count2 = drain(&mut buf, 10);
        assert_eq!(count2, 0);
    }

    #[test]
    fn test_push_always_records_events() {
        reset();

        push(1, WAKE_READABLE);

        let mut buf = [0u8; 10];
        let count = drain(&mut buf, 10);
        assert_eq!(count, 1);
        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 1);
        assert_eq!(buf[4], WAKE_READABLE);
    }

    #[test]
    fn test_drain_respects_max() {
        reset();

        push(1, WAKE_READABLE);
        push(2, WAKE_WRITABLE);
        push(3, WAKE_READABLE);

        let mut buf = [0u8; 25];
        let count = drain(&mut buf, 2);
        assert_eq!(count, 2);

        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 1);
        assert_eq!(buf[4], WAKE_READABLE);
        assert_eq!(u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]), 2);
        assert_eq!(buf[9], WAKE_WRITABLE);

        // The event that did not fit remains queued for the next drain.
        buf.fill(0);
        let count2 = drain(&mut buf, 10);
        assert_eq!(count2, 1);
        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 3);
        assert_eq!(buf[4], WAKE_READABLE);
    }

    #[test]
    fn lifecycle_transitions_emit_exactly_one_wakeup_each() {
        use crate::process::Process;
        use wasm_posix_shared::signal::SIGTSTP;
        use wasm_posix_shared::wait::{WAKE_PROCESS_CONTINUED, WAKE_PROCESS_STOPPED};

        reset();
        let mut proc = Process::new(77);
        assert!(proc.record_stop(SIGTSTP));
        assert!(!proc.record_stop(SIGTSTP));
        assert!(proc.record_continue());
        assert!(!proc.record_continue());

        let mut buf = [0u8; 10];
        assert_eq!(drain(&mut buf, 2), 2);
        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 77);
        assert_eq!(buf[4], WAKE_PROCESS_STOPPED as u8);
        assert_eq!(u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]), 77);
        assert_eq!(buf[9], WAKE_PROCESS_CONTINUED as u8);
    }
}
