//! What becomes ready, and what that leaves to do.
//!
//! A pipe, a listener, a lock or a device says here that it changed. That
//! wakes who waits for it in the kernel: parked calls, threads asleep in an
//! in-thread call, epoll. The host waits for nothing of it. It only hears
//! that the kernel has wait completions or device notices for it
//! ([`host_work`]).

use core::cell::UnsafeCell;
use wasm_posix_shared::settled;

/// Pipe became readable (data was written, or write-end closed).
pub const WAKE_READABLE: u8 = 1;

/// Pipe became writable (data was read, or read-end closed).
pub const WAKE_WRITABLE: u8 = 2;

/// Listener accept queue received a pending connection.
pub const WAKE_ACCEPT: u8 = 4;


struct Wakeups {
    next_accept_idx: UnsafeCell<u32>,
    /// `settled` bits that no host has taken yet.
    #[cfg(not(test))]
    host_work: UnsafeCell<u32>,
}

unsafe impl Sync for Wakeups {}

static WAKEUPS: Wakeups = Wakeups {
    next_accept_idx: UnsafeCell::new(1),
    #[cfg(not(test))]
    host_work: UnsafeCell::new(0),
};

// Native unit tests run in parallel, so each thread has its own.
#[cfg(test)]
std::thread_local! {
    static TEST_PUSHED: core::cell::RefCell<alloc::vec::Vec<(u32, u8)>> = const { core::cell::RefCell::new(alloc::vec::Vec::new()) };
    static TEST_HOST_WORK: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    static TEST_PTY_READINESS_CHANGED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// What [`push`] was told since the last look.
#[cfg(test)]
pub fn take_pushed() -> alloc::vec::Vec<(u32, u8)> {
    TEST_PUSHED.with(|pushed| core::mem::take(&mut *pushed.borrow_mut()))
}

/// What is left for the host, as `settled` bits.
pub fn host_work() -> u32 {
    #[cfg(test)]
    return TEST_HOST_WORK.with(|work| work.get());
    // SAFETY: the kernel lock is held.
    #[cfg(not(test))]
    unsafe {
        *WAKEUPS.host_work.get()
    }
}

fn set_host_work(work: u32) {
    #[cfg(test)]
    let _ = TEST_HOST_WORK.try_with(|left| left.set(work));
    // SAFETY: the kernel lock is held.
    #[cfg(not(test))]
    unsafe {
        *WAKEUPS.host_work.get() = work;
    }
}

/// The host goes to do all of it now.
pub fn take_host_work() -> u32 {
    let work = host_work();
    set_host_work(0);
    set_timer_expiry_unreported(false);
    work
}

/// There are wait completions for the host to collect.
pub fn push_completions() {
    set_host_work(host_work() | settled::COMPLETIONS);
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

/// Allocate a host-visible readiness token for a listening socket.
pub fn alloc_accept_wake_idx() -> u32 {
    let next = unsafe { &mut *WAKEUPS.next_accept_idx.get() };
    if *next == 0 {
        *next = 1;
    }
    let idx = *next;
    *next = if idx >= i32::MAX as u32 { 1 } else { idx + 1 };
    idx
}

/// Pipe or listener `idx` changed as `wake_type` says.
pub fn push(idx: u32, wake_type: u8) {
    use wasm_posix_shared::epoll::*;
    // A pipe's readiness changed: a transfer parked on it re-executes on the
    // next settle (`crate::wait_retry`).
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
    // change to one can let its request go on. One relaxed load when
    // no stream exists.
    crate::exchange::streams::on_wake(idx, wake_type);
    // So may a change of any other pipe whose far end is outside the computer.
    crate::outside_pipes::on_wake(idx, wake_type);
    #[cfg(test)]
    TEST_PUSHED.with(|pushed| pushed.borrow_mut().push((idx, wake_type)));
}

/// A fence signaled, a DRM sync object gained a fence, or a sync-object
/// eventfd fired. No index names these: every call that waits for one of them
/// runs again.
pub fn push_fence_ready() {
    crate::wait_park::note_readiness();
}

/// A timerfd expired. The host collects wait completions then, and has to
/// settle once more for who waits for the timerfd.
pub fn push_timer_expired() {
    crate::wait_park::note_readiness();
    set_timer_expiry_unreported(true);
}

/// An indexed candidate reached the epoll with backing index `instance`,
/// which has a waiter, including nested/sibling-only targets or a concurrent
/// ADD to an empty set. This does not notify epoll again. Threads asleep in an
/// in-thread `epoll_wait` on this instance wake here.
pub fn push_epoll_ready(instance: usize) {
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_channel(crate::sleepq::WaitChannel::Epoll(instance as u32));
    #[cfg(not(feature = "direct-entry"))]
    let _ = instance;
    crate::wait_park::note_readiness();
}

/// The counter of eventfd backing `idx` changed in a way a blocked reader or
/// writer can observe. Threads asleep on this eventfd in the in-thread kernel
/// wake here, as a pipe's do in [`push`].
pub fn push_eventfd_changed(idx: usize) {
    #[cfg(feature = "direct-entry")]
    crate::sleepq::wake_eventfd(idx as u32);
    crate::wait_park::note_source_ready(crate::wait_queue::WakeSource::EventFd(idx as u32));
    push_device_readable();
}

/// A kernel device with no pipe token can now satisfy a parked read or poll.
pub fn push_device_readable() {
    crate::wait_park::note_readiness();
    #[cfg(test)]
    let _ = TEST_PUSHED.try_with(|pushed| pushed.borrow_mut().push((u32::MAX, WAKE_READABLE)));
}

/// The kernel queued a signal for another process. The kernel can do so while
/// the host collects wait completions, so it asks for a settle as a timer
/// expiry does.
pub fn push_signal_queued() {
    push_timer_expired();
}

/// [`crate::device_notice`] has something for the host. A notice queued while
/// the host collects wait completions (a deadline that passed) has no later
/// settle to wait for, so it asks for one as a timer expiry does.
pub fn push_device_notice() {
    set_host_work(host_work() | settled::NOTICES);
    set_timer_expiry_unreported(true);
}

/// The kernel did itself all that [`push_device_notice`] asked for.
pub fn withdraw_device_notice() {
    set_host_work(host_work() & !settled::NOTICES);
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

/// Whether a timer expired, or a notice came, and nobody settled since.
///
/// WHY: expiries are accounted while the host collects wait completions, which
/// is the last step of a settle. Who waits for the timer would stay blocked
/// until some later entry. `kernel_wait_next_timeout_ns` therefore answers 0
/// once for it, so the host's timer enters again at once. Once: a host that
/// collects completions on that timer without a settle must not be made to
/// spin.
pub fn take_unreported_timer_expiry() -> bool {
    #[cfg(test)]
    let was = TEST_TIMER_EXPIRY_UNREPORTED.with(|flag| flag.replace(false));
    #[cfg(not(test))]
    let was = unsafe { core::mem::replace(&mut *TIMER_EXPIRY_UNREPORTED.0.get(), false) };
    was
}

/// A timer deadline was armed that may be earlier than the one the host's
/// single kernel timer is waiting for. To collect wait completions ends with a
/// look at `kernel_wait_next_timeout_ns`, which arms that timer anew.
pub fn push_timer_deadline_changed() {
    push_completions();
}

/// A GPU device drained records from its outbox, or lost a context: a
/// `kandelo.kgpu.v2` request that waits (for room, or a renderer) may now
/// succeed or fail for good. It runs again from the start.
pub fn push_kgpu_outbox_changed() {
    push_device_readable();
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
}

/// Push an accept-readiness event for a listening socket.
pub fn push_accept(accept_idx: u32) {
    push(accept_idx, WAKE_ACCEPT);
}

/// Whether an AF_UNIX datagram can be sent, or its immediate outcome, may have
/// changed.
pub fn push_datagram_writable() {
    crate::wait_park::note_readiness();
}

/// Who waits for an advisory lock tries again.
pub fn push_advisory_lock() {
    crate::wait_park::note_advisory_lock_changed();
    #[cfg(test)]
    let _ = TEST_PUSHED.try_with(|pushed| pushed.borrow_mut().push((0, WAKE_ADVISORY_LOCK)));
}

/// How [`push_advisory_lock`] looks to a test.
#[cfg(test)]
pub const WAKE_ADVISORY_LOCK: u8 = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_hears_once_of_what_is_left_for_it() {
        take_host_work();
        push(5, WAKE_READABLE);
        push_eventfd_changed(3);
        push_advisory_lock();
        push_datagram_writable();
        assert_eq!(host_work(), 0, "who waits for these waits in the kernel");

        push_device_notice();
        push_timer_deadline_changed();
        assert_eq!(host_work(), settled::NOTICES | settled::COMPLETIONS);
        withdraw_device_notice();
        assert!(take_unreported_timer_expiry());
        assert_eq!(take_host_work(), settled::COMPLETIONS);
        assert_eq!(host_work(), 0);

        push_timer_expired();
        take_host_work();
        assert!(!take_unreported_timer_expiry(), "a settle looked for who waits");
    }
}
