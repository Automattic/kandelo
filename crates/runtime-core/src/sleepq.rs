//! Sleep queue for the in-thread kernel.
//!
//! A thread that runs a syscall directly (in its own Worker, under the big
//! kernel lock) and finds it must block registers here, arms its per-thread
//! [`WakeWord`], releases the lock and sleeps on the word. Kernel code that
//! makes the wait condition change wakes the matching sleepers. This is the
//! classic Unix `sleep(chan)` / `wakeup(chan)` pair: the wait channel is a
//! [`WaitChannel`] value, and a woken sleeper re-runs its syscall from the
//! top, so a spurious wakeup only costs one more attempt. A thread that waits
//! for any of several things (`poll`) registers its one word on each.
//!
//! Every function here requires the caller to hold the big kernel lock; the
//! table is plain data protected by it. Waking does not need the sleeper's
//! cooperation: [`WakeWord::wake`] stores and notifies, so a waker never
//! blocks.
use alloc::vec::Vec;
use core::cell::UnsafeCell;
#[cfg(not(all(target_arch = "wasm32", target_feature = "atomics")))]
use crate::kernel_sync::Futex;
use crate::kernel_sync::WakeWord;

/// What a direct sleeper waits for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitChannel {
    /// Readiness of kernel pipe `idx` (both directions share one channel).
    Pipe(u32),
    /// The counter of eventfd backing `idx` (readers and writers share one
    /// channel).
    EventFd(u32),
    /// A connection queued on the listening socket with this accept token
    /// (`wakeup::alloc_accept_wake_idx`).
    Accept(u32),
    /// A candidate for the epoll instance with this backing index, which has
    /// a waiter (`epoll::WaitLease`).
    Epoll(u32),
    /// Process `pid` closed a descriptor. A `poll` names its descriptors by
    /// number, so it looks at them again, as the channel's retries do.
    Descriptors(u32),
    /// The kernel-owned park of this generation (`wait_park`) was decided.
    Park(u64),
    /// Only the thread's own deadline, a signal or a lifecycle change
    /// (`direct_sleep`).
    Sleep,
    /// A replay gave a turn (`replication`).
    Turn,
}

struct Sleeper {
    pid: u32,
    tid: u32,
    chan: WaitChannel,
    word: *const WakeWord,
}

/// The registered sleepers. One global instance serves the kernel; tests use
/// their own.
pub struct SleepQueue {
    sleepers: Vec<Sleeper>,
}

impl SleepQueue {
    pub const fn new() -> Self {
        Self { sleepers: Vec::new() }
    }

    /// See [`register`].
    ///
    /// # Safety
    /// `word` must stay valid until [`SleepQueue::unregister`] removes it.
    pub unsafe fn register(&mut self, pid: u32, tid: u32, chan: WaitChannel, word: &WakeWord) {
        word.arm();
        self.sleepers.push(Sleeper { pid, tid, chan, word });
    }

    pub fn unregister(&mut self, word: &WakeWord) {
        let ptr = word as *const WakeWord;
        self.sleepers.retain(|s| s.word != ptr);
    }

    fn wake_where(&self, mut pred: impl FnMut(&Sleeper) -> bool) {
        for s in self.sleepers.iter().filter(|s| pred(s)) {
            // SAFETY: registered words stay valid until unregistered, and
            // only the sleeper itself unregisters, under the kernel lock.
            unsafe { &*s.word }.wake::<PlatformFutex>();
        }
    }

    pub fn wake_pipe(&self, idx: u32) {
        self.wake_where(|s| s.chan == WaitChannel::Pipe(idx));
    }

    pub fn wake_eventfd(&self, idx: u32) {
        self.wake_where(|s| s.chan == WaitChannel::EventFd(idx));
    }

    pub fn wake_channel(&self, chan: WaitChannel) {
        self.wake_where(|s| s.chan == chan);
    }

    pub fn wake_park(&self, generation: u64) {
        self.wake_where(|s| s.chan == WaitChannel::Park(generation));
    }

