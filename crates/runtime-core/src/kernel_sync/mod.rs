//! Synchronization for kernel instances that share one memory.
//!
//! In the in-thread kernel design every process Worker instantiates the
//! kernel module against the one shared kernel memory and runs syscalls in
//! its own thread. These primitives serialize those instances:
//!
//! - [`KernelLock`] is the big kernel lock: a futex word that holds its
//!   owner's id, and a recursion depth. The uncontended path is one
//!   compare-exchange, which also records the owner.
//!   Under contention a caller spins for a bounded time, as a Solaris adaptive
//!   mutex does while the holder runs, and then sleeps on the word.
//! - [`WakeWord`] is a per-thread sleep word. A thread that must block inside
//!   a syscall arms its word while it holds the lock, releases the lock,
//!   and sleeps until a waker sets the word. Arming before release is what
//!   makes the handoff free of lost wakeups: a waker that runs between the
//!   release and the wait has already set the word, so the wait returns at
//!   once. As with Linux's big kernel lock, a sleeper gives the lock up and
//!   takes it back on wakeup, so code that blocks does not need rewriting.
//!
//! The waiting primitive is a [`Futex`] implementation: Wasm
//! `memory.atomic.wait32`/`notify` in the kernel, `loom` in model checks,
//! and a spin-yield emulation for native unit tests.
//!
//! Lives in runtime-core behind `direct-entry` so the experiment adds no
//! workspace crate (every SDK package's cache key hashes the workspace
//! manifest and lock file). Its unit tests run in runtime-core with the
//! feature on, and again with the loom models in `tests/kernel-sync`, which
//! includes this module by path so loom stays out of the workspace.
#![allow(unexpected_cfgs)]

#[cfg(any(feature = "lock-order", test))]
pub mod lock_order;

#[cfg(loom)]
use loom::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(loom))]
use core::sync::atomic::{AtomicU32, Ordering};

/// Thread identity used as the lock owner. Zero means "no owner".
pub type ThreadId = u32;

/// Blocking primitive over a 32-bit word.
pub trait Futex {
    /// Sleep while `*word == expected`. May return spuriously.
    fn wait(word: &AtomicU32, expected: u32);
    /// Wake up to `count` sleepers on `word`.
    fn wake(word: &AtomicU32, count: u32);
    /// One iteration of a spin loop.
    fn relax();
    /// Stop: the lock is poisoned. Must not return or unwind into kernel
    /// code. Wasm overrides this with a trap (the kernel's panic handler is
    /// not a trap); native and model builds panic.
    fn abort() -> ! {
        panic!("kernel lock poisoned");
    }
}

/// A [`Futex`] that can also wait for a bounded time.
pub trait TimedFutex: Futex {
    /// Sleep while `*word == expected`, for at most `timeout_ns`. May return
    /// early, for any reason or none; the caller reads its clock again.
    fn wait_for(word: &AtomicU32, expected: u32, timeout_ns: i64);
}

/// The lock word is free.
const UNLOCKED: u32 = 0;
/// Set in a held lock word when a thread sleeps on it (or a host observer
/// waits on it), so the release must wake.
pub const WAITERS: u32 = 1 << 31;
/// The holder's [`ThreadId`] bits of a held lock word.
pub const OWNER_MASK: u32 = !WAITERS;
/// The word of a poisoned lock: the waiters mark with no owner, a value no
/// held word has. [`KernelLock::poison`] stores it, and nothing changes the
/// word after that: the word itself says the lock is poisoned. Changing the
/// word matters as much as the wake that follows it: a thread that marked
/// the word and is about to sleep on the value it saw then finds a different
/// value and returns at once, where a poison that only set a flag could slip
/// its wake in before that sleep and leave the thread asleep forever.
pub const POISONED: u32 = WAITERS;

/// Spin iterations before sleeping on a contended lock. Kernel critical
/// sections are short (a syscall handler, typically one to a few
/// microseconds), so a bounded spin usually wins the lock without a
/// sleep/wake round trip, which costs several microseconds in every engine.
pub const DEFAULT_SPINS: u32 = 2000;

