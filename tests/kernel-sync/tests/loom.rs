//! Model checks for the kernel lock and the sleep/wake handoff.
//! Run from tests/kernel-sync with:
//! RUSTFLAGS="--cfg loom" cargo test --target <host> --test loom --release
#![cfg(loom)]

use kernel_sync_check::kernel_sync::loom_futex::LoomFutex;
use kernel_sync_check::kernel_sync::{Futex, KernelLock, WakeWord};
use loom::cell::UnsafeCell;
use loom::sync::Arc;
use loom::thread;

/// Exhaustive within `n` preemptions per execution (loom's recommended
/// bound; most concurrency bugs need two or three).
fn bounded(n: usize) -> loom::model::Builder {
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(n);
    builder
}

/// Two threads increment a lock-protected cell; loom checks every
/// interleaving for data races (UnsafeCell access tracking) and deadlock.
#[test]
fn lock_is_mutually_exclusive() {
    loom::model(|| {
        let lock = Arc::new(KernelLock::new());
        let cell = Arc::new(UnsafeCell::new(0u32));
        let handles: Vec<_> = (1..=2u32)
            .map(|id| {
                let lock = lock.clone();
                let cell = cell.clone();
                thread::spawn(move || {
                    lock.acquire::<LoomFutex>(id, 1);
                    cell.with_mut(|p| unsafe { *p += 1 });
                    lock.release::<LoomFutex>(id);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        lock.acquire::<LoomFutex>(9, 0);
        assert_eq!(cell.with(|p| unsafe { *p }), 2);
        lock.release::<LoomFutex>(9);
    });
}

/// Three contenders exercise the CONTENDED sleep path (no spinning).
#[test]
fn contended_lock_wakes_sleepers() {
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(3);
    builder.check(|| {
        let lock = Arc::new(KernelLock::new());
        let cell = Arc::new(UnsafeCell::new(0u32));
        let handles: Vec<_> = (1..=3u32)
            .map(|id| {
                let lock = lock.clone();
                let cell = cell.clone();
                thread::spawn(move || {
                    lock.acquire::<LoomFutex>(id, 0);
                    cell.with_mut(|p| unsafe { *p += 1 });
                    lock.release::<LoomFutex>(id);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(cell.with(|p| unsafe { *p }), 3);
    });
}

/// A sleeper arms its word under the lock, decides to sleep because the
/// condition is false, and sleeps with `sleep_on`. A waker takes the lock,
/// makes the condition true and wakes it. No interleaving may lose the
/// wakeup (loom reports a deadlock if one does) or let the sleeper observe
/// the condition false after waking.
#[test]
fn sleep_on_never_loses_a_wakeup() {
    bounded(3).check(|| {
        let lock = Arc::new(KernelLock::new());
        let wake = Arc::new(WakeWord::new());
        let ready = Arc::new(UnsafeCell::new(false));

        let sleeper = {
            let (lock, wake, ready) = (lock.clone(), wake.clone(), ready.clone());
            thread::spawn(move || {
                lock.acquire::<LoomFutex>(1, 0);
                loop {
                    if ready.with(|p| unsafe { *p }) {
                        break;
                    }
                    wake.arm();
                    lock.sleep_on::<LoomFutex>(1, &wake, 0);
                }
                lock.release::<LoomFutex>(1);
            })
        };
        let waker = {
            let (lock, wake, ready) = (lock.clone(), wake.clone(), ready.clone());
            thread::spawn(move || {
                lock.acquire::<LoomFutex>(2, 0);
                ready.with_mut(|p| unsafe { *p = true });
                wake.wake::<LoomFutex>();
                lock.release::<LoomFutex>(2);
            })
        };
        sleeper.join().unwrap();
        waker.join().unwrap();
    });
}

/// Recursion survives a sleep: depth 2 before, depth 2 after.
///
/// The sleeper re-checks its condition after arming, under the lock. An
/// earlier version of this model armed and slept unconditionally, and loom
/// found the lost wakeup that permits (the waker ran first, saw an unarmed
/// word and did nothing). Arm, then check, then sleep is the protocol the
/// kernel's direct path follows.
#[test]
fn sleep_preserves_recursion_depth() {
    bounded(3).check(|| {
        let lock = Arc::new(KernelLock::new());
        let wake = Arc::new(WakeWord::new());
        let ready = Arc::new(UnsafeCell::new(false));
        let sleeper = {
            let (lock, wake, ready) = (lock.clone(), wake.clone(), ready.clone());
            thread::spawn(move || {
                lock.acquire::<LoomFutex>(1, 0);
                lock.acquire::<LoomFutex>(1, 0);
                loop {
                    wake.arm();
                    if ready.with(|p| unsafe { *p }) {
                        break;
                    }
                    lock.sleep_on::<LoomFutex>(1, &wake, 0);
                    assert_eq!(lock.depth(), 2);
                }
                lock.release::<LoomFutex>(1);
                lock.release::<LoomFutex>(1);
            })
        };
        let waker = {
            let (lock, wake, ready) = (lock.clone(), wake.clone(), ready.clone());
            thread::spawn(move || {
                lock.acquire::<LoomFutex>(2, 0);
                ready.with_mut(|p| unsafe { *p = true });
                wake.wake::<LoomFutex>();
                lock.release::<LoomFutex>(2);
            })
        };
        sleeper.join().unwrap();
        waker.join().unwrap();
    });
}

/// The host also waits on the lock word without taking part in the lock
/// protocol: the kernel Worker watches it before retrying a deferred entry or
/// terminating a Worker. When the holder releases a contended lock, its wake
/// must still reach the sleeping contender. With a single wake, loom finds the
/// order in which the observer takes it and the contender sleeps on a free
/// lock forever (a deadlock): 100 forked processes hit exactly this.
#[test]
fn observer_cannot_strand_a_contender() {
    bounded(3).check(|| {
        let lock = Arc::new(KernelLock::new());
        lock.acquire::<LoomFutex>(1, 0);
        let contender = {
            let lock = lock.clone();
            thread::spawn(move || {
                lock.acquire::<LoomFutex>(2, 0);
                lock.release::<LoomFutex>(2);
            })
        };
        let observer = {
            let lock = lock.clone();
            thread::spawn(move || {
                let word = lock.state_word();
                let seen = word.load(loom::sync::atomic::Ordering::SeqCst);
                if seen != 0 {
                    LoomFutex::wait(word, seen);
                }
            })
        };
        lock.release::<LoomFutex>(1);
        contender.join().unwrap();
        // The real observer waits with a timeout; end its wait only after the
        // contender finished, so the contender cannot depend on it.
        LoomFutex::wake(lock.state_word(), u32::MAX);
        observer.join().unwrap();
    });
}

/// The kernel Worker marks a held lock contended before it waits on the lock
/// word (`prepare_to_observe`, `kernel_direct_bkl_prepare_wait`), so the
/// holder's release wakes it with no timeout, while a real contender still
/// gets the lock. Nothing wakes the observer here except the release: a lost
/// wake is a deadlock loom reports.
#[test]
fn marked_observer_is_woken_by_the_release() {
    bounded(3).check(|| {
        let lock = Arc::new(KernelLock::new());
        lock.acquire::<LoomFutex>(1, 0);
        let contender = {
            let lock = lock.clone();
            thread::spawn(move || {
                lock.acquire::<LoomFutex>(2, 0);
                lock.release::<LoomFutex>(2);
            })
        };
        let observer = {
            let lock = lock.clone();
            thread::spawn(move || {
                let expected = lock.prepare_to_observe();
                if expected != 0 {
                    LoomFutex::wait(lock.state_word(), expected);
                }
            })
        };
        lock.release::<LoomFutex>(1);
        contender.join().unwrap();
        observer.join().unwrap();
    });
}