    pub fn wake_process(&self, pid: u32) {
        self.wake_where(|s| s.pid == pid);
    }

    pub fn wake_task(&self, pid: u32, tid: u32) {
        self.wake_where(|s| s.pid == pid && s.tid == tid);
    }

    pub fn wake_all(&self) {
        self.wake_where(|_| true);
    }

    pub fn len(&self) -> usize {
        self.sleepers.len()
    }

    pub fn is_sleeping(&self, pid: u32, tid: u32) -> bool {
        self.sleepers.iter().any(|s| s.pid == pid && s.tid == tid)
    }
}

impl Default for SleepQueue {
    fn default() -> Self {
        Self::new()
    }
}

struct Table(UnsafeCell<SleepQueue>);

// SAFETY: every access happens with the big kernel lock held.
unsafe impl Sync for Table {}

static SLEEPERS: Table = Table(UnsafeCell::new(SleepQueue::new()));

#[cfg(all(target_arch = "wasm32", target_feature = "atomics"))]
type PlatformFutex = crate::kernel_sync::WasmFutex;
#[cfg(not(all(target_arch = "wasm32", target_feature = "atomics")))]
type PlatformFutex = NoFutex;

/// Native builds never block on these words; unit tests drive wakeups
/// through the table directly.
#[cfg(not(all(target_arch = "wasm32", target_feature = "atomics")))]
pub struct NoFutex;

#[cfg(not(all(target_arch = "wasm32", target_feature = "atomics")))]
impl Futex for NoFutex {
    fn wait(_: &core::sync::atomic::AtomicU32, _: u32) {}
    fn wake(_: &core::sync::atomic::AtomicU32, _: u32) {}
    fn relax() {}
}

fn table() -> &'static mut SleepQueue {
    // SAFETY: the big kernel lock serializes every caller; no reference
    // escapes a call.
    unsafe { &mut *SLEEPERS.0.get() }
}

/// Register `word` as sleeping on `chan` and arm it. The caller then
/// releases the kernel lock and waits on `word`, and calls [`unregister`]
/// after reacquiring the lock.
///
/// # Safety
/// `word` must stay valid until [`unregister`] removes it.
pub unsafe fn register(pid: u32, tid: u32, chan: WaitChannel, word: &WakeWord) {
    unsafe { table().register(pid, tid, chan, word) }
}

/// Remove `word` from the table (after waking, with the lock held).
pub fn unregister(word: &WakeWord) {
    table().unregister(word);
}

/// Wake every sleeper on pipe `idx`.
pub fn wake_pipe(idx: u32) {
    table().wake_pipe(idx);
}

/// Wake every sleeper on the eventfd backing `idx`.
pub fn wake_eventfd(idx: u32) {
    table().wake_eventfd(idx);
}

/// Wake every sleeper on `chan`.
pub fn wake_channel(chan: WaitChannel) {
    table().wake_channel(chan);
}

/// Wake the direct sleeper of park `generation` (see `wait_park`).
pub fn wake_park(generation: u64) {
    table().wake_park(generation);
}

/// Wake every sleeper of process `pid`.
pub fn wake_process(pid: u32) {
    table().wake_process(pid);
}

/// Wake the sleeper of task `pid`/`tid`.
pub fn wake_task(pid: u32, tid: u32) {
    table().wake_task(pid, tid);
}

/// Wake every sleeper (signal generation; host teardown).
pub fn wake_all() {
    table().wake_all();
}

/// Number of registered sleepers (diagnostics and tests).
pub fn sleeper_count() -> usize {
    table().len()
}