/// The big kernel lock.
///
/// `state` names its holder: 0 when free, otherwise the holder's
/// [`ThreadId`], with [`WAITERS`] set once a thread may be asleep on the word
/// (the encoding of a priority-inheritance futex word, as in Linux's
/// `FUTEX_LOCK_PI` and the BSDs' `umtx` mutexes). Taking the lock and
/// recording who holds it are therefore one compare-exchange: there is no
/// moment at which the lock is held but its holder unknown, so a host that
/// learns a thread is gone can always tell whether it died holding the lock
/// ([`KernelLock::owner`]). Thread ids must be nonzero and below [`WAITERS`].
///
/// `depth` makes the lock recursive for its holder; only the holder reads or
/// writes it.
#[repr(C)]
pub struct KernelLock {
    state: AtomicU32,
    depth: AtomicU32,
    /// Number of acquisitions that had to sleep (diagnostics).
    sleeps: AtomicU32,
    /// The holder a poisoned lock had, with [`WAITERS`] set so it is nonzero
    /// (the state word then reads [`POISONED`]). Written before the word
    /// changes, so a thread that sees [`POISONED`] can name the dead holder.
    dead_holder: AtomicU32,
}

/// Depth saved by [`KernelLock::release_all`] and restored by
/// [`KernelLock::reacquire`].
#[must_use]
pub struct SavedDepth(u32);

impl KernelLock {
    #[cfg(not(loom))]
    pub const fn new() -> Self {
        Self {
            state: AtomicU32::new(UNLOCKED),
            depth: AtomicU32::new(0),
            sleeps: AtomicU32::new(0),
            dead_holder: AtomicU32::new(0),
        }
    }

    #[cfg(loom)]
    pub fn new() -> Self {
        Self {
            state: AtomicU32::new(UNLOCKED),
            depth: AtomicU32::new(0),
            sleeps: AtomicU32::new(0),
            dead_holder: AtomicU32::new(0),
        }
    }

    /// Address of the state word, for hosts that wait on the lock with
    /// JavaScript `Atomics` on the same memory.
    pub fn state_word(&self) -> &AtomicU32 {
        &self.state
    }

