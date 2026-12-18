//! Synchronization for kernel instances that share one memory.
//!
//! In the in-thread kernel design every process Worker instantiates the
//! kernel module against the one shared kernel memory and runs syscalls in
//! its own thread. These primitives serialize those instances:
//!
//! - [`KernelLock`] is the big kernel lock: a futex-style word with an owner
//!   and a recursion depth. The uncontended path is one compare-exchange.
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

const UNLOCKED: u32 = 0;
const LOCKED: u32 = 1;
const CONTENDED: u32 = 2;

/// Spin iterations before sleeping on a contended lock. Kernel critical
/// sections are short (a syscall handler, typically one to a few
/// microseconds), so a bounded spin usually wins the lock without a
/// sleep/wake round trip, which costs several microseconds in every engine.
pub const DEFAULT_SPINS: u32 = 2000;

/// The big kernel lock.
///
/// `state` is Drepper's three-state futex mutex ("Futexes Are Tricky",
/// mutex 2). `owner` and `depth` make the lock recursive for one thread and
/// let diagnostics name the holder. Only the owner reads or writes `depth`.
#[repr(C)]
pub struct KernelLock {
    state: AtomicU32,
    owner: AtomicU32,
    depth: AtomicU32,
    /// Number of acquisitions that had to sleep (diagnostics).
    sleeps: AtomicU32,
    /// Nonzero once a holder died inside kernel code: the state it was
    /// mutating is unknown, so no thread may take the lock again.
    poisoned: AtomicU32,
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
            owner: AtomicU32::new(0),
            depth: AtomicU32::new(0),
            sleeps: AtomicU32::new(0),
            poisoned: AtomicU32::new(0),
        }
    }

    #[cfg(loom)]
    pub fn new() -> Self {
        Self {
            state: AtomicU32::new(UNLOCKED),
            owner: AtomicU32::new(0),
            depth: AtomicU32::new(0),
            sleeps: AtomicU32::new(0),
            poisoned: AtomicU32::new(0),
        }
    }

    /// Address of the state word, for hosts that take the lock with
    /// JavaScript `Atomics` on the same memory.
    pub fn state_word(&self) -> &AtomicU32 {
        &self.state
    }

    /// Prepare to wait for the lock without taking it (a host observer that
    /// waits on [`KernelLock::state_word`] outside this protocol, such as the
    /// kernel Worker deferring an entry). A held lock is marked contended,
    /// so its release wakes the observer; an observer that only watched the
    /// word would see a release only at its own timeout, because a release
    /// of an uncontended lock does not wake. Returns the state to wait on
    /// ([`CONTENDED`]), or [`UNLOCKED`] when the lock is free and the
    /// observer should retry now. A spurious contended mark costs the next
    /// release one wake call, as in any three-state futex mutex.
    pub fn prepare_to_observe(&self) -> u32 {
        match self
            .state
            .compare_exchange(LOCKED, CONTENDED, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => CONTENDED,
            Err(state) => state,
        }
    }

    /// Mark the lock unusable and wake every waiter, which then aborts.
    /// Called for a holder that trapped inside kernel code: as with a robust
    /// futex's dead owner, but the kernel cannot repair a half-done update,
    /// so the truthful outcome is that every later acquisition fails.
    pub fn poison<F: Futex>(&self) {
        self.poisoned.store(1, Ordering::Release);
        F::wake(&self.state, u32::MAX);
    }

    /// Whether [`KernelLock::poison`] has run.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire) != 0
    }

    fn check_poison<F: Futex>(&self) {
        if self.is_poisoned() {
            F::abort();
        }
    }

    /// Current owner, or 0.
    pub fn owner(&self) -> ThreadId {
        self.owner.load(Ordering::Relaxed)
    }

    /// Whether `me` holds the lock.
    pub fn held_by(&self, me: ThreadId) -> bool {
        self.owner.load(Ordering::Relaxed) == me && me != 0
    }

    /// Recursion depth (only meaningful to the owner).
    pub fn depth(&self) -> u32 {
        self.depth.load(Ordering::Relaxed)
    }

    pub fn sleep_count(&self) -> u32 {
        self.sleeps.load(Ordering::Relaxed)
    }

    /// Acquire for `me`. Recursive for the current owner.
    pub fn acquire<F: Futex>(&self, me: ThreadId, spins: u32) {
        debug_assert!(me != 0, "thread id 0 is reserved");
        self.check_poison::<F>();
        if self.owner.load(Ordering::Relaxed) == me {
            // Only `me` can have stored `me`, so this is not a race.
            self.depth.store(self.depth.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            return;
        }
        self.lock_word::<F>(spins);
        self.owner.store(me, Ordering::Relaxed);
        self.depth.store(1, Ordering::Relaxed);
    }

    /// Try once without spinning or sleeping.
    pub fn try_acquire(&self, me: ThreadId) -> bool {
        if self.is_poisoned() {
            return false;
        }
        if self.owner.load(Ordering::Relaxed) == me {
            self.depth.store(self.depth.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            return true;
        }
        if self
            .state
            .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            self.owner.store(me, Ordering::Relaxed);
            self.depth.store(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn lock_word<F: Futex>(&self, spins: u32) {
        self.check_poison::<F>();
        if self
            .state
            .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return;
        }
        // Adaptive phase: spin while the holder is (presumably) running.
        for _ in 0..spins {
            self.check_poison::<F>();
            if self.state.load(Ordering::Relaxed) == UNLOCKED
                && self
                    .state
                    .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                return;
            }
            F::relax();
        }
        // Sleep phase. Once we have marked the word CONTENDED we must keep
        // taking it as CONTENDED, because we cannot know whether another
        // sleeper remains.
        let mut slept = false;
        while self.state.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {
            slept = true;
            F::wait(&self.state, CONTENDED);
            self.check_poison::<F>();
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
        self.owner.store(0, Ordering::Relaxed);
        self.unlock_word::<F>();
    }

    fn unlock_word<F: Futex>(&self) {
        if self.state.swap(UNLOCKED, Ordering::Release) == CONTENDED {
            // Wake every sleeper, not one. The host also waits on this word
            // without taking part in the protocol (the kernel Worker watches
            // it before retrying deferred entries or terminating a Worker).
            // A single wake can land on such an observer, which does not mark
            // the word contended again, and the real sleepers then sleep on a
            // free lock forever. Each woken contender re-marks the word, so
            // one takes the lock and the rest sleep again.
            F::wake(&self.state, u32::MAX);
        }
    }

    /// Release every level held by `me` (before sleeping).
    pub fn release_all<F: Futex>(&self, me: ThreadId) -> SavedDepth {
        debug_assert!(self.held_by(me));
        let depth = self.depth.load(Ordering::Relaxed);
        self.depth.store(0, Ordering::Relaxed);
        self.owner.store(0, Ordering::Relaxed);
        self.unlock_word::<F>();
        SavedDepth(depth)
    }

    /// Take the lock back after a sleep, restoring the saved depth.
    pub fn reacquire<F: Futex>(&self, me: ThreadId, saved: SavedDepth, spins: u32) {
        self.lock_word::<F>(spins);
        self.owner.store(me, Ordering::Relaxed);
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
    use super::{AtomicU32, Futex, Ordering};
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
        assert_eq!(lock.prepare_to_observe(), CONTENDED);
        assert_eq!(lock.prepare_to_observe(), CONTENDED, "marking again is harmless");
        assert_eq!(lock.state_word().load(Ordering::Relaxed), CONTENDED);
        lock.release::<CountingFutex>(1);
        assert_eq!(WAKES.load(Ordering::Relaxed), before + 1, "the release wakes the observer");
        assert_eq!(lock.state_word().load(Ordering::Relaxed), UNLOCKED);
        // The observer took nothing: the next acquisition is uncontended.
        assert!(lock.try_acquire(2));
        lock.release::<CountingFutex>(2);
        assert_eq!(WAKES.load(Ordering::Relaxed), before + 1, "no mark, no wake");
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
