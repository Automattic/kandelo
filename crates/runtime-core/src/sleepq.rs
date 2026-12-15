//! Sleep queue for the experimental in-thread kernel.
//!
//! A thread that runs a syscall directly (in its own Worker, under the big
//! kernel lock) and finds it must block registers here, arms its per-thread
//! [`WakeWord`], releases the lock and sleeps on the word. Kernel code that
//! makes the wait condition change wakes the matching sleepers. This is the
//! classic Unix `sleep(chan)` / `wakeup(chan)` pair: the wait channel is a
//! [`WaitChannel`] value, and a woken sleeper re-runs its syscall from the
//! top, so a spurious wakeup only costs one more attempt.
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
}

struct Sleeper {
    pid: u32,
    tid: u32,
    chan: WaitChannel,
    word: *const WakeWord,
}

struct Table(UnsafeCell<Vec<Sleeper>>);

// SAFETY: every access happens with the big kernel lock held.
unsafe impl Sync for Table {}

static SLEEPERS: Table = Table(UnsafeCell::new(Vec::new()));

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

fn table() -> &'static mut Vec<Sleeper> {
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
    word.arm();
    table().push(Sleeper { pid, tid, chan, word });
}

/// Remove `word` from the table (after waking, with the lock held).
pub fn unregister(word: &WakeWord) {
    let ptr = word as *const WakeWord;
    table().retain(|s| s.word != ptr);
}

fn wake_where(mut pred: impl FnMut(&Sleeper) -> bool) {
    let sleepers = table();
    if sleepers.is_empty() {
        return;
    }
    for s in sleepers.iter().filter(|s| pred(s)) {
        // SAFETY: registered words stay valid until unregistered, and only
        // the sleeper itself unregisters, under the lock we hold.
        unsafe { &*s.word }.wake::<PlatformFutex>();
    }
}

/// Wake every sleeper on pipe `idx`.
pub fn wake_pipe(idx: u32) {
    wake_where(|s| s.chan == WaitChannel::Pipe(idx));
}

/// Wake every sleeper of process `pid`.
pub fn wake_process(pid: u32) {
    wake_where(|s| s.pid == pid);
}

/// Wake every sleeper (signal generation; host teardown).
pub fn wake_all() {
    wake_where(|_| true);
}

/// Number of registered sleepers (diagnostics and tests).
pub fn sleeper_count() -> usize {
    table().len()
}

/// Whether task `pid`/`tid` is registered.
pub fn is_sleeping(pid: u32, tid: u32) -> bool {
    table().iter().any(|s| s.pid == pid && s.tid == tid)
}