    /// Prepare to wait for a release without taking the lock (a host
    /// observer that waits on [`KernelLock::state_word`] outside this
    /// protocol, such as a Worker supervisor waiting for a Worker to leave
    /// the kernel before it terminates it). A held lock is marked
    /// [`WAITERS`], so its release wakes the observer; a release of a lock
    /// with no mark does not wake. Returns the word value to wait on, or
    /// [`UNLOCKED`] when the lock is free and the observer should look again
    /// now. A poisoned lock returns [`POISONED`], whose owner bits are 0:
    /// nothing will release it, so the observer must not wait. A spurious
    /// mark costs the next release one wake call, as in any futex mutex.
    pub fn prepare_to_observe(&self) -> u32 {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            if state == UNLOCKED || state & WAITERS != 0 {
                return state;
            }
            match self.state.compare_exchange(state, state | WAITERS, Ordering::Relaxed, Ordering::Acquire) {
                Ok(_) => return state | WAITERS,
                Err(now) => state = now,
            }
        }
    }

    /// Mark the lock unusable and wake every waiter, which then aborts.
    /// Called for a holder that trapped inside kernel code: as with a robust
    /// futex's dead owner, but the kernel cannot repair a half-done update,
    /// so the truthful outcome is that every later acquisition fails.
    /// [`KernelLock::owner`] keeps naming the dead holder.
    pub fn poison<F: Futex>(&self) {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            if state == POISONED {
                return;
            }
            // The holder first, then the word (with release ordering), so a
            // thread that sees the POISONED word can read whom it names.
            self.dead_holder.store((state & OWNER_MASK) | WAITERS, Ordering::Relaxed);
            match self.state.compare_exchange(state, POISONED, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => state = now,
            }
        }
        F::wake(&self.state, u32::MAX);
    }

    /// Whether [`KernelLock::poison`] has run.
    pub fn is_poisoned(&self) -> bool {
        self.state.load(Ordering::Acquire) == POISONED
    }

    /// Current holder, or 0. Exact at every instant: the holder's id is in
    /// the word from the compare-exchange that takes the lock until the one
    /// that releases it, and a poisoned lock names the holder it had.
    pub fn owner(&self) -> ThreadId {
        match self.state.load(Ordering::Acquire) {
            POISONED => self.dead_holder.load(Ordering::Relaxed) & OWNER_MASK,
            state => state & OWNER_MASK,
        }
    }

    /// Whether `me` holds the lock.
    pub fn held_by(&self, me: ThreadId) -> bool {
        me != 0 && self.owner() == me
    }

    /// Recursion depth (only meaningful to the owner).
    pub fn depth(&self) -> u32 {
        self.depth.load(Ordering::Relaxed)
    }

    pub fn sleep_count(&self) -> u32 {
        self.sleeps.load(Ordering::Relaxed)
    }

    /// Acquire for `me`. Recursive for the current owner. A poisoned lock
    /// aborts, the dead holder's own later entries included: its word has
    /// no owner bits, so it never matches `me`.
    pub fn acquire<F: Futex>(&self, me: ThreadId, spins: u32) {
        debug_assert!(me != 0 && me & WAITERS == 0, "thread ids are nonzero and below bit 31");
        // Only `me` can have put `me` in the word, so this is not a race.
        if self.state.load(Ordering::Relaxed) & OWNER_MASK == me {
            self.depth.store(self.depth.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            return;
        }
        self.lock_word::<F>(me, spins);
        self.depth.store(1, Ordering::Relaxed);
    }

    /// Try once without spinning or sleeping. A poisoned lock is never free.
    pub fn try_acquire(&self, me: ThreadId) -> bool {
        if self.state.load(Ordering::Relaxed) & OWNER_MASK == me {
            self.depth.store(self.depth.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            return true;
        }
        if self
            .state
            .compare_exchange(UNLOCKED, me, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            self.depth.store(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn lock_word<F: Futex>(&self, me: ThreadId, spins: u32) {
        let mut state = match self.state.compare_exchange(UNLOCKED, me, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => return,
            Err(now) => now,
        };
        // Adaptive phase: spin while the holder is (presumably) running.
        for _ in 0..spins {
            if state == POISONED {
                F::abort();
            }
            if state == UNLOCKED {
                match self.state.compare_exchange(UNLOCKED, me, Ordering::Acquire, Ordering::Acquire) {
                    Ok(_) => return,
                    Err(now) => state = now,
                }
                continue;
            }
            F::relax();
            state = self.state.load(Ordering::Relaxed);
        }
        // Sleep phase. Mark the held word WAITERS, then sleep on exactly the
        // value seen, so any change (a release, a new holder, poison) ends
        // the wait. A release wakes every sleeper (see `unlock_word`), and
        // each one that does not win marks the word again before it sleeps,
        // so a free lock can be taken unmarked.
        let mut slept = false;
        loop {
            if state == POISONED {
                F::abort();
            }
            if state == UNLOCKED {
                match self.state.compare_exchange(UNLOCKED, me, Ordering::Acquire, Ordering::Acquire) {
                    Ok(_) => break,
                    Err(now) => {
                        state = now;
                        continue;
                    }
                }
            }
            if state & WAITERS == 0 {
                if let Err(now) =
                    self.state.compare_exchange(state, state | WAITERS, Ordering::Relaxed, Ordering::Acquire)
                {
                    state = now;
                    continue;
                }
                state |= WAITERS;
            }
            slept = true;
            F::wait(&self.state, state);
            state = self.state.load(Ordering::Acquire);
        }
        if slept {
            self.sleeps.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Release one level for `me`.
    pub fn release<F: Futex>(&self, me: ThreadId) {
        debug_assert!(self.held_by(me), "release by a thread that does not hold the lock");
        let depth = self.depth.load(Ordering::Relaxed);
        if depth > 1 {
            self.depth.store(depth - 1, Ordering::Relaxed);
            return;
        }
        self.depth.store(0, Ordering::Relaxed);
        self.unlock_word::<F>(me);
    }

    fn unlock_word<F: Futex>(&self, me: ThreadId) {
        // A compare-exchange, not a swap: the word may have become POISONED
        // (this holder was declared dead), and nothing may clear that.
        let mut state = me;
        loop {
            match self.state.compare_exchange(state, UNLOCKED, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => break,
                Err(POISONED) => return,
                Err(now) => state = now,
            }
        }
        if state & WAITERS != 0 {
            // Wake every sleeper, not one. The host also waits on this word
            // without taking part in the protocol (the Worker supervisor
            // watches it before terminating a Worker). A single wake can
            // land on such an observer, which does not mark the word again,
            // and the real sleepers then sleep on a free lock forever. Each
            // woken contender re-marks the word, so one takes the lock and
            // the rest sleep again.
            F::wake(&self.state, u32::MAX);
        }
    }

    /// Release every level held by `me` (before sleeping).
    pub fn release_all<F: Futex>(&self, me: ThreadId) -> SavedDepth {
        debug_assert!(self.held_by(me));
        let depth = self.depth.load(Ordering::Relaxed);
        self.depth.store(0, Ordering::Relaxed);
        self.unlock_word::<F>(me);
        SavedDepth(depth)
    }

    /// Take the lock back after a sleep, restoring the saved depth.
    pub fn reacquire<F: Futex>(&self, me: ThreadId, saved: SavedDepth, spins: u32) {
        self.lock_word::<F>(me, spins);
        self.depth.store(saved.0, Ordering::Relaxed);
    }

    /// Release all levels, sleep on `wake` until it is set, and reacquire.
    ///
    /// The caller must have called [`WakeWord::arm`] while holding the lock,
    /// before deciding to sleep, so a wakeup between the release and the
    /// wait is not lost.
    pub fn sleep_on<F: Futex>(&self, me: ThreadId, wake: &WakeWord, spins: u32) {
        let saved = self.release_all::<F>(me);
        wake.wait::<F>();
        self.reacquire::<F>(me, saved, spins);
    }

    /// [`Self::sleep_on`] for at most `timeout_ns`. May return before either
    /// the wakeup or the timeout, so the caller checks both again.
    pub fn sleep_on_for<F: TimedFutex>(&self, me: ThreadId, wake: &WakeWord, timeout_ns: i64, spins: u32) {
        let saved = self.release_all::<F>(me);
        if wake.is_armed() {
            F::wait_for(&wake.word, ARMED, timeout_ns);
        }
        self.reacquire::<F>(me, saved, spins);
    }
}

#[cfg(not(loom))]
impl Default for KernelLock {
    fn default() -> Self {
        Self::new()
    }
}

/// A per-thread sleep word: 0 armed (sleeping or about to), 1 woken.
#[repr(C)]
pub struct WakeWord {
    word: AtomicU32,
}

const ARMED: u32 = 0;
const WOKEN: u32 = 1;

impl WakeWord {
    #[cfg(not(loom))]
    pub const fn new() -> Self {
        Self { word: AtomicU32::new(WOKEN) }
    }

    #[cfg(loom)]
    pub fn new() -> Self {
        Self { word: AtomicU32::new(WOKEN) }
    }

    /// Arm before releasing the kernel lock to sleep.
    pub fn arm(&self) {
        self.word.store(ARMED, Ordering::Relaxed);
    }

    /// Wake this thread. Safe to call whether or not it is asleep.
    pub fn wake<F: Futex>(&self) {
        if self.word.swap(WOKEN, Ordering::Release) == ARMED {
            F::wake(&self.word, 1);
        }
    }

    /// Whether the word is armed (the thread is sleeping or about to).
    pub fn is_armed(&self) -> bool {
        self.word.load(Ordering::Relaxed) == ARMED
    }

    fn wait<F: Futex>(&self) {
        while self.word.load(Ordering::Acquire) == ARMED {
            F::wait(&self.word, ARMED);
        }
    }
}

#[cfg(not(loom))]
impl Default for WakeWord {
    fn default() -> Self {
        Self::new()
    }
}

/// `memory.atomic.wait32`/`notify` on the shared kernel memory.
#[cfg(all(target_arch = "wasm32", target_feature = "atomics", not(loom)))]
pub struct WasmFutex;

#[cfg(all(target_arch = "wasm32", target_feature = "atomics", not(loom)))]
impl Futex for WasmFutex {
    fn wait(word: &AtomicU32, expected: u32) {
        // SAFETY: `word` is a live, aligned u32 in shared linear memory.
        unsafe {
            core::arch::wasm32::memory_atomic_wait32(
                word as *const AtomicU32 as *mut i32,
                expected as i32,
                -1,
            );
        }
    }

    fn wake(word: &AtomicU32, count: u32) {
        // SAFETY: as above; notify has no memory effects beyond waking.
        unsafe {
            core::arch::wasm32::memory_atomic_notify(word as *const AtomicU32 as *mut i32, count);
        }
    }

    fn relax() {
        core::hint::spin_loop();
    }

    fn abort() -> ! {
        core::arch::wasm32::unreachable()
    }
}

/// Native emulation for unit tests: sleeping is yielding.
#[cfg(all(test, not(loom)))]
pub struct YieldFutex;

#[cfg(all(test, not(loom)))]
impl Futex for YieldFutex {
    fn wait(word: &AtomicU32, expected: u32) {
        if word.load(Ordering::Acquire) == expected {
            std::thread::yield_now();
        }
    }
    fn wake(_word: &AtomicU32, _count: u32) {}
    fn relax() {
        core::hint::spin_loop();
    }
}

/// loom model of a futex. A waiter checks the word and enqueues under one
/// mutex, and a waker marks up to `count` of the oldest waiters on that word
/// under the same mutex: the atomicity and the wake count
/// `memory.atomic.wait32`/`notify` provide. Honoring the count matters: a
/// model that woke every waiter could not find a lost single wake.
#[cfg(loom)]
pub mod loom_futex {
    use super::{AtomicU32, Futex, Ordering, TimedFutex};
    use loom::sync::{Condvar, Mutex};

    struct Waiter {
        word: usize,
        id: usize,
        woken: bool,
    }

    struct Queue {
        waiters: std::vec::Vec<Waiter>,
        next_id: usize,
    }

    loom::lazy_static! {
        static ref TABLE: (Mutex<Queue>, Condvar) =
            (Mutex::new(Queue { waiters: std::vec::Vec::new(), next_id: 0 }), Condvar::new());
    }

    pub struct LoomFutex;

    impl Futex for LoomFutex {
        fn wait(word: &AtomicU32, expected: u32) {
            let address = word as *const AtomicU32 as usize;
            let mut queue = TABLE.0.lock().unwrap();
            if word.load(Ordering::SeqCst) != expected {
                return;
            }
            let id = queue.next_id;
            queue.next_id += 1;
            queue.waiters.push(Waiter { word: address, id, woken: false });
            loop {
                queue = TABLE.1.wait(queue).unwrap();
                if let Some(at) = queue.waiters.iter().position(|w| w.id == id && w.woken) {
                    queue.waiters.remove(at);
                    return;
                }
            }
        }
        fn wake(word: &AtomicU32, count: u32) {
            let address = word as *const AtomicU32 as usize;
            let mut queue = TABLE.0.lock().unwrap();
            let mut woken = 0u32;
            for waiter in queue.waiters.iter_mut().filter(|w| w.word == address && !w.woken) {
                if woken == count {
                    break;
                }
                waiter.woken = true;
                woken += 1;
            }
            if woken > 0 {
                TABLE.1.notify_all();
            }
        }
        fn relax() {
            loom::thread::yield_now();
        }
    }

    impl TimedFutex for LoomFutex {
        /// A timeout that runs out at once: the case a model of the untimed
        /// wait does not cover. A wake that comes first is that wait.
        fn wait_for(_word: &AtomicU32, _expected: u32, _timeout_ns: i64) {
            loom::thread::yield_now();
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn poisoned_lock_refuses_every_later_acquisition() {
        let lock = KernelLock::new();
        lock.acquire::<YieldFutex>(1, 0);
        lock.poison::<YieldFutex>();
        assert!(lock.is_poisoned());
        assert!(!lock.try_acquire(2));
        assert!(!lock.try_acquire(1), "not even the dead holder's id");
        let other = std::panic::catch_unwind(|| lock.acquire::<YieldFutex>(2, 0));
        assert!(other.is_err(), "a new acquirer aborts");
        let recursive = std::panic::catch_unwind(|| lock.acquire::<YieldFutex>(1, 0));
        assert!(recursive.is_err(), "a recursive acquire aborts too");
    }

    #[test]
    fn poison_releases_a_sleeping_waiter_into_abort() {
        let lock = Arc::new(KernelLock::new());
        lock.acquire::<YieldFutex>(1, 0);
        let waiter = {
            let lock = Arc::clone(&lock);
            std::thread::spawn(move || lock.acquire::<YieldFutex>(2, 0))
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        lock.poison::<YieldFutex>();
        assert!(waiter.join().is_err(), "the waiter aborts instead of waiting forever");
    }

    /// Counts wake calls, so a test can tell whether a release woke anyone.
    struct CountingFutex;
    static WAKES: AtomicU32 = AtomicU32::new(0);
    impl Futex for CountingFutex {
        fn wait(word: &AtomicU32, expected: u32) {
            YieldFutex::wait(word, expected);
        }
        fn wake(_word: &AtomicU32, _count: u32) {
            WAKES.fetch_add(1, Ordering::Relaxed);
        }
        fn relax() {
            YieldFutex::relax();
        }
    }

    #[test]
    fn an_observer_of_a_held_lock_is_woken_by_its_release() {
        let lock = KernelLock::new();
        assert_eq!(lock.prepare_to_observe(), UNLOCKED, "a free lock: retry now");
        lock.acquire::<CountingFutex>(1, 0);
        let before = WAKES.load(Ordering::Relaxed);
        assert_eq!(lock.prepare_to_observe(), 1 | WAITERS, "wait on the marked word");
        assert_eq!(lock.prepare_to_observe(), 1 | WAITERS, "marking again is harmless");
        assert_eq!(lock.state_word().load(Ordering::Relaxed), 1 | WAITERS);
        assert_eq!(lock.owner(), 1, "the mark keeps the holder");
        lock.release::<CountingFutex>(1);
        assert_eq!(WAKES.load(Ordering::Relaxed), before + 1, "the release wakes the observer");
        assert_eq!(lock.state_word().load(Ordering::Relaxed), UNLOCKED);
        // The observer took nothing: the next acquisition is uncontended.
        assert!(lock.try_acquire(2));
        lock.release::<CountingFutex>(2);
        assert_eq!(WAKES.load(Ordering::Relaxed), before + 1, "no mark, no wake");
    }

    #[test]
    fn the_word_names_the_holder_from_the_acquiring_exchange() {
        let lock = KernelLock::new();
        assert_eq!(lock.owner(), 0);
        assert!(lock.try_acquire(7));
        // Nothing but the compare-exchange ran: the word already names 7.
        assert_eq!(lock.state_word().load(Ordering::Relaxed), 7);
        assert!(lock.held_by(7) && !lock.held_by(8) && !lock.held_by(0));
        lock.acquire::<YieldFutex>(7, 0);
        assert_eq!(lock.state_word().load(Ordering::Relaxed), 7, "recursion leaves the word alone");
        lock.release::<YieldFutex>(7);
        lock.release::<YieldFutex>(7);
        assert_eq!(lock.owner(), 0);
        // A poisoned lock keeps naming its dead holder.
        lock.acquire::<YieldFutex>(0x7fff_fffe, 0);
        lock.poison::<YieldFutex>();
        assert_eq!(lock.owner(), 0x7fff_fffe);
    }

    #[test]
    fn recursive_acquire_and_release() {
        let lock = KernelLock::new();
        lock.acquire::<YieldFutex>(7, 0);
        lock.acquire::<YieldFutex>(7, 0);
        assert!(lock.held_by(7));
        assert_eq!(lock.depth(), 2);
        lock.release::<YieldFutex>(7);
        assert!(lock.held_by(7));
        lock.release::<YieldFutex>(7);
        assert_eq!(lock.owner(), 0);
        assert!(lock.try_acquire(8));
        lock.release::<YieldFutex>(8);
    }

    #[test]
    fn release_all_restores_depth() {
        let lock = KernelLock::new();
        lock.acquire::<YieldFutex>(3, 0);
        lock.acquire::<YieldFutex>(3, 0);
        let saved = lock.release_all::<YieldFutex>(3);
        assert_eq!(lock.owner(), 0);
        assert!(lock.try_acquire(4));
        lock.release::<YieldFutex>(4);
        lock.reacquire::<YieldFutex>(3, saved, 0);
        assert_eq!(lock.depth(), 2);
        lock.release::<YieldFutex>(3);
        lock.release::<YieldFutex>(3);
        assert_eq!(lock.owner(), 0);
    }

    #[test]
    fn mutual_exclusion_under_threads() {
        let lock = Arc::new(KernelLock::new());
        let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let threads: Vec<_> = (1..=8)
            .map(|id| {
                let lock = lock.clone();
                let counter = counter.clone();
                std::thread::spawn(move || {
                    for _ in 0..20_000 {
                        lock.acquire::<YieldFutex>(id, 50);
                        // Non-atomic read-modify-write made safe by the lock.
                        let v = counter.load(Ordering::Relaxed);
                        counter.store(v + 1, Ordering::Relaxed);
                        lock.release::<YieldFutex>(id);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 8 * 20_000);
    }
}