/// Whether task `pid`/`tid` is registered.
pub fn is_sleeping(pid: u32, tid: u32) -> bool {
    table().is_sleeping(pid, tid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakes_only_the_matching_sleepers() {
        let mut queue = SleepQueue::new();
        let (a, b, c) = (WakeWord::new(), WakeWord::new(), WakeWord::new());
        unsafe {
            queue.register(10, 10, WaitChannel::Pipe(1), &a);
            queue.register(11, 11, WaitChannel::Pipe(2), &b);
            queue.register(11, 12, WaitChannel::Pipe(1), &c);
        }
        assert!(a.is_armed() && b.is_armed() && c.is_armed(), "registering arms the word");
        assert!(queue.is_sleeping(11, 12) && !queue.is_sleeping(10, 11));

        queue.wake_pipe(1);
        assert!(!a.is_armed() && b.is_armed() && !c.is_armed(), "a pipe wakes only its sleepers");

        unsafe {
            queue.register(10, 10, WaitChannel::Pipe(1), &a);
        }
        queue.wake_process(11);
        assert!(a.is_armed() && !b.is_armed(), "a process wake reaches only that process");

        queue.wake_all();
        assert!(!a.is_armed(), "wake_all reaches every sleeper");
    }

    #[test]
    fn a_word_registered_on_several_channels_wakes_on_any_and_leaves_all() {
        let mut queue = SleepQueue::new();
        let word = WakeWord::new();
        let channels = [WaitChannel::Pipe(3), WaitChannel::EventFd(3), WaitChannel::Accept(3),
            WaitChannel::Epoll(3), WaitChannel::Descriptors(3)];
        for woken in channels {
            for chan in channels {
                unsafe { queue.register(1, 1, chan, &word) };
            }
            queue.wake_channel(WaitChannel::Pipe(4));
            assert!(word.is_armed(), "another pipe");
            queue.wake_channel(woken);
            assert!(!word.is_armed(), "{woken:?}");
            queue.unregister(&word);
            assert_eq!(queue.len(), 0, "one unregister removes every registration");
        }
    }

    #[test]
    fn a_task_wake_reaches_only_that_task() {
        let mut queue = SleepQueue::new();
        let (a, b) = (WakeWord::new(), WakeWord::new());
        unsafe {
            queue.register(5, 6, WaitChannel::Park(1), &a);
            queue.register(5, 7, WaitChannel::Park(2), &b);
        }
        queue.wake_task(5, 7);
        assert!(a.is_armed() && !b.is_armed());
    }

    #[test]
    fn retiring_parks_wakes_the_direct_sleepers_of_that_image() {
        // Exec and exit drop a process's parks (wait_park::retire_process);
        // a thread asleep in a direct syscall must wake to leave its park,
        // or exec waits for a thread that never reaches the channel.
        let (exec_sleeper, other, thread) = (WakeWord::new(), WakeWord::new(), WakeWord::new());
        unsafe {
            register(900_001, 900_002, WaitChannel::Park(41), &exec_sleeper);
            register(900_003, 900_003, WaitChannel::Park(42), &other);
            register(900_004, 900_005, WaitChannel::Pipe(3), &thread);
        }
        crate::wait_park::retire_process(900_001);
        crate::wait_park::retire_task(900_004, 900_005);
        assert!(!exec_sleeper.is_armed(), "the retired image's sleeper wakes");
        assert!(!thread.is_armed(), "the retired task's sleeper wakes");
        assert!(other.is_armed(), "another process's sleeper keeps sleeping");
        unregister(&exec_sleeper);
        unregister(&other);
        unregister(&thread);
    }

    #[test]
    fn unregister_removes_only_that_word() {
        let mut queue = SleepQueue::new();
        let (a, b) = (WakeWord::new(), WakeWord::new());
        unsafe {
            queue.register(1, 1, WaitChannel::Pipe(7), &a);
            queue.register(2, 2, WaitChannel::Pipe(7), &b);
        }
        queue.unregister(&a);
        assert_eq!(queue.len(), 1);
        assert!(!queue.is_sleeping(1, 1) && queue.is_sleeping(2, 2));
        queue.wake_pipe(7);
        assert!(a.is_armed(), "an unregistered word is not woken");
        assert!(!b.is_armed());
    }
}
