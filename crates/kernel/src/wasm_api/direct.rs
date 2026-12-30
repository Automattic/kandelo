//! In-thread kernel entry (`direct-entry` feature, on in shipped kernels).
//!
//! Every process Worker (and each of its thread Workers) instantiates the
//! kernel module against the one shared kernel memory. The instance gets its
//! own shadow stack and TLS block in that memory (allocated here by the
//! kernel Worker's instance, then installed by the host through the exported
//! `__stack_pointer` and `__wasm_init_tls`), and its own thread descriptor.
//!
//! The program's `kandelo.syscall-submit.v1` or `.v2` import, the submit
//! module, calls [`kernel_direct_syscall`] through its host with the address
//! of the calling thread's syscall channel. The kernel copies the request out
//! of process memory through `host_proc_read_bytes`, which in a process
//! Worker is bound to a small multi-memory bridge for this process only,
//! dispatches it with the same code the channel path uses, and copies the
//! result back. No JavaScript runs and no other Worker wakes.
//!
//! Every kernel entry, from any instance, holds [`BKL`]. A syscall that must
//! block releases the lock and sleeps on its thread's wake word
//! (`runtime_core::sleepq`), then re-runs from the top.
//!
//! A request this entry does not handle yet returns [`DIRECT_FALLBACK`]
//! before any side effect, and libc sends it through the channel instead.
//! That per-syscall eligibility is the migration switch (FreeBSD's `MPSAFE`
//! marking played the same role for its Giant lock).
use super::*;
use core::cell::Cell;
use crate::cpu_time::At;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use crate::kernel_sync::{Futex, KernelLock, TimedFutex, WakeWord, WasmFutex, DEFAULT_SPINS};
use crate::socket::StreamPipes;
use runtime_core::direct_sleep::{DirectSleep, SleepStep};
use runtime_core::memory::{descriptor_fence_for, DescriptorFence};
use runtime_core::sleepq::{self, WaitChannel};
use runtime_core::syscall_counts::{self, COUNTED_SYSCALLS};
use wasm_posix_shared::direct_entry::{
    HOST_FILES_END, HOST_FILES_OF_PROGRAMS, HOST_FILES_OF_WORKER,
};
use wasm_posix_shared::{channel, program_extensions::checkpoint_v1, socket::{IP_MULTICAST_IF, IPPROTO_IP}, Syscall};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    /// [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] The host's heap
    /// safepoint, as the syscall submit module imports it: allocate from
    /// JavaScript so a garbage collection this thread's VM began can finish,
    /// and return the next wait bound in nanoseconds, or a value <= 0 when
    /// the engine needs none. See docs/browser-support.md, "JavaScriptCore
    /// garbage collection and blocked workers".
    fn host_heap_safepoint() -> i64;
}

/// The futex every kernel-lock and wake-word wait uses: `WasmFutex`, with
/// each wait bounded the way the syscall submit module bounds a channel wait.
///
/// A thread sleeping in a direct syscall (a pipe read, a futex wait, a
/// contended kernel lock) waits here, inside Wasm, without returning to
/// JavaScript. On JavaScriptCore that can keep a garbage collection its VM
/// began from finishing, and pin the engine's shared GC helper threads
/// ([RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION]). So the first wait
/// is bounded; when it expires the thread calls the heap safepoint, which
/// returns the next bound, or a non-positive value on engines that need no
/// safepoints, after which it waits without a bound. No wait here holds the
/// kernel lock: a sleeper releases it first, and a contender does not hold
/// it yet.
pub struct KernelFutex;

const WAIT_TIMED_OUT: i32 = 2;

impl Futex for KernelFutex {
    fn wait(word: &AtomicU32, expected: u32) {
        let mut bound = wasm_posix_shared::syscall_submit::FIRST_BOUND_NS;
        while word.load(Ordering::SeqCst) == expected {
            // SAFETY: `word` is a live, aligned u32 in shared linear memory.
            let answer = unsafe {
                core::arch::wasm32::memory_atomic_wait32(
                    word as *const AtomicU32 as *mut i32,
                    expected as i32,
                    bound,
                )
            };
            if answer != WAIT_TIMED_OUT {
                return;
            }
            // SAFETY: a host import with no preconditions.
            let next = unsafe { host_heap_safepoint() };
            bound = if next > 0 { next } else { -1 };
        }
    }

    fn wake(word: &AtomicU32, count: u32) {
        WasmFutex::wake(word, count);
    }

    fn relax() {
        WasmFutex::relax();
    }

    fn abort() -> ! {
        WasmFutex::abort()
    }
}

impl TimedFutex for KernelFutex {
    /// One wait, no longer than the engine's heap safepoint allows.
    fn wait_for(word: &AtomicU32, expected: u32, timeout_ns: i64) {
        let mut left = timeout_ns;
        let mut bound = wasm_posix_shared::syscall_submit::FIRST_BOUND_NS;
        while left > 0 {
            let interval = if bound > 0 { left.min(bound) } else { left };
            // SAFETY: `word` is a live, aligned u32 in shared linear memory.
            let answer = unsafe {
                core::arch::wasm32::memory_atomic_wait32(
                    word as *const AtomicU32 as *mut i32,
                    expected as i32,
                    interval,
                )
            };
            left -= interval;
            if answer != WAIT_TIMED_OUT || left <= 0 {
                return;
            }
            // SAFETY: a host import with no preconditions.
            bound = unsafe { host_heap_safepoint() };
        }
    }
}

/// The big kernel lock. Lives in kernel memory, so every instance shares it.
pub(super) static BKL: KernelLock = KernelLock::new();

/// Bumped (and notified) when a direct entry leaves work for the kernel
/// Worker: queued wake events or wait completions it must settle.
static DOORBELL: AtomicU32 = AtomicU32::new(0);

/// Whether the kernel Worker holds parked channel requests that wake records
/// may settle. It publishes this, with the kernel lock held, at the end of
/// each of its kernel entries; a direct entry reads it under the same lock.
static HOST_INTEREST: AtomicU32 = AtomicU32::new(1);

/// Set when the current in-thread call reached a host import only the
/// kernel Worker serves: group storage (`host_group_memory_*`), which a
/// Worker's kernel instance cannot reach, as when procfs measures a grouped
/// process's resident pages; the storage behind `/`, for a page the page
/// cache lacks; or a file the host holds open. Written and taken with the
/// kernel lock held.
static WORKER_ONLY_IMPORT: AtomicBool = AtomicBool::new(false);

/// Refuse a kernel Worker's host import in an in-thread call, noting it so the
/// call can be handed to the kernel Worker (`locked_step`). In the kernel
/// Worker's own instance it does nothing.
pub(crate) fn refuse_worker_only_import() -> Result<(), Errno> {
    if current_thread().is_none() {
        return Ok(());
    }
    WORKER_ONLY_IMPORT.store(true, Ordering::Relaxed);
    Err(Errno::ENOSYS)
}

/// Set when the current in-thread call turned out to be the kernel Worker's to
/// run: an open whose path names one of the host's devices, or a file the host
/// holds, which is known only once the path is resolved. Written and taken with the kernel lock held.
static KERNEL_WORKERS_CALL: AtomicBool = AtomicBool::new(false);

/// End an in-thread call that is the kernel Worker's to run, before it changes
/// anything; `locked_step` then sends it there. In the kernel Worker's own
/// instance it does nothing.
pub(crate) fn leave_to_kernel_worker() -> Result<(), Errno> {
    if current_thread().is_none() {
        return Ok(());
    }
    KERNEL_WORKERS_CALL.store(true, Ordering::Relaxed);
    Err(Errno::ENOSYS)
}

/// Whether this instance is a process Worker's, running an in-thread call.
pub(crate) fn in_process_worker() -> bool {
    current_thread().is_some()
}

/// `HostIO::proc_grow_memory` of an in-thread call. `memory_eligible` lets
/// only what fits come here, and all of it may have been used before.
pub(crate) fn memory_reaches(pid: i32, end: u64) -> Result<u64, Errno> {
    let end = u32::try_from(end).map_err(|_| Errno::ENOMEM)?;
    match unsafe { host_proc_validate_range(pid, 0, end, 0) } {
        0 => Ok(u64::MAX),
        _ => Err(Errno::ENOMEM),
    }
}

/// `HostIO::proc_clear_memory` of an in-thread call. The range is the calling
/// thread's until the call returns, so it is cleared without the kernel lock.
pub(crate) fn clear_later(addr: u64, len: u64) {
    if let Some(thread) = current_thread() {
        thread.to_clear.set((addr, len));
    }
}

/// Lock owner id of an instance that never attached a thread descriptor:
/// the kernel Worker's instance. Every other holder is a Worker named by its
/// owner id (`DirectThread::owner`), which is its lock identity.
const KERNEL_WORKER_THREAD: u32 = 1;

/// Whether `owner` can name a Worker's thread: the kernel lock word holds it
/// (`KernelLock`), so it must be nonzero, distinct from the kernel Worker's
/// id, and below the lock word's waiters bit.
fn valid_owner(owner: u32) -> bool {
    owner > KERNEL_WORKER_THREAD && owner & crate::kernel_sync::WAITERS == 0
}

/// Returned by [`kernel_direct_syscall`] when the caller must use the channel.
pub const DIRECT_FALLBACK: i32 = wasm_posix_shared::direct_entry::FALLBACK;
/// The process exited during the syscall (a default signal action). The
/// doorbell has the kernel Worker look, which finds out as for any exit
/// (`FLAG_ENDED`); libc parks the thread until its Worker is retired.
pub const DIRECT_EXITED: i32 = wasm_posix_shared::direct_entry::EXITED;

/// Bytes of kernel scratch each direct thread owns: the 72-byte channel
/// header plus room for a staged path or an opaque record. Larger requests
/// fall back to the channel. (The host channel uses a 64 KiB data area.)
pub const DIRECT_SCRATCH_BYTES: usize = 8 * 1024;

/// The caught-signal record the direct entry hands to libc, kept outside the
/// small scratch.
#[repr(C, align(8))]
struct SigArea(core::cell::UnsafeCell<[u8; channel::SIG_DELIVERY_SIZE]>);

/// Per-thread state of one direct-entry kernel instance. The process
/// Worker's host code creates it for itself (`kernel_direct_self_attach`, on
/// the boot stack) when its instance first needs to run a syscall; the
/// kernel Worker frees a Worker's descriptor when it retires that Worker
/// (`kernel_direct_release_owner`).
#[repr(C)]
pub struct DirectThread {
    /// The Worker this descriptor belongs to, named by the kernel Worker
    /// (each Worker has one descriptor). It is also the thread's kernel lock
    /// identity, so the lock word names the Worker that holds it from the
    /// instant it takes it, and the host can tell, without the lock, whether
    /// a Worker that went away held it (`kernel_direct_poison_if_holder`).
    owner: u32,
    pid: Cell<u32>,
    tid: Cell<u32>,
    /// The process image (`exec_generation`) this thread belongs to. After
    /// an exec, a thread of the replaced image must reach the channel, where
    /// the host answers with the exec retirement marker and the thread ends.
    image: Cell<u64>,
    /// Whether this thread is a memory-group task. Membership is fixed for a
    /// task's image: a task joins a group only when it is prepared (root,
    /// fork, exec replacement, pthread), before it runs, and an exec
    /// replacement is a new image, which `eligible` refuses. So it is
    /// decided once, at attach. A group task's guest addresses are virtual;
    /// its Worker's `host_proc_*` imports translate them through the group's
    /// page tables, with the same write checks the kernel Worker applies.
    grouped: bool,
    /// Whether the thread's CPU clock is known to run. Asked once.
    clock_runs: Cell<bool>,
    scratch: usize,
    stack_base: usize,
    stack_size: usize,
    tls_block: usize,
    tls_size: usize,
    tls_align: usize,
    sig: SigArea,
    /// The part of a new mapping that is to be cleared once the thread has
    /// given the kernel lock back: its start and length.
    to_clear: Cell<(u64, u64)>,
    /// The state of the thread's forks, or null before it is needed. Only the
    /// owning thread writes it, under the kernel lock.
    pub(super) fork_core: Cell<*mut fork_core::ForkCore>,
    wake: WakeWord,
    /// Set when pthread_cancel targets this thread; a sleeping cancellation
    /// point with wake authority returns EINTR, as a parked channel request
    /// does.
    cancel_requested: AtomicU32,
    /// Set by the host when it ends the thread's process: every call goes to
    /// the channel from then on, where the host answers it by ending the
    /// program (`kernel_direct_teardown_task`).
    torn_down: AtomicU32,
    /// Diagnostics.
    calls: AtomicU32,
    fallbacks: AtomicU32,
    sleeps: AtomicU32,
}

// SAFETY: `pid`/`tid` are written once, under the kernel lock, before the
// owning instance runs any syscall; `sig` and `scratch` belong to the owning
// thread; other instances only read `pid`/`tid` under the kernel lock.
unsafe impl Sync for DirectThread {}

impl DirectThread {
    pub(super) fn pid(&self) -> u32 {
        self.pid.get()
    }
}

/// Every live descriptor, so the kernel Worker can free a process's
/// descriptors when it unregisters the process. Protected by the kernel lock.
struct Registry(core::cell::UnsafeCell<Vec<usize>>);
// SAFETY: every access holds the kernel lock.
unsafe impl Sync for Registry {}
static REGISTRY: Registry = Registry(core::cell::UnsafeCell::new(Vec::new()));

/// Deepest shadow-stack use observed in a released descriptor (bytes);
/// `kernel_direct_stat(4)` also scans live descriptors.
static MAX_STACK_USED: AtomicU32 = AtomicU32::new(0);

/// Bytes of the boot stack a process Worker borrows while it creates its own
/// descriptor. Only descriptor creation runs on it.
const BOOT_STACK_BYTES: usize = 32 * 1024;
const BOOT_TLS_BYTES: usize = 256;

/// The boot area a new instance runs on before it has a stack of its own.
/// Its address is exported (`KANDELO_DIRECT_BOOT`), so host code can claim
/// `lock` with JavaScript `Atomics` (0 free, 1 held), point the instance's
/// `__stack_pointer` at the top of `stack`, initialize TLS in `tls`, and call
/// [`kernel_direct_self_attach`] without running any kernel code on the
/// kernel Worker's linker-assigned stack.
#[repr(C, align(16))]
pub struct DirectBoot {
    lock: AtomicU32,
    /// The owner id of the Worker booting on this area, which holds the
    /// kernel lock under that id while it creates its descriptor; read by
    /// [`kernel_direct_poison_if_held`] after a trap during attach.
    booting: AtomicU32,
    _pad: [u32; 2],
    tls: core::cell::UnsafeCell<[u8; BOOT_TLS_BYTES]>,
    stack: core::cell::UnsafeCell<[u8; BOOT_STACK_BYTES]>,
}
// SAFETY: the boot area is used by one booting instance at a time, under
// `lock`, which host code takes before touching the stack or TLS.
unsafe impl Sync for DirectBoot {}

#[used]
#[unsafe(no_mangle)]
pub static KANDELO_DIRECT_BOOT: DirectBoot = DirectBoot {
    lock: AtomicU32::new(0),
    booting: AtomicU32::new(0),
    _pad: [0; 2],
    tls: core::cell::UnsafeCell::new([0; BOOT_TLS_BYTES]),
    stack: core::cell::UnsafeCell::new([0; BOOT_STACK_BYTES]),
};

/// Bytes of the observer stack.
const OBSERVER_STACK_BYTES: usize = 1024;

/// The stack of the host's lock observer: an instance that never attaches
/// and never takes the kernel lock, which the Worker supervisor holds to
/// call [`kernel_direct_lock_holder`], [`kernel_direct_poison_if_holder`]
/// and [`kernel_direct_bkl_prepare_wait`] (they touch only the lock's
/// atomics). The host points that instance's `__stack_pointer` at its top
/// (the exported address plus 1 KiB, as host/src/direct/direct-lock-observer.ts
/// knows), so whatever stack those calls use is never the kernel Worker's.
/// One supervisor serves a kernel memory.
#[repr(C, align(16))]
pub struct DirectObserverStack(core::cell::UnsafeCell<[u8; OBSERVER_STACK_BYTES]>);
// SAFETY: used only by the one observer instance of this kernel memory.
unsafe impl Sync for DirectObserverStack {}

#[used]
#[unsafe(no_mangle)]
pub static KANDELO_DIRECT_OBSERVER_STACK: DirectObserverStack =
    DirectObserverStack(core::cell::UnsafeCell::new([0; OBSERVER_STACK_BYTES]));

#[thread_local]
static THREAD: Cell<*const DirectThread> = Cell::new(core::ptr::null());

pub(super) fn current_thread() -> Option<&'static DirectThread> {
    let ptr = THREAD.get();
    // SAFETY: descriptors live until `kernel_direct_release_owner` frees
    // them, which the host calls only after this instance's Worker is gone.
    (!ptr.is_null()).then(|| unsafe { &*ptr })
}

fn me() -> u32 {
    current_thread().map_or(KERNEL_WORKER_THREAD, |t| t.owner)
}

/// Kernel lock guard for direct entries.
pub(super) struct Bkl(u32);

impl Bkl {
    pub(super) fn acquire() -> Self {
        let id = me();
        lock_order::acquire(lock_order::BKL_CLASS);
        BKL.acquire::<KernelFutex>(id, DEFAULT_SPINS);
        Bkl(id)
    }
}

impl Drop for Bkl {
    fn drop(&mut self) {
        BKL.release::<KernelFutex>(self.0);
        lock_order::release(lock_order::BKL_CLASS);
    }
}

/// Lock-order checking (feature `lock-order`): every kernel lock class is
/// recorded in one graph in kernel memory; each thread's held classes live in
/// its TLS. With one lock this checks only recursion bookkeeping; it exists so
/// that the first lock split is checked from the start.
#[cfg(feature = "lock-order")]
mod lock_order {
    use core::cell::RefCell;
    use crate::kernel_sync::lock_order::{HeldLocks, LockClass, LockOrderGraph};
    pub const BKL_CLASS: LockClass = LockClass(0);
    static GRAPH: LockOrderGraph = LockOrderGraph::new();
    #[thread_local]
    static HELD: RefCell<HeldLocks> = RefCell::new(HeldLocks::new());
    pub fn acquire(class: LockClass) {
        if let Err(v) = GRAPH.acquire(&mut HELD.borrow_mut(), class) {
            panic!("kernel lock order violation: {:?} held while acquiring {:?}", v.held, v.acquiring);
        }
    }
    pub fn release(class: LockClass) {
        GRAPH.release(&mut HELD.borrow_mut(), class);
    }
}

#[cfg(not(feature = "lock-order"))]
mod lock_order {
    pub struct LockClass;
    pub const BKL_CLASS: LockClass = LockClass;
    #[inline(always)]
    pub fn acquire(_: LockClass) {}
    #[inline(always)]
    pub fn release(_: LockClass) {}
}

// ---------------------------------------------------------------------------
// Host-facing exports (called by the kernel Worker or the process Worker's
// JavaScript; never passed to guest code).
// ---------------------------------------------------------------------------

/// Top of the boot stack and the boot TLS block, for host code (also
/// reachable as offsets from `KANDELO_DIRECT_BOOT`).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_boot_stack_top() -> usize {
    KANDELO_DIRECT_BOOT.stack.get() as usize + BOOT_STACK_BYTES
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_boot_tls() -> usize {
    KANDELO_DIRECT_BOOT.tls.get() as usize
}

/// Create this instance's descriptor (scratch, shadow stack, TLS block),
/// bound to `pid`/`tid` and owned by the Worker `owner`. Called by the
/// process Worker's host code on the boot stack, holding the boot lock.
/// It takes the kernel lock as `owner` already, so a Worker that dies here
/// is named by the lock word like any other holder. Returns the descriptor
/// address, or 0 (also for an owner id that cannot name a Worker).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_self_attach(
    stack_size: u32,
    tls_size: u32,
    tls_align: u32,
    pid: u32,
    tid: u32,
    owner: u32,
) -> usize {
    use alloc::alloc::{alloc_zeroed, Layout};
    if !valid_owner(owner) {
        return 0;
    }
    KANDELO_DIRECT_BOOT.booting.store(owner, Ordering::Relaxed);
    lock_order::acquire(lock_order::BKL_CLASS);
    BKL.acquire::<KernelFutex>(owner, DEFAULT_SPINS);
    let desc = (|| {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        table.validate_task(pid, tid).ok()?;
        let grouped = table.memory_group_task(pid, tid).ok()?.is_some();
        let image = table.exec_generation(pid).ok()?;
        if !ensure_shared_stack() {
            return None;
        }
        let scratch_layout = Layout::from_size_align(DIRECT_SCRATCH_BYTES, 16).ok()?;
        let stack_size = (stack_size as usize).max(4 * 1024);
        let stack_layout = Layout::from_size_align(stack_size, 16).ok()?;
        let tls_align = (tls_align as usize).max(1);
        let scratch = unsafe { alloc_zeroed(scratch_layout) } as usize;
        // Zeroed so the stack high-water probe can find the deepest write.
        let stack_base = unsafe { alloc_zeroed(stack_layout) } as usize;
        let tls_block = if tls_size == 0 {
            0
        } else {
            unsafe { alloc_zeroed(Layout::from_size_align(tls_size as usize, tls_align).ok()?) as usize }
        };
        if scratch == 0 || stack_base == 0 || (tls_size != 0 && tls_block == 0) {
            return None;
        }
        let thread = Box::new(DirectThread {
            owner,
            pid: Cell::new(pid),
            tid: Cell::new(tid),
            image: Cell::new(image),
            grouped,
            clock_runs: Cell::new(false),
            scratch,
            stack_base,
            stack_size,
            tls_block,
            tls_size: tls_size as usize,
            tls_align,
            sig: SigArea(core::cell::UnsafeCell::new([0; channel::SIG_DELIVERY_SIZE])),
            to_clear: Cell::new((0, 0)),
            fork_core: Cell::new(core::ptr::null_mut()),
            wake: WakeWord::new(),
            cancel_requested: AtomicU32::new(0),
            torn_down: AtomicU32::new(0),
            calls: AtomicU32::new(0),
            fallbacks: AtomicU32::new(0),
            sleeps: AtomicU32::new(0),
        });
        let desc = Box::into_raw(thread) as usize;
        unsafe { &mut *REGISTRY.0.get() }.push(desc);
        Some(desc)
    })()
    .unwrap_or(0);
    BKL.release::<KernelFutex>(owner);
    // A later boot that traps before it records itself must not find this
    // Worker's id here: this Worker may hold the lock again by then.
    KANDELO_DIRECT_BOOT.booting.store(0, Ordering::Relaxed);
    lock_order::release(lock_order::BKL_CLASS);
    desc
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_thread_stack_top(desc: usize) -> usize {
    let thread = unsafe { &*(desc as *const DirectThread) };
    thread.stack_base + thread.stack_size
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_thread_tls_block(desc: usize) -> usize {
    unsafe { &*(desc as *const DirectThread) }.tls_block
}

/// Install `desc` (created by [`kernel_direct_self_attach`]) as this
/// instance's thread. Called by host code after it has moved the instance to
/// the descriptor's own stack and TLS block.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_attach(desc: usize) -> i32 {
    if desc == 0 {
        return -(Errno::EINVAL as i32);
    }
    THREAD.set(desc as *const DirectThread);
    0
}

/// Report one counter: 0 calls, 1 fallbacks, 2 sleeps (this thread),
/// 3 kernel-lock sleeps, 4 deepest stack use of a released descriptor,
/// 5 live descriptors, 6 deepest use of the shared kernel stack.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_stat(which: u32) -> u32 {
    match (which, current_thread()) {
        (0, Some(t)) => t.calls.load(Ordering::Relaxed),
        (1, Some(t)) => t.fallbacks.load(Ordering::Relaxed),
        (2, Some(t)) => t.sleeps.load(Ordering::Relaxed),
        (3, _) => BKL.sleep_count(),
        (4, _) => {
            // Released descriptors recorded theirs; scan the live ones too.
            let _bkl = Bkl::acquire();
            let live = unsafe { &*REGISTRY.0.get() }
                .iter()
                .map(|&desc| stack_used(unsafe { &*(desc as *const DirectThread) }) as u32)
                .max()
                .unwrap_or(0);
            live.max(MAX_STACK_USED.load(Ordering::Relaxed))
        }
        (5, _) => {
            let _bkl = Bkl::acquire();
            unsafe { &*REGISTRY.0.get() }.len() as u32
        }
        (6, _) => {
            let _bkl = Bkl::acquire();
            shared_stack_used() as u32
        }
        _ => 0,
    }
}

/// Bytes of `thread`'s stack ever written (the stack grows down from the
/// top; it was zeroed at allocation).
fn stack_used(thread: &DirectThread) -> usize {
    let stack = unsafe { core::slice::from_raw_parts(thread.stack_base as *const u8, thread.stack_size) };
    stack.iter().position(|&b| b != 0).map_or(0, |first| thread.stack_size - first)
}

fn destroy(desc: usize) {
    use alloc::alloc::{dealloc, Layout};
    let thread = unsafe { Box::from_raw(desc as *mut DirectThread) };
    sleepq::unregister(&thread.wake);
    fork_core::release(&thread);
    MAX_STACK_USED.fetch_max(stack_used(&thread) as u32, Ordering::Relaxed);
    unsafe {
        dealloc(thread.stack_base as *mut u8, Layout::from_size_align_unchecked(thread.stack_size, 16));
        if thread.tls_block != 0 {
            dealloc(thread.tls_block as *mut u8, Layout::from_size_align_unchecked(thread.tls_size, thread.tls_align));
        }
        dealloc(thread.scratch as *mut u8, Layout::from_size_align_unchecked(DIRECT_SCRATCH_BYTES, 16));
    }
}

/// Free the descriptor of the Worker `owner`. The kernel Worker calls this
/// when it retires that Worker, after it has been terminated, so no instance
/// can still use it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_release_owner(owner: u32) -> u32 {
    let _bkl = Bkl::acquire();
    let registry = unsafe { &mut *REGISTRY.0.get() };
    let mut freed = 0;
    registry.retain(|&desc| {
        if unsafe { &*(desc as *const DirectThread) }.owner == owner {
            destroy(desc);
            freed += 1;
            false
        } else {
            true
        }
    });
    freed
}

/// Free every descriptor: no Worker that made one exists in this host
/// (`kernel_freeze_restored`). The caller holds the kernel lock.
pub(super) fn release_all() {
    for desc in core::mem::take(unsafe { &mut *REGISTRY.0.get() }) {
        destroy(desc);
    }
}

/// Take the kernel lock for a kernel-Worker entry. Recursive.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_bkl_enter() {
    lock_order::acquire(lock_order::BKL_CLASS);
    BKL.acquire::<KernelFutex>(me(), DEFAULT_SPINS);
}

/// Release one level taken by [`kernel_direct_bkl_enter`].
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_bkl_exit() {
    BKL.release::<KernelFutex>(me());
    lock_order::release(lock_order::BKL_CLASS);
}

/// A process Worker calls this after one of its threads trapped. If the
/// thread still holds the kernel lock, it died inside kernel code and the
/// state it was mutating is unknown, so poison the lock: every waiter and
/// every later entry, the kernel Worker's included, then traps instead of
/// waiting forever, and the kernel Worker fails the kernel instance. Returns
/// 1 when it poisoned the lock.
///
/// Only an attached thread's own id counts. Before attach, `me()` falls back
/// to the kernel Worker's id, which must never be mistaken for this thread.
/// `booting` covers a trap during attach, which holds the lock as the owner
/// recorded in the boot area (one booting instance at a time, under the
/// boot-area word).
/// Called after a trap, so it must not need this thread's stack: it only
/// reads its TLS pointer and touches the lock's atomics.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_poison_if_held(booting: u32) -> u32 {
    let held = match current_thread() {
        Some(t) => BKL.held_by(t.owner),
        None => booting != 0 && BKL.held_by(KANDELO_DIRECT_BOOT.booting.load(Ordering::Relaxed)),
    };
    if held {
        BKL.poison::<KernelFutex>();
    }
    held as u32
}

/// Who holds the kernel lock: a Worker's owner id, 1 for the kernel Worker,
/// or 0 while it is free. A poisoned lock keeps naming the holder that died.
/// Called without the lock (it reads the lock word), by the Worker
/// supervisor and by the kernel Worker to name a dead holder.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_lock_holder() -> u32 {
    BKL.owner()
}

/// Called without the lock once the Worker `owner` is gone (the Worker
/// supervisor on its exit, error or life-lock release, and the kernel
/// Worker before an entry made for it). If that Worker still holds the
/// kernel lock, it died inside kernel code: poison the lock (see
/// [`kernel_direct_poison_if_held`]), which also ends the wait of every
/// thread blocked acquiring it. The lock word names its holder from the
/// instant of acquisition, so no death goes unseen. Returns 1 when the lock
/// is poisoned with `owner` as its holder (also when it already was).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_poison_if_holder(owner: u32) -> u32 {
    let held = valid_owner(owner) && BKL.held_by(owner);
    if held {
        BKL.poison::<KernelFutex>();
    }
    held as u32
}

/// The kernel Worker reports whether it holds parked channel requests.
/// Called with the kernel lock held, as the last step of its kernel entries.
/// Returns 1 if the entry changed something that a call in the kernel waits
/// for, or left a notice for the host: the Worker then drains the wake events
/// soon.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_set_host_interest(interest: u32) -> u32 {
    HOST_INTEREST.store(interest, Ordering::Relaxed);
    let settles = crate::wait_park::with(|parks| parks.awaits_settle());
    let group_calls = unsafe { &mut *PROCESS_TABLE.0.get() }.group_call_is_sooner();
    (settles || group_calls || !crate::device_notice::is_empty()).into()
}

/// Address of the doorbell word the kernel Worker waits on.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_doorbell_addr() -> usize {
    &DOORBELL as *const AtomicU32 as usize
}

/// The Worker supervisor calls this, without the lock, before it waits on
/// the lock word for a Worker to leave the kernel (it never terminates a
/// Worker inside kernel code). Marks a held lock so the holder's release
/// wakes the waiter at once. Returns the lock word value to wait on, 0 when
/// the lock is free, or a value with no owner bits when it is poisoned
/// (nothing will release it). See `KernelLock::prepare_to_observe`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_bkl_prepare_wait() -> u32 {
    BKL.prepare_to_observe()
}

/// Address of the kernel lock's state word, which the Worker supervisor
/// waits on (see [`kernel_direct_bkl_prepare_wait`]).
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_bkl_addr() -> usize {
    BKL.state_word() as *const AtomicU32 as usize
}

/// Another thread cancelled `pid`/`tid` (pthread_cancel). A thread asleep in a
/// direct syscall waits on its own wake word, so mark its descriptor and wake
/// it: a sleeping cancellation point with wake authority
/// returns EINTR, as a parked channel request does, and libc's
/// `__syscall_cp` then acts on the cancel. A mark left on a thread that is
/// not asleep wakes its next such sleep at once, which the pending cancel
/// also requires.
pub(super) fn cancel_task(pid: u32, tid: u32) {
    let _bkl = Bkl::acquire();
    for &desc in unsafe { &*REGISTRY.0.get() }.iter() {
        let thread = unsafe { &*(desc as *const DirectThread) };
        if thread.pid.get() == pid && thread.tid.get() == tid {
            thread.cancel_requested.store(1, Ordering::Relaxed);
            thread.wake.wake::<KernelFutex>();
        }
    }
}

/// The host ends thread `tid` of `pid` with its process: send this thread's
/// calls to the channel from now on. Returns 1 if it was asleep in one, which
/// it then makes again on the channel, or 0 if it was not.
///
/// A sleeping thread has no channel request for the host to answer, and its
/// channel's status says only that it is idle. Were it left asleep, its
/// Worker could end only by force, which on JavaScriptCore frees neither the
/// Worker nor the process's memory.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_teardown_task(pid: u32, tid: u32) -> i32 {
    let _bkl = Bkl::acquire();
    let asleep = sleepq::is_sleeping(pid, tid);
    for &desc in unsafe { &*REGISTRY.0.get() }.iter() {
        let thread = unsafe { &*(desc as *const DirectThread) };
        if thread.pid.get() == pid && thread.tid.get() == tid {
            thread.torn_down.store(1, Ordering::Relaxed);
            if asleep {
                thread.wake.wake::<KernelFutex>();
            }
        }
    }
    i32::from(asleep)
}

// ---------------------------------------------------------------------------
// The guest-callable entry.
// ---------------------------------------------------------------------------

// Syscall numbers and clock ids from the shared ABI definitions, so this
// list cannot drift from the channel protocol.
const SYS_READ: u32 = Syscall::Read as u32;
const SYS_WRITE: u32 = Syscall::Write as u32;
const SYS_OPEN: u32 = Syscall::Open as u32;
const SYS_CLOSE: u32 = Syscall::Close as u32;
const SYS_FSTAT: u32 = Syscall::Fstat as u32;
const SYS_STAT: u32 = Syscall::Stat as u32;
const SYS_LSTAT: u32 = Syscall::Lstat as u32;
const SYS_GETPID: u32 = Syscall::Getpid as u32;
const SYS_GETPPID: u32 = Syscall::Getppid as u32;
const SYS_CLOCK_GETTIME: u32 = Syscall::ClockGettime as u32;
const SYS_OPENAT: u32 = Syscall::Openat as u32;
const SYS_FSTATAT: u32 = Syscall::Fstatat as u32;
const SYS_ACCESS: u32 = Syscall::Access as u32;
const SYS_FACCESSAT: u32 = Syscall::Faccessat as u32;
const SYS_FACCESSAT2: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_FACCESSAT2;
const SYS_LSEEK: u32 = Syscall::Seek as u32;
const SYS_LLSEEK: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_LLSEEK;
const SYS_FUTEX: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_FUTEX;
const SYS_SCHED_YIELD: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_SCHED_YIELD;
const SYS_NANOSLEEP: u32 = Syscall::Nanosleep as u32;
const SYS_CLOCK_NANOSLEEP: u32 = Syscall::ClockNanosleep as u32;
const SYS_PREAD: u32 = Syscall::Pread as u32;
const SYS_PWRITE: u32 = Syscall::Pwrite as u32;
const SYS_FCNTL: u32 = Syscall::Fcntl as u32;
const SYS_FLOCK: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_FLOCK;
const SYS_SIGPROCMASK: u32 = Syscall::Sigprocmask as u32;
const SYS_READV: u32 = Syscall::Readv as u32;
const SYS_WRITEV: u32 = Syscall::Writev as u32;
const SYS_SEND: u32 = Syscall::Send as u32;
const SYS_RECV: u32 = Syscall::Recv as u32;
const SYS_SENDTO: u32 = Syscall::Sendto as u32;
const SYS_RECVFROM: u32 = Syscall::Recvfrom as u32;
const SYS_SENDMSG: u32 = Syscall::Sendmsg as u32;
const SYS_RECVMSG: u32 = Syscall::Recvmsg as u32;
const SYS_POLL: u32 = Syscall::Poll as u32;
const SYS_PPOLL: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_PPOLL;
const SYS_EPOLL_PWAIT: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_EPOLL_PWAIT;
const SYS_SELECT: u32 = Syscall::Select as u32;
const SYS_GETDENTS64: u32 = Syscall::Getdents64 as u32;
const SYS_MMAP: u32 = Syscall::Mmap as u32;
const SYS_MUNMAP: u32 = Syscall::Munmap as u32;
const SYS_MPROTECT: u32 = Syscall::Mprotect as u32;
const SYS_BRK: u32 = Syscall::Brk as u32;
const SYS_DUP: u32 = Syscall::Dup as u32;
const SYS_DUP2: u32 = Syscall::Dup2 as u32;
const SYS_DUP3: u32 = Syscall::Dup3 as u32;
const SYS_SIGACTION: u32 = Syscall::Sigaction as u32;
const SYS_GETCWD: u32 = Syscall::Getcwd as u32;
const SYS_CHDIR: u32 = Syscall::Chdir as u32;
const SYS_FCHDIR: u32 = Syscall::Fchdir as u32;
const SYS_READLINK: u32 = Syscall::Readlink as u32;
const SYS_READLINKAT: u32 = Syscall::Readlinkat as u32;
const SYS_REALPATH: u32 = Syscall::Realpath as u32;
const SYS_GETPGRP: u32 = Syscall::Getpgrp as u32;
const SYS_GETSID: u32 = Syscall::Getsid as u32;
const SYS_GETUID: u32 = Syscall::Getuid as u32;
const SYS_GETEUID: u32 = Syscall::Geteuid as u32;
const SYS_GETGID: u32 = Syscall::Getgid as u32;
const SYS_GETEGID: u32 = Syscall::Getegid as u32;
const SYS_UMASK: u32 = Syscall::Umask as u32;
const SYS_STATX: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_STATX;
const SYS_SET_TID_ADDRESS: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_SET_TID_ADDRESS;
const SYS_PRCTL: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_PRCTL;
const SYS_IOCTL: u32 = Syscall::Ioctl as u32;
const SYS_GETTID: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_GETTID;
const SYS_GETPGID: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_GETPGID;
const SYS_ACCEPT: u32 = Syscall::Accept as u32;
const SYS_ACCEPT4: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_ACCEPT4;
const SYS_EPOLL_CREATE: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_EPOLL_CREATE;
const SYS_EPOLL_CREATE1: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_EPOLL_CREATE1;
const SYS_EPOLL_CTL: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_EPOLL_CTL;
const SYS_SETSOCKOPT: u32 = Syscall::Setsockopt as u32;
const SYS_GETSOCKOPT: u32 = Syscall::Getsockopt as u32;
const SYS_GETSOCKNAME: u32 = Syscall::Getsockname as u32;
const SYS_GETPEERNAME: u32 = Syscall::Getpeername as u32;
const SYS_SHUTDOWN: u32 = Syscall::Shutdown as u32;
const SYS_PSELECT6: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_PSELECT6;
const SYS_MKDIR: u32 = Syscall::Mkdir as u32;
const SYS_MKDIRAT: u32 = Syscall::Mkdirat as u32;
const SYS_RMDIR: u32 = Syscall::Rmdir as u32;
const SYS_UNLINK: u32 = Syscall::Unlink as u32;
const SYS_UNLINKAT: u32 = Syscall::Unlinkat as u32;
const SYS_RENAME: u32 = Syscall::Rename as u32;
const SYS_RENAMEAT: u32 = Syscall::Renameat as u32;
const SYS_LINK: u32 = Syscall::Link as u32;
const SYS_LINKAT: u32 = Syscall::Linkat as u32;
const SYS_SYMLINK: u32 = Syscall::Symlink as u32;
const SYS_SYMLINKAT: u32 = Syscall::Symlinkat as u32;
const SYS_CHMOD: u32 = Syscall::Chmod as u32;
const SYS_FCHMOD: u32 = Syscall::Fchmod as u32;
const SYS_FCHMODAT: u32 = Syscall::Fchmodat as u32;
const SYS_CHOWN: u32 = Syscall::Chown as u32;
const SYS_FCHOWN: u32 = Syscall::Fchown as u32;
const SYS_FCHOWNAT: u32 = Syscall::Fchownat as u32;
const SYS_UTIMENSAT: u32 = Syscall::Utimensat as u32;
const SYS_FTRUNCATE: u32 = Syscall::Ftruncate as u32;
const SYS_RENAMEAT2: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_RENAMEAT2;
const SYS_FCHMODAT2: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_FCHMODAT2;
const SYS_LCHOWN: u32 = wasm_posix_shared::abi::extended_syscalls::SYS_LCHOWN;

const CLOCK_REALTIME: i64 = wasm_posix_shared::clock::CLOCK_REALTIME as i64;
const CLOCK_MONOTONIC: i64 = wasm_posix_shared::clock::CLOCK_MONOTONIC as i64;

/// The syscalls this entry may run, before any per-call check. Everything
/// else falls back. The syscall submit module (crates/syscall-submit) offers
/// only these.
fn direct_syscall(nr: u32) -> bool {
    wasm_posix_shared::direct_entry::offered(nr)
}

const FUTEX_REQUEUE: u32 = 3;
const FUTEX_CMP_REQUEUE: u32 = 4;
const FUTEX_PRIVATE_FLAG: u32 = 128;
const FUTEX_CLOCK_REALTIME: u32 = 256;

/// A futex operation's command, without its private or clock flag.
fn futex_command(op: u32) -> u32 {
    op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME)
}

/// Whether futex `op` runs directly: `FUTEX_WAIT`, `FUTEX_WAKE`,
/// `FUTEX_REQUEUE`, `FUTEX_CMP_REQUEUE`, `FUTEX_WAIT_BITSET` or
/// `FUTEX_WAKE_BITSET`, with any private or clock flag. Wake-op stays on the
/// channel; musl never issues it.
///
/// A requeue needs nothing a wake does not: both paths park futex waiters in
/// the same `wait_park` queue, a requeue only changes which word a parked
/// waiter answers to, and the wake that later ends it stores a direct
/// sleeper's result and wakes its thread whichever word it was parked on.
fn futex_direct(op: u32) -> bool {
    const FUTEX_WAIT: u32 = 0;
    const FUTEX_WAKE: u32 = 1;
    const FUTEX_WAIT_BITSET: u32 = 9;
    const FUTEX_WAKE_BITSET: u32 = 10;
    matches!(
        futex_command(op),
        FUTEX_WAIT | FUTEX_WAKE | FUTEX_REQUEUE | FUTEX_CMP_REQUEUE | FUTEX_WAIT_BITSET | FUTEX_WAKE_BITSET
    )
}

/// Whether futex `op` is a wait (`FUTEX_WAIT` or `FUTEX_WAIT_BITSET`).
fn futex_waits(op: u32) -> bool {
    matches!(futex_command(op), 0 | 9)
}

/// Whether `raw`, a guest address the kernel itself will use, is one a caller
/// of `pointer_width` can pass. The channel's host checks such a slot (a
/// requeue's second word, a sleep's two timespecs) before the kernel sees it
/// (`kernel-worker.ts`, `#checkProcessPointerArgument`): a
/// wasm32 value must be zero- or sign-extended from 32 bits, and any value
/// must be a safe JavaScript integer. A value that fails is left to the
/// channel, so it fails exactly as it always has.
fn guest_address_canonical(raw: i64, pointer_width: u8) -> bool {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    let bits = raw as u64;
    match pointer_width {
        4 => bits == u64::from(raw as u32) || raw == i64::from(raw as i32),
        _ => bits <= MAX_SAFE_INTEGER,
    }
}

/// Whether fcntl `cmd` is a record or OFD lock command (`F_GETLK`,
/// `F_SETLK`, `F_SETLKW` in either numbering, and their `F_OFD_` forms).
/// Every other command stays on the channel.
fn fcntl_lock_command(cmd: u32) -> bool {
    use wasm_posix_shared::fcntl_cmd::{F_GETLK, F_OFD_GETLK, F_OFD_SETLK, F_OFD_SETLKW, F_SETLK, F_SETLKW};
    // 5-7 are the LP64 numbers of F_GETLK, F_SETLK and F_SETLKW
    // (`sys_fcntl_lock` accepts both).
    matches!(cmd, 5..=7) || matches!(cmd, F_GETLK | F_SETLK | F_SETLKW | F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW)
}

/// What a descriptor refers to, for eligibility.
#[derive(PartialEq, Eq, Clone, Copy)]
enum FdKind {
    /// A tmpfs regular file whose bytes live in kernel memory (not
    /// host-backed, not in group storage).
    KernelFile,
    /// A rootfs regular file. Its bytes and metadata are in kernel memory or
    /// in host storage behind the page cache (`crate::page_cache`). A read
    /// that misses the cache is refused and runs on the channel, where the
    /// kernel Worker fills it (`reruns_on_channel`). A write may need storage
    /// after it has changed the file, so writes take the channel.
    RootfsFile,
    /// A regular file in a host directory, by a handle this Worker's host
    /// side knows (`direct_entry::HOST_FILES_OF_PROGRAMS`). `closable` says
    /// whether it can close the file too.
    HostFile {
        closable: bool,
    },
    /// A kernel pipe (also FIFOs); carries the pipe index.
    Pipe(u32),
    /// A connected stream socket whose two directions are kernel pipes: an
    /// `AF_UNIX` one, or TCP to a listener in this machine or accepted by
    /// one. TCP the program opened to the outside is `Other`, as are
    /// datagram sockets: a datagram's arrival pushes no wake record that
    /// names its reader, so a reader parked on the channel would not learn
    /// of an in-thread send.
    Stream(StreamPipes),
    /// An eventfd; carries its backing's index.
    EventFd(u32),
    /// A listening stream socket; carries its accept wake token.
    Listener(u32),
    Other,
}

fn fd_kind(proc: &Process, fd: i32) -> FdKind {
    fd_ofd(proc, fd).map_or(FdKind::Other, |ofd| ofd_kind(proc, ofd))
}

// Engines compile each Wasm function on its first call, so a separate
// function here adds a compile to the first syscall that reaches it.
// Inlined, the lookup compiles with `fd_kind` and `lock_kind`.
#[inline(always)]
fn fd_ofd(proc: &Process, fd: i32) -> Option<&crate::ofd::OpenFileDesc> {
    proc.ofd_table.get(proc.fd_table.get(fd).ok()?.ofd_ref.0)
}

// Engines compile each Wasm function on its first call, so a separate
// function here adds a compile to the first syscall that reaches it.
// Inlined, it compiles with `fd_kind` and `lock_kind`.
#[inline(always)]
fn ofd_kind(proc: &Process, ofd: &crate::ofd::OpenFileDesc) -> FdKind {
    match ofd.file_type {
        FileType::Pipe if ofd.host_handle < 0 => FdKind::Pipe((-(ofd.host_handle + 1)) as u32),
        // Only a tmpfs file whose bytes are in kernel memory: a host-backed
        // file (an exchange source) or one in group storage reads through
        // the kernel Worker's host imports.
        FileType::Regular if crate::tmpfs::is_kernel_data_file_handle(ofd.host_handle) => FdKind::KernelFile,
        FileType::Regular if crate::rootfs::is_rootfs_file_handle(ofd.host_handle) => FdKind::RootfsFile,
        FileType::Regular if (HOST_FILES_OF_PROGRAMS..HOST_FILES_END).contains(&ofd.host_handle) => {
            FdKind::HostFile { closable: ofd.host_handle < HOST_FILES_OF_WORKER }
        }
        FileType::Socket => stream_kind(proc, ofd),
        FileType::EventFd => FdKind::EventFd((-(ofd.host_handle + 1)) as u32),
        _ => FdKind::Other,
    }
}

fn stream_kind(proc: &Process, ofd: &crate::ofd::OpenFileDesc) -> FdKind {
    use crate::socket::{SocketState, SocketType};
    let Some(sock) = proc.sockets.get((-(ofd.host_handle + 1)) as usize) else { return FdKind::Other };
    if let Some(pipes) = sock.stream_pipes() {
        return FdKind::Stream(pipes);
    }
    match sock.accept_wake_idx {
        Some(token) if sock.sock_type == SocketType::Stream && sock.state == SocketState::Listening => {
            FdKind::Listener(token)
        }
        _ => FdKind::Other,
    }
}

/// Whether kernel pipe `idx`, one direction of a stream socket, holds
/// descriptors in flight (`SCM_RIGHTS`).
///
/// Passing descriptors stays on the channel. Sending or installing them is
/// kernel state, but a receive that cannot return them (`read`, `recv`, a
/// short control buffer) and a close that discards them release each one,
/// and that can be the last close of a file or device whose storage only the
/// kernel Worker's host side reaches. Which of these happens is known only
/// once the bytes and descriptors are gone from the queue, too late to fall
/// back. So a receive or close that could meet descriptors goes to the
/// channel before it touches the queue.
fn carries_rights(idx: Option<u32>) -> bool {
    idx.and_then(|idx| unsafe { crate::pipe::global_pipe_table() }.get(idx as usize))
        .is_some_and(|pipe| pipe.has_ancillary())
}

/// Whether what is written to kernel pipe `idx` leaves the machine.
fn leads_outside(idx: Option<u32>) -> bool {
    idx.and_then(|idx| unsafe { crate::pipe::global_pipe_table() }.get(idx as usize))
        .is_some_and(|pipe| pipe.tcp_connection_id() != 0)
}

/// Which way a call that transfers data moves it.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Transfer {
    Receive,
    Send,
}

/// The direction of a call that may wait for a pipe, socket or eventfd, or `None` for
/// every other call. `accept` receives a connection: it waits, is pinned and
/// times out as a receive does.
fn transfer(nr: u32) -> Option<Transfer> {
    match nr {
        SYS_ACCEPT | SYS_ACCEPT4 => Some(Transfer::Receive),
        SYS_READ | SYS_READV | SYS_RECV | SYS_RECVFROM | SYS_RECVMSG => Some(Transfer::Receive),
        SYS_WRITE | SYS_WRITEV | SYS_SEND | SYS_SENDTO | SYS_SENDMSG => Some(Transfer::Send),
        _ => None,
    }
}

/// The `MSG_*` flags of a socket call.
fn message_flags(nr: u32, args: &[i64; 6]) -> u32 {
    match nr {
        SYS_SEND | SYS_RECV | SYS_SENDTO | SYS_RECVFROM => args[3] as u32,
        SYS_SENDMSG | SYS_RECVMSG => args[2] as u32,
        _ => 0,
    }
}

/// The description a transfer acts on: the one its first attempt pinned
/// (`retry_token`), as a parked channel request keeps it, or the one its
/// descriptor names. Another thread may close the descriptor, and reuse its
/// number, while the call sleeps.
fn transfer_ofd(proc: &Process, fd: i32, retry_token: i64) -> Option<&crate::ofd::OpenFileDesc> {
    if retry_token <= 0 {
        return fd_ofd(proc, fd);
    }
    let target = proc.blocked_retries.binding_for_token(retry_token)?.target.single_ofd()?;
    proc.ofd_table.get(target.ofd_idx).filter(|ofd| ofd.ofd_id == target.ofd_id)
}

/// Whether descriptor `fd` still names the description `retry_token` pins.
fn names_pinned(proc: &Process, fd: i32, retry_token: i64) -> bool {
    match (fd_ofd(proc, fd), transfer_ofd(proc, fd, retry_token)) {
        (Some(named), Some(pinned)) => named.ofd_id == pinned.ofd_id,
        _ => false,
    }
}

/// Per-call eligibility of a data transfer, returning the transport as
/// [`eligible`] does. Files take `read`, `write` and their vector forms
/// here; `accept` needs a listener and the other socket calls a connected
/// stream socket. A rootfs file takes
/// `read` alone: one buffer of a `readv` could be filled before the page cache
/// lacks a page of the next, and the channel could not then run it afresh.
fn transfer_eligible(
    pid: u32,
    proc: &Process,
    nr: u32,
    direction: Transfer,
    args: &[i64; 6],
    retry_token: i64,
) -> Option<bool> {
    // The vector and message calls read their own tables from the program.
    let guest_io = !matches!(nr, SYS_READV | SYS_WRITEV | SYS_SENDMSG | SYS_RECVMSG);
    let ofd = transfer_ofd(proc, args[0] as i32, retry_token)?;
    match ofd_kind(proc, ofd) {
        FdKind::KernelFile | FdKind::Pipe(_) | FdKind::EventFd(_) => {
            matches!(nr, SYS_READ | SYS_WRITE | SYS_READV | SYS_WRITEV).then_some(guest_io)
        }
        // The kernel Worker takes such a piece from the program and gives it to
        // the host in one entry. Made here, a send leaves it in the pipe, and
        // program and kernel Worker take turns for every pipe full, which
        // makes sending much slower.
        FdKind::Stream(StreamPipes { send, .. }) if direction == Transfer::Send && leads_outside(send) => None,
        FdKind::Stream(StreamPipes { recv, .. }) => {
            let here = match nr {
                // An address goes to the channel, which reports the errors
                // a stream socket gives for one.
                SYS_SENDTO => args[4] == 0,
                SYS_RECVFROM => args[4] == 0 && args[5] == 0,
                // Any control message: descriptors to pass, or credentials.
                SYS_SENDMSG => crate::msghdr::read_msghdr(&mut WasmHostIO, pid as i32, args[1] as u64, proc.pointer_width)
                    .is_ok_and(|header| header.control_len == 0),
                SYS_ACCEPT | SYS_ACCEPT4 => false,
                _ => true,
            };
            (here && !(direction == Transfer::Receive && carries_rights(recv))).then_some(guest_io)
        }
        FdKind::RootfsFile => (nr == SYS_READ && reads_here(ofd)).then_some(guest_io),
        FdKind::HostFile { .. } => (matches!(nr, SYS_READ | SYS_READV)
            || (matches!(nr, SYS_WRITE | SYS_WRITEV) && !appends(ofd)))
        .then_some(guest_io),
        FdKind::Listener(_) => accepts(nr).then_some(false),
        FdKind::Other => None,
    }
}

fn accepts(nr: u32) -> bool {
    matches!(nr, SYS_ACCEPT | SYS_ACCEPT4)
}

/// Whether `fd` is a socket, whose options, names and state are all in the
/// kernel.
fn kernel_socket(proc: &Process, fd: i32) -> bool {
    fd_ofd(proc, fd).is_some_and(|ofd| ofd.file_type == FileType::Socket)
}

/// How a transfer that would block waits.
struct TransferWait {
    /// What can change the answer.
    channel: WaitChannel,
    /// Neither the description nor the call is non-blocking.
    blocking: bool,
    /// The socket's receive or send timeout for this direction, in
    /// microseconds, or 0.
    timeout_us: u64,
}

fn transfer_wait(proc: &Process, nr: u32, args: &[i64; 6], retry_token: i64) -> Option<TransferWait> {
    let direction = transfer(nr)?;
    let ofd = transfer_ofd(proc, args[0] as i32, retry_token)?;
    let channel = match ofd_kind(proc, ofd) {
        FdKind::Pipe(idx) => WaitChannel::Pipe(idx),
        FdKind::Stream(StreamPipes { recv, send, .. }) => {
            WaitChannel::Pipe(if direction == Transfer::Receive { recv } else { send }?)
        }
        FdKind::EventFd(idx) => WaitChannel::EventFd(idx),
        FdKind::Listener(token) => WaitChannel::Accept(token),
        _ => return None,
    };
    let sock = (ofd.file_type == FileType::Socket)
        .then(|| proc.sockets.get((-(ofd.host_handle + 1)) as usize))
        .flatten();
    let timeout_us = sock.map_or(0, |sock| match direction {
        Transfer::Receive => sock.recv_timeout_us,
        Transfer::Send => sock.send_timeout_us,
    });
    let blocking = ofd.status_flags() & wasm_posix_shared::flags::O_NONBLOCK == 0
        && message_flags(nr, args) & wasm_posix_shared::socket::MSG_DONTWAIT == 0;
    Some(TransferWait { channel, blocking, timeout_us })
}

/// Whether `nr` waits for descriptors to become ready.
fn awaits_readiness(nr: u32) -> bool {
    matches!(nr, SYS_POLL | SYS_PPOLL | SYS_EPOLL_PWAIT) || selects(nr)
}

fn selects(nr: u32) -> bool {
    matches!(nr, SYS_SELECT | SYS_PSELECT6)
}

/// The argument of a readiness wait that holds its timeout in milliseconds
/// (for `ppoll` and the `select` calls, once staging has read their
/// structure).
fn timeout_arg(nr: u32) -> usize {
    match nr {
        SYS_EPOLL_PWAIT => 3,
        SYS_SELECT | SYS_PSELECT6 => 4,
        _ => 2,
    }
}

/// The `struct pollfd` array [`stage_poll`] copied into this thread's
/// scratch.
fn staged_pollfds(args: &[i64; 6]) -> &'static [wasm_posix_shared::WasmPollFd] {
    // SAFETY: `stage_poll` checked the count against the scratch capacity
    // and pointed argument 0 at the scratch data, which is 8-byte aligned
    // and belongs to this thread. No reference is held across a dispatch,
    // which writes the results there.
    unsafe {
        core::slice::from_raw_parts(args[0] as usize as *const wasm_posix_shared::WasmPollFd, args[1] as usize)
    }
}

/// The bytes from a staged `fd_set` ([`stage_select`]) to the program's own
/// copy of it. The kernel replaces the sets it is given even when it finds
/// nothing ready, so each attempt starts from the originals.
fn original_sets_offset(args: &[i64; 6]) -> usize {
    // `stage_select` accepted the count.
    3 * wasm_posix_shared::select::slot_bytes(args[0]).unwrap_or(0)
}

/// Give the next attempt of a `select` the sets the program passed.
fn restore_sets(args: &[i64; 6]) {
    let offset = original_sets_offset(args);
    for &set in args[1..4].iter().filter(|&&set| set != 0) {
        // SAFETY: `stage_select` laid out both copies in this thread's
        // scratch, `offset` apart, and each is `offset / 3` bytes long.
        unsafe { core::ptr::copy_nonoverlapping((set as usize + offset) as *const u8, set as usize as *mut u8, offset / 3) };
    }
}

/// Whether `accept` holds for every descriptor number a staged `poll` or
/// `select` watches.
fn every_watched(nr: u32, args: &[i64; 6], mut accept: impl FnMut(i32) -> bool) -> bool {
    if !selects(nr) {
        return staged_pollfds(args).iter().all(|entry| entry.fd < 0 || accept(entry.fd));
    }
    let (count, offset) = (args[0] as usize, original_sets_offset(args));
    (0..count.div_ceil(8)).all(|byte| {
        let mut bits = args[1..4]
            .iter()
            .filter(|&&set| set != 0)
            // SAFETY: as in `restore_sets`; `count` bits fit one set.
            .fold(0, |bits, &set| bits | unsafe { *((set as usize + offset + byte) as *const u8) });
        if count - byte * 8 < 8 {
            bits &= (1 << (count % 8)) - 1;
        }
        (0..8).all(|bit| bits & 1 << bit == 0 || accept((byte * 8 + bit) as i32))
    })
}

/// The epoll instance an `epoll_wait` acts on: the one the task's wait in
/// progress holds (another thread may have closed the descriptor since), or
/// the one `fd` names.
fn epoll_index(proc: &Process, tid: u32, fd: i32) -> Option<usize> {
    if let Some((_, lease)) = proc.epoll_waits.iter().find(|(owner, _)| *owner == tid) {
        return Some(lease.index);
    }
    let ofd = fd_ofd(proc, fd)?;
    (ofd.file_type == FileType::Epoll).then(|| (-(ofd.host_handle + 1)) as usize)
}

/// Whether a readiness wait runs here: every descriptor it watches is kernel
/// state, and it changes no signal mask. If one needs the host, the whole
/// call uses the channel. A negative or unused number is ready at once
/// or ignored, and a file is always ready.
fn readiness_eligible(proc: &Process, tid: u32, nr: u32, args: &[i64; 6]) -> Option<bool> {
    // An image-build kernel credits a timed wait to the task's logical clock
    // where the kernel Worker expires it (`image_build_determinism`).
    if args[timeout_arg(nr)] as i32 > 0 && crate::image_build_determinism::epoch_sec().is_some() {
        return None;
    }
    if nr == SYS_EPOLL_PWAIT {
        let index = epoll_index(proc, tid, args[0] as i32).filter(|_| args[4] == 0)?;
        return crate::descriptor_backing::with_epolls(|table| {
            table.get(index).is_some_and(|epoll| epoll.kernel_owned())
        })
        .then_some(true);
    }
    every_watched(nr, args, |fd| fd_ofd(proc, fd).is_none_or(|ofd| ofd_kind(proc, ofd) != FdKind::Other))
        .then_some(false)
}

/// Register this thread on everything that can change a readiness wait's
/// answer. The caller holds the kernel lock and found nothing ready under it.
fn register_readiness(t: &DirectThread, proc: &Process, nr: u32, args: &[i64; 6]) {
    let (pid, tid) = (t.pid.get(), t.tid.get());
    // SAFETY: as in `sleep_on_channel`.
    let register = |channel| unsafe { sleepq::register(pid, tid, channel, &t.wake) };
    if nr == SYS_EPOLL_PWAIT {
        // The attempt left a lease, which names the instance's index.
        if let Some(index) = epoll_index(proc, tid, args[0] as i32) {
            register(WaitChannel::Epoll(index as u32));
        }
        return;
    }
    register(WaitChannel::Descriptors(pid));
    every_watched(nr, args, |fd| {
        match fd_kind(proc, fd) {
            FdKind::Pipe(idx) => register(WaitChannel::Pipe(idx)),
            FdKind::Stream(StreamPipes { recv, send, .. }) => {
                recv.into_iter().chain(send).for_each(|idx| register(WaitChannel::Pipe(idx)));
            }
            FdKind::EventFd(idx) => register(WaitChannel::EventFd(idx)),
            FdKind::Listener(token) => register(WaitChannel::Accept(token)),
            // Always ready, or never for the events asked for.
            FdKind::KernelFile | FdKind::RootfsFile | FdKind::HostFile { .. } | FdKind::Other => {}
        }
        true
    });
}

/// Whether the last close of a descriptor of `kind` needs no host import,
/// now or later, but one this Worker serves. True for a tmpfs file in kernel
/// memory, a kernel pipe, an eventfd, a connected stream socket with no
/// descriptors in flight in either direction, a rootfs file whose changes are
/// all in kernel memory, and a file in a host directory that a program opened.
/// On a KIFS root the last close of a file that has been unlinked by then
/// reclaims its blocks.
fn closes_here(kind: FdKind) -> bool {
    match kind {
        FdKind::KernelFile | FdKind::Pipe(_) | FdKind::EventFd(_) => true,
        // Closing one end can also discard what the other direction holds,
        // when the peer is already gone.
        FdKind::Stream(StreamPipes { recv, send }) => !carries_rights(recv) && !carries_rights(send),
        FdKind::RootfsFile => !crate::rootfs::is_kifs_root(),
        FdKind::HostFile { closable } => closable,
        FdKind::Listener(_) | FdKind::Other => false,
    }
}

/// Whether `fstat` and `lseek` run here: a descriptor of `kind` has its size
/// and metadata in kernel memory or behind the page cache.
fn fstats_here(kind: FdKind) -> bool {
    match kind {
        FdKind::KernelFile => true,
        FdKind::RootfsFile => true,
        FdKind::HostFile { .. } => true,
        FdKind::Pipe(_)
        | FdKind::Stream(_)
        | FdKind::EventFd(_)
        | FdKind::Listener(_)
        | FdKind::Other => false,
    }
}

/// Whether reads of the rootfs file `ofd` run here.
fn reads_here(ofd: &crate::ofd::OpenFileDesc) -> bool {
    crate::rootfs::reads_through_page_cache(ofd.host_handle)
}

/// Whether writes through `ofd` append. Only the kernel Worker's host side has
/// the descriptor that does so in one step with other programs on the host.
fn appends(ofd: &crate::ofd::OpenFileDesc) -> bool {
    ofd.status_flags() & wasm_posix_shared::flags::O_APPEND != 0
}

/// Whether `ofd` is a tmpfs or rootfs directory, whose position is kernel
/// state.
fn kernel_directory(ofd: &crate::ofd::OpenFileDesc) -> bool {
    ofd.file_type == FileType::Directory
        && (crate::rootfs::is_rootfs_file_handle(ofd.host_handle)
            || matches!(ofd.host_handle, crate::rootfs::ROOTFS_DIR_SENTINEL | crate::tmpfs::TMPFS_DIR_SENTINEL))
}

/// Whether closing `fd` runs here. One that names nothing fails. One whose
/// description another descriptor of the process still names needs nothing of
/// the host, unless its lock identity is yet to be asked for.
fn close_here(proc: &Process, fd: i32) -> bool {
    let Some(ofd) = fd_ofd(proc, fd) else { return true };
    if ofd.ref_count > 1 {
        return ofd.host_handle < 0
            || ofd.file_id.is_some()
            || !matches!(ofd.file_type, FileType::Regular | FileType::Directory);
    }
    let kind = ofd_kind(proc, ofd);
    closes_here(kind)
        || ((kind == FdKind::RootfsFile || kernel_directory(ofd))
            && (!crate::rootfs::is_rootfs_file_handle(ofd.host_handle)
                || crate::rootfs::closes_without_storage(ofd.host_handle)))
}

/// Whether `fstat` of `ofd` runs here: its metadata is in kernel memory or
/// behind the page cache. A named pipe's is that of a path.
fn fstat_here(proc: &Process, ofd: &crate::ofd::OpenFileDesc) -> bool {
    match ofd_kind(proc, ofd) {
        FdKind::Pipe(idx) => {
            // SAFETY: the caller holds the kernel lock.
            let pipe = unsafe { crate::pipe::global_pipe_table().get(idx as usize) };
            pipe.is_some_and(|pipe| !pipe.is_fifo())
        }
        // The rest are the same for every one of their kind.
        FdKind::EventFd(_) | FdKind::Stream(_) | FdKind::Listener(_) => true,
        kind => fstats_here(kind) || kernel_directory(ofd),
    }
}

/// The `O_*` flags of an `open` or `openat`.
fn open_flags(nr: u32, args: &[i64; 6]) -> u32 {
    args[if nr == SYS_OPEN { 1 } else { 2 }] as u32
}

/// Whether `nr` changes the names or attributes of entries that it finds by
/// path. Only entries of host directories are changed here
/// (`syscalls::begin_entry_change`).
fn changes_entries(nr: u32) -> bool {
    matches!(
        nr,
        SYS_MKDIR | SYS_MKDIRAT | SYS_RMDIR | SYS_UNLINK | SYS_UNLINKAT | SYS_RENAME | SYS_RENAMEAT | SYS_RENAMEAT2
            | SYS_LINK | SYS_LINKAT | SYS_SYMLINK | SYS_SYMLINKAT | SYS_CHMOD | SYS_FCHMODAT | SYS_FCHMODAT2
            | SYS_CHOWN | SYS_LCHOWN | SYS_FCHOWNAT | SYS_UTIMENSAT
    )
}

/// Whether a call that failed because it reached an import only the kernel
/// Worker serves (`refuse_worker_only_import`) left nothing behind, so the
/// channel can run it. An open rolls its descriptor back, but one that may
/// have created its file does not undo that.
fn reruns_on_channel(nr: u32, args: &[i64; 6]) -> bool {
    match nr {
        // On a KIFS root it creates only where that takes no storage.
        SYS_OPEN | SYS_OPENAT => {
            open_flags(nr, args) & wasm_posix_shared::flags::O_CREAT == 0 || crate::rootfs::is_kifs_root()
        }
        // The path is looked up before anything changes, and the change itself
        // takes no storage.
        _ if changes_entries(nr) => true,
        // A lock reads the file's size (`SEEK_END`) before it changes the
        // lock table, and a directory's position moves only once its entries
        // are read. The working directory changes only once the new one was
        // found.
        SYS_GETDENTS64 | SYS_GETCWD | SYS_CHDIR | SYS_READLINK | SYS_READLINKAT | SYS_REALPATH | SYS_READ | SYS_PREAD | SYS_STAT | SYS_LSTAT | SYS_STATX | SYS_FSTATAT | SYS_ACCESS | SYS_FACCESSAT | SYS_FACCESSAT2
        | SYS_FSTAT | SYS_LSEEK | SYS_LLSEEK | SYS_FCNTL => true,
        _ => false,
    }
}

/// The kind of `fd` if it takes advisory locks here: a regular file or
/// directory, of any backing, whose lock identity open recorded, or a memfd
/// (its identity is the memfd itself). The lock table, owners and
/// conflicts are all kernel state, so these locks need no host import,
/// except as `lock_eligible` describes. Device, procfs and synthetic files
/// keep the channel.
// Engines compile each Wasm function on its first call, so a separate
// function here adds a compile to the first lock call that reaches it.
// Inlined, it compiles with `lock_eligible`.
#[inline(always)]
fn lock_kind(proc: &Process, fd: i32) -> Option<FdKind> {
    let ofd = fd_ofd(proc, fd)?;
    let handle = ofd.host_handle;
    let lockable = match ofd.file_type {
        FileType::MemFd => true,
        FileType::Regular => {
            ofd.file_id.is_some()
                && (handle >= 0
                    || crate::tmpfs::is_tmpfs_file_handle(handle)
                    || crate::rootfs::is_rootfs_file_handle(handle))
        }
        FileType::Directory => ofd.file_id.is_some(),
        _ => false,
    };
    lockable.then(|| ofd_kind(proc, ofd))
}

/// Per-call eligibility of an advisory lock on a lockable descriptor. Two
/// steps need what only the kernel Worker's host side has:
///
/// - A `SEEK_END` range starts at the file's size, which a host-backed file
///   keeps in host storage. It runs here only where `fstat` does.
/// - A blocking request that conflicts parks, and its pin on the descriptor
///   is released when it ends (`park_woke`). If another thread closed the
///   descriptor meanwhile, that release is the last close, which needs the
///   host for a host-backed file. Such a request parks here only where
///   `close` runs here; elsewhere it runs here only when nothing conflicts
///   now (`advisory_lock_would_wait`, under the same kernel lock, so it
///   cannot park), and otherwise takes the channel, where it would wait
///   anyway.
///
/// A group task never parks here (`eligible`), so its blocking request runs
/// here only when nothing conflicts now, as on a host-backed file.
///
/// Where `fstat` and `close` both run here and the request may park, neither
/// applies, and the request is not read: `call` reads it from the program
/// only when needed.
// Engines compile each Wasm function on its first call, so a separate
// function here adds a compile to the first lock call that reaches it.
// Inlined, it compiles with `eligible`, which every in-thread syscall runs.
#[inline(always)]
fn lock_eligible(
    table: &crate::process_table::ProcessTable,
    proc: &Process,
    fd: i32,
    grouped: bool,
    call: impl FnOnce() -> Option<crate::syscalls::AdvisoryLockCall>,
) -> Option<bool> {
    let kind = lock_kind(proc, fd)?;
    let may_park = closes_here(kind) && !grouped;
    if fstats_here(kind) && may_park {
        return Some(false);
    }
    let call = call()?;
    if let crate::syscalls::AdvisoryLockCall::Fcntl { flock, .. } = call {
        if flock.l_whence as u32 == wasm_posix_shared::seek::SEEK_END && !fstats_here(kind) {
            return None;
        }
    }
    if !may_park
        && crate::syscalls::advisory_lock_would_wait(proc, table.advisory_locks(), fd, call, &mut WasmHostIO)
    {
        return None;
    }
    Some(false)
}

/// The `struct flock` a lock command points at. A pointer the program cannot
/// pass reads nothing; the channel then fails the call as it always has.
fn read_flock(pid: u32, pointer_width: u8, raw: i64) -> Option<wasm_posix_shared::WasmFlock> {
    // A wasm32 address may arrive sign-extended (`channel_fcntl_lock`).
    let addr = if pointer_width == 4 { raw as u32 as u64 } else { raw as u64 };
    let mut flock = core::mem::MaybeUninit::<wasm_posix_shared::WasmFlock>::uninit();
    let size = core::mem::size_of::<wasm_posix_shared::WasmFlock>();
    // SAFETY: WasmFlock is repr(C) plain integers; read_proc fills all
    // `size` bytes or reports failure.
    (addr != 0 && read_proc(pid, addr, flock.as_mut_ptr() as usize, size)).then(|| unsafe { flock.assume_init() })
}

/// Per-call eligibility, checked with the lock held and before dispatch, and
/// again after a sleep (`retry_token` then names the description a blocked
/// transfer pinned; 0 before). Returns the transport the dispatch uses
/// (`GUEST_IO` for a transfer with one buffer).
fn eligible(t: &DirectThread, nr: u32, args: &[i64; 6], retry_token: i64) -> Option<bool> {
    // A freeze ends a wait only where the kernel Worker keeps it, so every
    // call takes the channel while one is armed.
    if t.torn_down.load(Ordering::Relaxed) != 0 || crate::freeze::with(|freeze| freeze.is_armed()) {
        return None;
    }
    let (pid, tid, image, grouped) = (t.pid.get(), t.tid.get(), t.image.get(), t.grouped);
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    // A thread of an image exec replaced runs nothing here: the channel path
    // answers it with the exec retirement marker, which ends the thread.
    if table.image_request(pid, image) != Ok(crate::process_table::ImageRequest::Current) {
        return None;
    }
    let proc = table.get(pid)?;
    if proc.state != crate::process::ProcessState::Running {
        return None;
    }
    // A group task's call runs here only while its channel is idle: no call
    // captured there and no caught signal held for its completion, so this
    // call may hand libc a caught signal itself (`finish`).
    let group = if grouped {
        let task = table.memory_group_task(pid, tid).ok()??.record();
        if !table.group_channel_idle(task) {
            return None;
        }
        Some(task.group)
    } else {
        None
    };
    // Shared memory that is a copy in each process is reconciled at every
    // syscall boundary: `MAP_SHARED` mappings, except those of the caller's own
    // group, and SysV attachments. When all of an ordinary process's mappings
    // are anonymous this Worker does that itself (`sync_shared_memory`); the
    // kernel Worker does the rest. A call that uses a file another process may
    // map needs the descriptor fence, which reads other processes' memory.
    let mirrors = unsafe { crate::memory::global_shared_mapping_table() };
    if (proc.memory.needs_shared_mapping_step(group) && (grouped || !proc.memory.shared_mappings_are_anonymous()))
        || mirrors.sysv_mapping_count_for(pid) != 0
        || mirrors.has_kernel_file_backings()
        || (mirrors.has_file_backings() && descriptor_fence_for(nr, args) != DescriptorFence::None)
    {
        return None;
    }
    use crate::syscalls::AdvisoryLockCall;
    if let Some(direction) = transfer(nr) {
        return transfer_eligible(pid, proc, nr, direction, args, retry_token);
    }
    if awaits_readiness(nr) {
        return readiness_eligible(proc, tid, nr, args);
    }
    if matches!(nr, SYS_MMAP | SYS_MUNMAP | SYS_MPROTECT | SYS_BRK) {
        return memory_eligible(pid, proc, grouped, nr, args).then_some(false);
    }
    match nr {
        SYS_CLOCK_GETTIME => matches!(args[0], CLOCK_REALTIME | CLOCK_MONOTONIC).then_some(false),
        SYS_CLOSE => close_here(proc, args[0] as i32).then_some(false),
        // The new descriptor's old description is closed. With a bad old
        // descriptor, or the same one twice, nothing is.
        SYS_DUP2 | SYS_DUP3 => (args[0] as i32 == args[1] as i32
            || fd_ofd(proc, args[0] as i32).is_none()
            || close_here(proc, args[1] as i32))
        .then_some(false),
        SYS_PREAD | SYS_PWRITE => match fd_kind(proc, args[0] as i32) {
            FdKind::KernelFile => Some(true),
            FdKind::RootfsFile => (nr == SYS_PREAD && fd_ofd(proc, args[0] as i32).is_some_and(reads_here)).then_some(true),
            FdKind::HostFile { .. } => {
                (nr == SYS_PREAD || fd_ofd(proc, args[0] as i32).is_some_and(|ofd| !appends(ofd))).then_some(true)
            }
            _ => None,
        },
        SYS_FCNTL if fcntl_lock_command(args[1] as u32) => lock_eligible(table, proc, args[0] as i32, grouped, || {
            let flock = read_flock(pid, proc.pointer_width, args[2])?;
            Some(AdvisoryLockCall::Fcntl { cmd: args[1] as u32, flock })
        }),
        // The descriptor's flags and its description's, and duplicating it;
        // the rest take the channel.
        SYS_FCNTL => {
            use wasm_posix_shared::fcntl_cmd::{
                F_DUPFD, F_DUPFD_CLOEXEC, F_DUPFD_CLOFORK, F_GETFD, F_GETFL, F_SETFD, F_SETFL,
            };
            matches!(
                args[1] as u32,
                F_GETFD | F_SETFD | F_GETFL | F_SETFL | F_DUPFD | F_DUPFD_CLOEXEC | F_DUPFD_CLOFORK
            )
            .then_some(false)
        }
        // Whether the descriptor is a terminal, the terminal's settings, and
        // the descriptor's flags are kernel state (`stage_ioctl` passes only
        // those requests), but the host paces a sound stream's writes.
        SYS_IOCTL => fd_ofd(proc, args[0] as i32)
            .is_none_or(|ofd| ofd.file_type != crate::ofd::FileType::PcmPlayback)
            .then_some(false),
        SYS_EPOLL_CREATE | SYS_EPOLL_CREATE1 => Some(false),
        // A waiter in the kernel Worker must start watching a descriptor of
        // the host's that joins its set, so adding or changing one goes there.
        SYS_EPOLL_CTL => (!crate::syscalls::epoll_ctl_reads_event(args[1] as i32)
            || fd_ofd(proc, args[2] as i32).is_none_or(|ofd| ofd_kind(proc, ofd) != FdKind::Other))
            .then_some(false),
        // Only the kernel Worker can ask the host for the machine's address.
        SYS_SETSOCKOPT if (args[1] as u32, args[2] as u32) == (IPPROTO_IP, IP_MULTICAST_IF) => None,
        SYS_SETSOCKOPT | SYS_GETSOCKOPT | SYS_GETSOCKNAME | SYS_GETPEERNAME => {
            kernel_socket(proc, args[0] as i32).then_some(false)
        }
        // As the socket's last close: shutting down receiving discards what
        // is queued.
        SYS_SHUTDOWN => match fd_kind(proc, args[0] as i32) {
            kind @ FdKind::Stream(_) => closes_here(kind).then_some(false),
            _ => None,
        },
        SYS_FLOCK => lock_eligible(table, proc, args[0] as i32, grouped, || {
            Some(AdvisoryLockCall::Flock { operation: args[1] as u32 })
        }),
        // A wake completes kernel-owned parks; a wait parks in `wait_park`
        // like the channel's, and its thread sleeps on its wake word. A
        // requeue moves parks of either kind to its second word.
        // A group task never sleeps here: a replica asleep in the kernel
        // would not acknowledge its image's all-replica pause, which waits
        // for every replica's checkpoint (`memory_group::wait_queue`). Its
        // futex waits take the channel, which parks it in the SDK's queue.
        SYS_FUTEX => {
            let op = args[1] as u32;
            let requeue = matches!(futex_command(op), FUTEX_REQUEUE | FUTEX_CMP_REQUEUE);
            (futex_direct(op)
                && !(grouped && futex_waits(op))
                && (!requeue || guest_address_canonical(args[4], proc.pointer_width)))
                .then_some(false)
        }
        // The kernel reads the request and writes `rem` in the caller's own
        // memory; the thread times the sleep itself (`sleep_step`). A group
        // task never sleeps here (see `SYS_FUTEX`), so its sleeps take the
        // channel.
        SYS_NANOSLEEP | SYS_CLOCK_NANOSLEEP => {
            let first = if nr == SYS_NANOSLEEP { 0 } else { 2 };
            (!grouped
                && args[first..first + 2]
                    .iter()
                    .all(|&address| guest_address_canonical(address, proc.pointer_width)))
                .then_some(false)
        }
        SYS_FSTAT => fd_ofd(proc, args[0] as i32).is_some_and(|ofd| fstat_here(proc, ofd)).then_some(false),
        SYS_LSEEK | SYS_LLSEEK => fd_ofd(proc, args[0] as i32)
            .is_some_and(|ofd| fstats_here(ofd_kind(proc, ofd)) || kernel_directory(ofd))
            .then_some(false),
        SYS_FTRUNCATE | SYS_FCHMOD | SYS_FCHOWN => {
            matches!(fd_kind(proc, args[0] as i32), FdKind::HostFile { .. }).then_some(false)
        }
        // Its entries are in kernel memory or behind the page cache.
        SYS_GETDENTS64 => fd_ofd(proc, args[0] as i32).is_some_and(kernel_directory).then_some(false),
        // With no signal pending for the thread, blocked or not, no mask can
        // make one deliverable, so the call takes no signal action (a stop
        // needs the kernel Worker). The lock keeps a signal from arriving
        // before the dispatch. Nor does a new action then act on one.
        SYS_SIGPROCMASK | SYS_SIGACTION => (proc.pending_for(tid) == 0).then_some(false),
        _ => Some(false),
    }
}

/// Whether a memory call runs here: it changes only which of the process's
/// own private memory is mapped, and all of that lies in the memory the
/// process already has. Growing it takes the channel, since the kernel Worker
/// keeps views of it, as do files, devices, shared memory and grouped
/// processes, whose memory other processes see.
fn memory_eligible(pid: u32, proc: &Process, grouped: bool, nr: u32, args: &[i64; 6]) -> bool {
    use wasm_posix_shared::mmap::{MAP_ANONYMOUS, MAP_FIXED, MAP_SHARED, PROT_READ, PROT_WRITE};
    let has = |addr: usize, len: usize| {
        // SAFETY: the bridge only compares the range with the memory's size.
        u32::try_from(len).is_ok_and(|len| unsafe { host_proc_validate_range(pid as i32, addr as u64, len, 0) } == 0)
    };
    let pages = |len: usize| len.checked_add(0xFFFF).map(|len| len & !0xFFFF).filter(|&len| len != 0);
    let (addr, len) = (args[0] as u32 as usize, args[1] as u32 as usize);
    if grouped
        || proc.memory.needs_shared_mapping_step(None)
        || !args[..2].iter().all(|&arg| guest_address_canonical(arg, proc.pointer_width))
    {
        return false;
    }
    match nr {
        SYS_BRK => addr == 0 || has(0, addr),
        SYS_MMAP => {
            args[3] as u32 & (MAP_ANONYMOUS | MAP_SHARED | MAP_FIXED) == MAP_ANONYMOUS
                && args[5] == 0
                && pages(len).is_some_and(|len| proc.memory.placement(addr, len).is_some_and(|addr| has(addr, len)))
        }
        SYS_MUNMAP => pages(len).is_some_and(|len| proc.memory.unmaps_private_memory(addr, len)),
        // Taking an access away is not enforced, which the kernel logs.
        _ => args[2] as u32 & (PROT_READ | PROT_WRITE) == PROT_READ | PROT_WRITE,
    }
}

fn clear_mapping(pid: u32, (addr, len): (u64, u64)) -> bool {
    static ZEROES: [u8; 4096] = [0; 4096];
    (addr..addr + len).step_by(ZEROES.len()).all(|addr| write_proc(pid, addr, ZEROES.as_ptr() as usize, ZEROES.len()))
}

pub(super) fn read_proc(pid: u32, addr: u64, dst: usize, len: usize) -> bool {
    unsafe { host_proc_read_bytes(pid as i32, addr, dst as *mut u8, len as u32) == 0 }
}

pub(super) fn write_proc(pid: u32, addr: u64, src: usize, len: usize) -> bool {
    unsafe { host_proc_write_bytes(pid as i32, addr, src as *const u8, len as u32) == 0 }
}

fn header_u32(scratch: usize, offset: usize) -> u32 {
    unsafe { ((scratch + offset) as *const u32).read_unaligned() }
}

fn header_args(scratch: usize) -> [i64; 6] {
    read_args(scratch + channel::ARGS_OFFSET)
}

/// The arguments of the marshalled record at `data`.
fn record_args(data: usize) -> [i64; 6] {
    read_args(data + core::mem::offset_of!(wasm_posix_shared::channel_record::RecordHeader, scalar_args))
}

/// Six argument words at `at`, in this thread's scratch.
fn read_args(at: usize) -> [i64; 6] {
    core::array::from_fn(|i| unsafe { ((at + i * channel::ARG_SIZE) as *const i64).read_unaligned() })
}

/// Copy the NUL-terminated path at guest `addr` into scratch data and point
/// argument `index` at it, as the host's raw-path staging does.
fn stage_path(t: &DirectThread, args: &mut [i64; 6], index: usize) -> bool {
    let data = t.scratch + channel::DATA_OFFSET;
    // PATH_MAX, within the scratch data area.
    let limit = 4096usize.min(DIRECT_SCRATCH_BYTES - channel::DATA_OFFSET);
    let mut copied = 0usize;
    let src = args[index] as u64;
    let mut found = false;
    'copy: while copied < limit {
        let chunk = 256.min(limit - copied);
        if read_proc(t.pid.get(), src + copied as u64, data + copied, chunk) {
            let bytes = unsafe { core::slice::from_raw_parts((data + copied) as *const u8, chunk) };
            if bytes.contains(&0) {
                found = true;
                break;
            }
            copied += chunk;
            continue;
        }
        // The chunk runs past the end of guest memory; copy byte-wise up to
        // the terminator. A path that reaches the end unterminated is EFAULT
        // territory, which the channel path reports.
        for i in 0..chunk {
            if !read_proc(t.pid.get(), src + (copied + i) as u64, data + copied + i, 1) {
                break 'copy;
            }
            if unsafe { *((data + copied + i) as *const u8) } == 0 {
                found = true;
                break 'copy;
            }
        }
        break;
    }
    if found {
        args[index] = data as i64;
    }
    found
}

/// What a staged call writes back to the program when it succeeds:
/// guest address, offset in the scratch data area, and length.
type StagedOutputs = [(u64, usize, usize); 3];

/// Read a `struct timespec` as the milliseconds the kernel's handlers take,
/// as the channel's host does. `None` for one whose error the channel
/// reports, or too long for them.
fn read_timeout(pid: u32, addr: i64) -> Option<i64> {
    let mut spec = [0i64; 2];
    if !read_proc(pid, addr as u32 as u64, spec.as_mut_ptr() as usize, 16) {
        return None;
    }
    timeout_ms(spec[0], spec[1], 1_000_000_000)
}

/// `sec` seconds and `part` of `whole` as milliseconds.
fn timeout_ms(sec: i64, part: i64, whole: i64) -> Option<i64> {
    if sec < 0 || !(0..whole).contains(&part) {
        return None;
    }
    let ms = sec.checked_mul(1000)?.checked_add(part / (whole / 1000))?;
    i32::try_from(ms).is_ok().then_some(ms)
}

/// Copy a `poll` or `ppoll` request into scratch: the descriptor array, and
/// `ppoll`'s timeout. The array is read once, when the call starts, and
/// kept there while the call sleeps. `None` leaves the call to the channel:
/// an array larger than the scratch, a signal mask, or an argument whose
/// error the channel reports.
fn stage_poll(t: &DirectThread, nr: u32, args: &mut [i64; 6]) -> Option<StagedOutputs> {
    let data = t.scratch + channel::DATA_OFFSET;
    let count = args[1] as u32 as usize;
    let len = count.checked_mul(core::mem::size_of::<wasm_posix_shared::WasmPollFd>())?;
    let addr = args[0] as u32 as u64;
    if len > DIRECT_SCRATCH_BYTES - channel::DATA_OFFSET || (len != 0 && !read_proc(t.pid.get(), addr, data, len)) {
        return None;
    }
    if nr == SYS_PPOLL {
        if args[3] != 0 {
            return None;
        }
        args[2] = if args[2] == 0 { -1 } else { read_timeout(t.pid.get(), args[2])? };
        args[3..].fill(0);
    }
    args[0] = data as i64;
    Some([(addr, 0, len), (0, 0, 0), (0, 0, 0)])
}

/// Copy a `select` or `pselect6` request into scratch: its sets at the
/// offsets the kernel's handler requires, the originals after them
/// ([`original_sets_offset`]), and the timeout. `None` as for
/// [`stage_poll`].
fn stage_select(t: &DirectThread, nr: u32, args: &mut [i64; 6]) -> Option<StagedOutputs> {
    let (pid, data) = (t.pid.get(), t.scratch + channel::DATA_OFFSET);
    args[0] = i64::from(args[0] as i32);
    let slot = wasm_posix_shared::select::slot_bytes(args[0]).ok()?;
    if 6 * slot > DIRECT_SCRATCH_BYTES - channel::DATA_OFFSET {
        return None;
    }
    // A program's `fd_set` is an array of its words; only wasm32 programs
    // run calls here.
    let len = (args[0] as usize).div_ceil(32) * 4;
    // SAFETY: within this thread's scratch, as just checked.
    unsafe { core::ptr::write_bytes(data as *mut u8, 0, 6 * slot) };
    let mut outputs = [(0, 0, 0); 3];
    for index in 0..3 {
        let addr = args[index + 1] as u32 as u64;
        args[index + 1] = 0;
        if addr == 0 || len == 0 {
            continue;
        }
        if !read_proc(pid, addr, data + (3 + index) * slot, len) {
            return None;
        }
        args[index + 1] = (data + index * slot) as i64;
        outputs[index] = (addr, index * slot, len);
    }
    args[4] = if args[4] == 0 {
        -1
    } else if nr == SYS_PSELECT6 {
        read_timeout(pid, args[4])?
    } else {
        // `struct timeval` with the program's 32-bit `long`s.
        let mut time = [0i32; 2];
        if !read_proc(pid, args[4] as u32 as u64, time.as_mut_ptr() as usize, 8) {
            return None;
        }
        timeout_ms(i64::from(time[0]), i64::from(time[1]), 1_000_000)?
    };
    if nr == SYS_PSELECT6 && args[5] != 0 {
        // The mask's address and size.
        let mut mask = [0u32; 2];
        if !read_proc(pid, args[5] as u32 as u64, mask.as_mut_ptr() as usize, 8) || mask[0] != 0 {
            return None;
        }
    }
    args[5] = 0;
    Some(outputs)
}

/// Prepare an `accept` or `accept4` request: room in scratch for the peer's
/// address, then its length, laid out as the channel's host does. `None`
/// for an argument whose error the channel reports.
fn stage_accept(t: &DirectThread, args: &mut [i64; 6]) -> Option<StagedOutputs> {
    if args[1] == 0 {
        // The length is ignored without an address.
        args[2] = 0;
        return Some([(0, 0, 0); 3]);
    }
    let (address, length) = (args[1] as u32 as u64, args[2] as u32 as u64);
    let mut capacity = 0i32;
    if length == 0 || !read_proc(t.pid.get(), length, &mut capacity as *mut i32 as usize, 4) {
        return None;
    }
    let capacity = usize::try_from(capacity).ok()?.min(wasm_posix_shared::kernel_scratch_wire::SOCKADDR_STORAGE_BYTES as usize);
    let data = t.scratch + channel::DATA_OFFSET;
    let length_offset = capacity.next_multiple_of(8);
    // SAFETY: at most 136 bytes of this thread's scratch.
    unsafe { ((data + length_offset) as *mut u32).write_unaligned(capacity as u32) };
    args[1] = data as i64;
    args[2] = (data + length_offset) as i64;
    Some([(address, 0, capacity), (length, length_offset, 4), (0, 0, 0)])
}

/// Prepare a `prctl`: only the two thread-name options take a buffer.
fn stage_prctl(t: &DirectThread, args: &mut [i64; 6]) -> Option<StagedOutputs> {
    use wasm_posix_shared::prctl::{PR_GET_NAME, PR_SET_NAME};
    let option = args[0] as u32;
    let mut outputs = [(0, 0, 0); 3];
    if matches!(option, PR_SET_NAME | PR_GET_NAME) {
        let len = wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize;
        let (addr, data) = (args[1] as u32 as u64, t.scratch + channel::DATA_OFFSET);
        if addr == 0 || !read_proc(t.pid.get(), addr, data, len) {
            return None;
        }
        args[1] = data as i64;
        if option == PR_GET_NAME {
            outputs[0] = (addr, 0, len);
        }
    }
    Some(outputs)
}

/// Prepare one of the `ioctl` requests the kernel answers from its own state
/// ([`eligible`] checks the descriptor), laid out as the channel's host
/// does. `None` for the others, and for an address whose error the channel
/// reports.
fn stage_ioctl(t: &DirectThread, args: &mut [i64; 6]) -> Option<StagedOutputs> {
    use wasm_posix_shared::ioctl_contract::{
        request_contract, FIOCLEX, FIONBIO, FIONCLEX, TCGETS, TIOCGPGRP, TIOCGWINSZ,
    };
    let request = args[1] as u32;
    let mut outputs = [(0, 0, 0); 3];
    let addr = args[2] as u32 as u64;
    args[1] = i64::from(request);
    args[2..].fill(0);
    match request {
        FIOCLEX | FIONCLEX => {}
        TCGETS | TIOCGPGRP | TIOCGWINSZ | FIONBIO => {
            let len = request_contract(request)?.size_for_pointer_width(4)? as usize;
            let data = t.scratch + channel::DATA_OFFSET;
            // Reading an answer's room also checks its address.
            if addr == 0 || !read_proc(t.pid.get(), addr, data, len) {
                return None;
            }
            (args[2], args[3]) = (data as i64, len as i64);
            if request != FIONBIO {
                outputs[0] = (addr, 0, len);
            }
        }
        _ => return None,
    }
    Some(outputs)
}

/// Copy `epoll_ctl`'s event into scratch, unless the call ignores it.
fn stage_epoll_ctl(t: &DirectThread, args: &mut [i64; 6]) -> Option<StagedOutputs> {
    let event = args[3] as u32 as u64;
    args[3] = 0;
    if event != 0 && crate::syscalls::epoll_ctl_reads_event(args[1] as i32) {
        let data = t.scratch + channel::DATA_OFFSET;
        if !read_proc(t.pid.get(), event, data, core::mem::size_of::<wasm_posix_shared::WasmEpollEvent>()) {
            return None;
        }
        args[3] = data as i64;
    }
    Some([(0, 0, 0); 3])
}

/// Give the program's request the time its readiness wait has left, before
/// the channel takes it over: the channel times the request as a new one.
/// The request is in the program's own channel, which libc filled for this
/// call and does not read back. `ppoll` and the `select` calls take a
/// pointer, so its structure goes in the channel's data area, which a
/// request like this leaves unused.
fn hand_over_timeout(t: &DirectThread, chan: u64, nr: u32, left_ms: i64) {
    let pid = t.pid.get();
    let arg = chan + (channel::ARGS_OFFSET + timeout_arg(nr) * channel::ARG_SIZE) as u64;
    let mut value = left_ms;
    let data = chan + channel::DATA_OFFSET as u64;
    if matches!(nr, SYS_PPOLL | SYS_PSELECT6) {
        let spec = [left_ms / 1000, left_ms % 1000 * 1_000_000];
        write_proc(pid, data, spec.as_ptr() as usize, 16);
        value = data as i64;
    } else if nr == SYS_SELECT {
        let time = [(left_ms / 1000) as i32, (left_ms % 1000 * 1000) as i32];
        write_proc(pid, data, time.as_ptr() as usize, 8);
        value = data as i64;
    }
    write_proc(pid, arg, &value as *const i64 as usize, channel::ARG_SIZE);
}

/// Dispatch one request with the lock held: `args` as staged (a path, a
/// `poll` array or a `select` set points into scratch), or the record in
/// scratch. Returns `(result, errno)` as the channel encodes them; a
/// record's outputs are back at their spans, and a readiness wait's where
/// it was staged.
fn dispatch_locked(
    t: &DirectThread,
    nr: u32,
    args: &[i64; 6],
    guest_io: bool,
    transport: ChannelTransport,
    retry_token: i64,
) -> (i64, u32) {
    let pid = t.pid.get();
    if kernel_set_current_tid(pid, t.tid.get()) < 0 {
        return (-1, Errno::ESRCH as u32);
    }
    let region = match ChannelScratchRegion::new(
        t.scratch + channel::DATA_OFFSET,
        DIRECT_SCRATCH_BYTES - channel::DATA_OFFSET,
    ) {
        Ok(region) => region,
        Err(error) => return refuse_bound(error),
    };
    let outcome = match transport {
        ChannelTransport::Raw if guest_io => dispatch_request::<true>(pid, nr, args, region, retry_token),
        ChannelTransport::Raw => dispatch_request::<false>(pid, nr, args, region, retry_token),
        ChannelTransport::Record => {
            // SAFETY: the scratch belongs to this thread, and nothing else
            // touches it during this synchronous dispatch.
            let prepared = match unsafe { crate::channel_scratch::prepare_record_transport(region, nr) } {
                Ok(prepared) => prepared,
                Err(error) => return refuse_bound(error),
            };
            let outcome =
                dispatch_request::<false>(pid, nr, &prepared.args, prepared.dispatch_region, retry_token);
            // SAFETY: the plan's ranges lie in the record just dispatched.
            unsafe { prepared.copy_back.apply() };
            outcome
        }
    };
    (outcome.channel_result, outcome.channel_errno)
}

/// Fail a request that was refused before dispatch, consuming the task
/// binding a dispatch would have consumed.
fn refuse_bound(error: Errno) -> (i64, u32) {
    unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
    (-1, error as u32)
}

/// Which syscalls must never arrive as a marshalled record
/// (`host_raw_syscalls`), as a table because every record is checked.
static RAW_ONLY: [bool; COUNTED_SYSCALLS] = {
    let raw = wasm_posix_shared::host_raw_syscalls::HOST_RAW_SYSCALLS;
    let mut table = [false; COUNTED_SYSCALLS];
    let mut i = 0;
    while i < raw.len() {
        if (raw[i] as usize) < COUNTED_SYSCALLS {
            table[raw[i] as usize] = true;
        }
        i += 1;
    }
    table
};

/// Run one syscall from the guest channel at `chan` (a guest address) in
/// this thread. Returns 0 when the result has been written to the guest's
/// channel, [`DIRECT_FALLBACK`] when libc must use the channel path (no side
/// effect has happened), or [`DIRECT_EXITED`].
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_syscall(chan: u64) -> i32 {
    // No channel is at address 0.
    reserve_stack(u32::from(chan == 0));
    let Some(t) = current_thread().filter(|t| t.pid.get() != 0) else {
        return DIRECT_FALLBACK;
    };
    t.calls.fetch_add(1, Ordering::Relaxed);
    let fallback_nr = |nr: u32| {
        t.fallbacks.fetch_add(1, Ordering::Relaxed);
        syscall_counts::handed_over(nr);
        DIRECT_FALLBACK
    };
    // 1. Copy the header out of guest memory (no lock: scratch is ours).
    if !read_proc(t.pid.get(), chan, t.scratch, channel::HEADER_SIZE) {
        return fallback_nr(u32::MAX);
    }
    let nr = header_u32(t.scratch, channel::SYSCALL_OFFSET);
    let fallback = || fallback_nr(nr);
    let flags = header_u32(t.scratch, channel::REQUEST_FLAGS_OFFSET);
    // Cancellation-point calls are accepted: cancellation only acts on a
    // call that blocks, and a direct sleep honors it (see `cancel_requested`).
    // Signal-deferring host completions never reach this entry.
    const ACCEPTED: u32 = channel::REQUEST_FLAG_OPAQUE_RECORD
        | channel::REQUEST_FLAG_CANCELLATION_POINT
        | channel::REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED
        | checkpoint_v1::REQUEST_FLAG;
    if !direct_syscall(nr) || flags & !ACCEPTED != 0 {
        return fallback();
    }
    let cancel_wake = flags & channel::REQUEST_FLAG_CANCELLATION_POINT != 0
        && flags & channel::REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED != 0;
    let record = flags & channel::REQUEST_FLAG_OPAQUE_RECORD != 0;
    // The program wrote the header, so it may mark any call as a record. For
    // one that must be raw, the arguments below would not have been staged,
    // and the kernel would follow the program's numbers as its own
    // addresses. The channel refuses such a request with `EINVAL`.
    if record && RAW_ONLY[nr as usize] {
        return fallback();
    }
    let mut args = header_args(t.scratch);
    // As the program passed them, before any path is staged: the trace.
    let program_args = args;
    let mut record_len = 0usize;
    let mut outputs: StagedOutputs = [(0, 0, 0); 3];
    if record {
        use wasm_posix_shared::channel_record::{RECORD_HEADER_BYTES, RECORD_INLINE_BUDGET, RECORD_LEN_OFFSET};
        let data = t.scratch + channel::DATA_OFFSET;
        if !read_proc(t.pid.get(), chan + channel::DATA_OFFSET as u64, data, RECORD_HEADER_BYTES) {
            return fallback();
        }
        record_len = header_u32(data, RECORD_LEN_OFFSET) as usize;
        let budget = RECORD_INLINE_BUDGET.min(DIRECT_SCRATCH_BYTES - channel::DATA_OFFSET);
        if !(RECORD_HEADER_BYTES..=budget).contains(&record_len)
            || !read_proc(
                t.pid.get(),
                chan + (channel::DATA_OFFSET + RECORD_HEADER_BYTES) as u64,
                data + RECORD_HEADER_BYTES,
                record_len - RECORD_HEADER_BYTES,
            )
        {
            return fallback();
        }
        // The arguments that will run are the record's, so eligibility is
        // judged by those, whatever the program wrote in the header.
        args = record_args(data);
    } else if matches!(nr, SYS_OPEN | SYS_ACCESS | SYS_CHDIR) {
        if !stage_path(t, &mut args, 0) {
            return fallback();
        }
    } else if matches!(nr, SYS_OPENAT | SYS_FACCESSAT | SYS_FACCESSAT2) {
        if !stage_path(t, &mut args, 1) {
            return fallback();
        }
    } else if let SYS_POLL | SYS_PPOLL | SYS_SELECT | SYS_PSELECT6 | SYS_ACCEPT | SYS_ACCEPT4 | SYS_EPOLL_CTL
    | SYS_PRCTL | SYS_IOCTL = nr
    {
        let staged = match nr {
            SYS_PRCTL => stage_prctl(t, &mut args),
            SYS_IOCTL => stage_ioctl(t, &mut args),
            SYS_POLL | SYS_PPOLL => stage_poll(t, nr, &mut args),
            SYS_SELECT | SYS_PSELECT6 => stage_select(t, nr, &mut args),
            SYS_EPOLL_CTL => stage_epoll_ctl(t, &mut args),
            _ => stage_accept(t, &mut args),
        };
        match staged {
            Some(staged) => outputs = staged,
            None => return fallback(),
        }
    } else if !matches!(
        nr,
        SYS_GETPID | SYS_GETPPID | SYS_CLOSE | SYS_READ | SYS_WRITE | SYS_PREAD | SYS_PWRITE | SYS_LSEEK
            | SYS_FUTEX | SYS_SCHED_YIELD | SYS_FCNTL | SYS_FLOCK | SYS_NANOSLEEP
            | SYS_CLOCK_NANOSLEEP | SYS_READV | SYS_WRITEV | SYS_SEND | SYS_RECV | SYS_SENDTO | SYS_RECVFROM
            | SYS_SENDMSG | SYS_RECVMSG | SYS_EPOLL_PWAIT | SYS_EPOLL_CREATE | SYS_EPOLL_CREATE1 | SYS_SHUTDOWN
            | SYS_DUP | SYS_DUP2 | SYS_DUP3 | SYS_SET_TID_ADDRESS | SYS_GETTID | SYS_GETPGID | SYS_GETPGRP
            | SYS_GETSID | SYS_GETUID | SYS_GETEUID | SYS_GETGID | SYS_GETEGID | SYS_UMASK
            | SYS_MMAP | SYS_MUNMAP | SYS_MPROTECT | SYS_BRK | SYS_FCHDIR | SYS_FTRUNCATE | SYS_FCHMOD | SYS_FCHOWN
    ) {
        // A pointer-bearing syscall libc did not marshal as a record.
        return fallback();
    }
    let transport = if record { ChannelTransport::Record } else { ChannelTransport::Raw };

    // 2. Run it under the kernel lock, sleeping and retrying while a
    //    blocking transfer on a pipe, eventfd or stream socket would
    //    block, or a readiness wait finds nothing ready. Everything that runs
    //    with the lock held runs on the shared kernel stack; this thread's
    //    own small stack carries only the lock, the sleep and the copies.
    let mut bkl = Bkl::acquire();
    let mut step = LockedStep {
        t,
        nr,
        args,
        transport,
        cancel_wake,
        checkpoint: flags & checkpoint_v1::REQUEST_FLAG != 0,
        guest_io: false,
        first: true,
        woke: false,
        dispatched: false,
        turn: false,
        retry_token: 0,
        blocking: None,
        slept: false,
        deadline: None,
        left_ms: None,
        park: 0,
        sleep: None,
        timeout: None,
        program_args,
        outcome: Outcome::Done,
        ret: 0,
        errno: 0,
        ring: false,
    };
    let mut hurried = false;
    loop {
        on_shared_stack(|| locked_step(&mut step));
        match step.outcome {
            Outcome::Done => break,
            Outcome::Sleep => {
                // What the step left the kernel Worker does not wait for
                // the end of this sleep.
                if core::mem::take(&mut step.ring) {
                    notify_doorbell();
                }
                // The log of a replay can name a retry of this call next,
                // before the call sleeps here: nothing would wake it. A step
                // that does not take that retry sleeps the next time.
                let retry_now = !hurried && crate::replication::retry_is_next(t.pid.get(), t.tid.get());
                hurried = retry_now;
                match step.timeout.take() {
                    _ if retry_now => {}
                    Some(ns) => BKL.sleep_on_for::<KernelFutex>(bkl.0, &t.wake, ns, DEFAULT_SPINS),
                    None => BKL.sleep_on::<KernelFutex>(bkl.0, &t.wake, DEFAULT_SPINS),
                }
                sleepq::unregister(&t.wake);
                step.woke = true;
            }
            Outcome::Fallback => {
                drop(bkl);
                if let Some(left) = step.left_ms {
                    hand_over_timeout(t, chan, nr, left);
                }
                return fallback();
            }
            Outcome::Exited => {
                drop(bkl);
                if step.ring {
                    notify_doorbell();
                }
                return DIRECT_EXITED;
            }
        }
    }
    let (ret, errno) = (step.ret, step.errno);
    syscall_counts::served(nr);
    let sig = t.sig.0.get() as usize;
    bkl.0 = me();
    drop(bkl);
    if step.ring {
        notify_doorbell();
    }

    // 6. Publish the result into the guest's channel (no lock: scratch and
    //    the guest channel belong to this thread).
    if !clear_mapping(t.pid.get(), t.to_clear.take()) {
        return -(Errno::EFAULT as i32);
    }
    unsafe {
        ((t.scratch + channel::RETURN_OFFSET) as *mut i64).write_unaligned(ret);
        ((t.scratch + channel::ERRNO_OFFSET) as *mut u32).write_unaligned(errno);
    }
    if accepts(nr) && errno == 0 {
        // Only the bytes the address has, not all the room it was given.
        let length = header_u32(t.scratch, channel::DATA_OFFSET + outputs[1].1) as usize;
        outputs[0].2 = outputs[0].2.min(length);
    }
    let ok = write_proc(
        t.pid.get(),
        chan + channel::RETURN_OFFSET as u64,
        t.scratch + channel::RETURN_OFFSET,
        channel::RETURN_SIZE + channel::ERRNO_SIZE,
    ) && (!record
        || errno != 0
        || write_proc(
            t.pid.get(),
            chan + channel::DATA_OFFSET as u64,
            t.scratch + channel::DATA_OFFSET,
            record_len,
        ))
        && (errno != 0
            || outputs.iter().all(|&(addr, offset, len)| {
                len == 0 || write_proc(t.pid.get(), addr, t.scratch + channel::DATA_OFFSET + offset, len)
            }))
        && write_proc(t.pid.get(), chan + channel::SIG_BASE as u64, sig, channel::SIG_DELIVERY_SIZE);
    if ok { 0 } else { -(Errno::EFAULT as i32) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// `ret`/`errno` hold the result; the caught signal record is staged.
    Done,
    /// Registered on the sleep queue; sleep on the wake word, then step again.
    Sleep,
    /// Not eligible (no side effect happened, or only one the channel's
    /// replay of the same call expects, as a waiting open's); libc uses the
    /// channel.
    Fallback,
    /// A default signal action ended the process.
    Exited,
}

/// One direct syscall's state across lock-held steps. Lives on the calling
/// thread's own stack; each step runs on the shared kernel stack.
struct LockedStep<'a> {
    t: &'a DirectThread,
    nr: u32,
    args: [i64; 6],
    transport: ChannelTransport,
    cancel_wake: bool,
    /// The request reads a checkpoint request from its completion.
    checkpoint: bool,
    guest_io: bool,
    first: bool,
    woke: bool,
    /// The call ran once here; another run is a retry in the replication log.
    dispatched: bool,
    /// The last sleep waited for the turn of this call in a replay
    /// (`runtime_core::replication`), not for the call itself.
    turn: bool,
    /// A blocked transfer is retained by the kernel and replayed with the
    /// retry token the first EAGAIN created, exactly as the host retries a
    /// parked channel request; the token is released at the terminal result.
    retry_token: i64,
    /// Whether a transfer that would block may wait, decided when it first
    /// would: another thread may change `O_NONBLOCK` while it sleeps.
    blocking: Option<bool>,
    /// The transfer has slept here. Its descriptor may be closed since, so
    /// it finishes here. A socket timeout set since then applies to calls
    /// that start after it.
    slept: bool,
    /// When a readiness wait, or a transfer on a socket with a timeout, ends
    /// (`CLOCK_MONOTONIC` nanoseconds), set when it first would sleep.
    deadline: Option<i64>,
    /// The timeout a readiness wait that slept hands to the channel.
    left_ms: Option<i64>,
    /// The `wait_park` generation this thread sleeps on (a futex wait), or 0.
    park: u64,
    /// The sleep this thread is in (nanosleep, clock_nanosleep).
    sleep: Option<DirectSleep>,
    /// How long [`Outcome::Sleep`] may last, or until a wakeup if `None`.
    timeout: Option<i64>,
    /// The arguments as the program passed them, for the syscall trace.
    program_args: [i64; 6],
    outcome: Outcome,
    ret: i64,
    errno: u32,
    /// The doorbell was bumped under the lock; notify the kernel Worker once
    /// the lock is released (`notify_doorbell`).
    ring: bool,
}

impl LockedStep<'_> {
    fn release_token(&mut self) {
        if self.retry_token > 0 {
            kernel_blocking_retry_release(self.t.pid.get(), self.t.tid.get(), self.retry_token);
            self.retry_token = 0;
        }
    }
}

/// One step of a direct syscall with the kernel lock held: eligibility, one
/// dispatch, and either a sleep registration or the terminal result
/// (default signal actions, the caught-signal record, the doorbell).
fn locked_step(s: &mut LockedStep) {
    let t = s.t;
    let (pid, tid, nr) = (t.pid.get(), t.tid.get(), s.nr);
    let first = s.first;
    // A call is noted in the trace by the path that runs it, so one the
    // channel may still take over is noted after its first attempt.
    let may_rerun = reruns_on_channel(nr, &s.args);
    let note_after = may_rerun || matches!(nr, SYS_OPEN | SYS_OPENAT);
    if s.first {
        s.first = false;
        if !t.clock_runs.replace(true) {
            start_clock(pid, tid);
        }
        match eligible(t, nr, &s.args, 0) {
            Some(guest_io) => {
                s.guest_io = guest_io;
                if !note_after {
                    crate::syscall_trace::note(&mut WasmHostIO, pid, tid, nr, s.program_args);
                }
            }
            None => {
                s.outcome = Outcome::Fallback;
                return;
            }
        }
    }
    if s.woke {
        note_thread_at(pid, tid, At::Program);
    }
    // The host is ending the process. Nothing was transferred, and what the
    // call held is released here, so it can be made again on the channel. A
    // park may have been decided already, which `park_woke` finds first.
    if s.woke && s.park == 0 && t.torn_down.load(Ordering::Relaxed) != 0 {
        s.woke = false;
        if awaits_readiness(nr) {
            end_readiness_wait(t, nr);
        }
        s.release_token();
        s.outcome = Outcome::Fallback;
        return;
    }
    if s.woke && core::mem::take(&mut s.turn) {
        // Nothing of the call ended the sleep: it asks for its turn again,
        // on the channel when a freeze was armed meanwhile.
        s.woke = false;
        if eligible(t, nr, &s.args, s.retry_token).is_none() {
            s.release_token();
            s.outcome = Outcome::Fallback;
            return;
        }
    }
    // A thread that woke reads the clock without a dispatch. A copy that
    // follows a log which still grows sleeps until a feed brings that
    // reading (`replication::awaits_reading`), and then comes here again.
    let reads_clock = s.sleep.is_some() || s.park == 0 && awaits_readiness(nr) && s.deadline.is_some();
    if s.woke && reads_clock && crate::replication::awaits_reading(pid, tid) {
        return sleep_on_channel(s, WaitChannel::Turn);
    }
    if s.woke && s.sleep.is_some() {
        s.woke = false;
        return sleep_step(s, None);
    }
    if s.woke && s.park != 0 {
        s.woke = false;
        return park_woke(s);
    }
    if s.woke && awaits_readiness(nr) {
        s.woke = false;
        if !readiness_woke(s) {
            return;
        }
    }
    if s.woke {
        s.woke = false;
        if signal_pending(t) || (s.cancel_wake && t.cancel_requested.swap(0, Ordering::Relaxed) != 0) {
            // Interrupted: report EINTR; libc runs the handler (and
            // SA_RESTART), or acts on the pending cancellation, as it does
            // for a channel EINTR.
            s.release_token();
            return finish(s, -1, Errno::EINTR as u32);
        }
        if eligible(t, nr, &s.args, s.retry_token).is_none() {
            // The process stopped or acquired a shared file while asleep,
            // or the next receive meets passed descriptors. Nothing was
            // transferred, so the channel path can take the call over,
            // unless another thread closed the descriptor meanwhile: a new
            // request would then fail, or name another file, where a request
            // parked on the channel keeps its description. Such a call is
            // finished here instead, once the process runs. So is one with a
            // socket timeout whose process stopped, since the channel would
            // time it afresh.
            let table = unsafe { &*PROCESS_TABLE.0.get() };
            let current = table.image_request(pid, t.image.get()) == Ok(crate::process_table::ImageRequest::Current);
            let proc = table.get(pid).filter(|_| current);
            let renamed = proc.is_some_and(|proc| !names_pinned(proc, s.args[0] as i32, s.retry_token));
            match proc {
                Some(proc)
                    if proc.state != crate::process::ProcessState::Running && (renamed || s.deadline.is_some()) =>
                {
                    if let Some(wait) = transfer_wait(proc, nr, &s.args, s.retry_token) {
                        // Until it is continued, whatever its deadline: a
                        // stopped process returns from nothing.
                        return transfer_sleep(s, wait.channel);
                    }
                }
                Some(_) if renamed => {}
                _ => {
                    s.release_token();
                    s.outcome = Outcome::Fallback;
                    return;
                }
            }
        }
    }
    // The threads of a memory group follow no recorded order.
    if !t.grouped && !crate::replication::dispatch(pid, tid, s.dispatched) {
        // A replay runs the call of another task first.
        s.turn = true;
        return sleep_on_channel(s, WaitChannel::Turn);
    }
    s.dispatched = true;
    // The turn that this call took can leave the next to a call that the
    // kernel Worker keeps, or to an event of the host: that Worker runs it.
    if crate::replication::take_worker_owed() {
        bump_doorbell(s);
    }
    if matches!(nr, SYS_NANOSLEEP | SYS_CLOCK_NANOSLEEP) {
        return start_sleep(s);
    }
    if selects(nr) {
        restore_sets(&s.args);
    }
    WORKER_ONLY_IMPORT.store(false, Ordering::Relaxed);
    KERNEL_WORKERS_CALL.store(false, Ordering::Relaxed);
    let (ret, errno) = dispatch_locked(t, nr, &s.args, s.guest_io, s.transport, s.retry_token);
    if KERNEL_WORKERS_CALL.swap(false, Ordering::Relaxed) {
        s.release_token();
        s.outcome = Outcome::Fallback;
        return;
    }
    if WORKER_ONLY_IMPORT.swap(false, Ordering::Relaxed) && errno != 0 && may_rerun {
        // The call needed something only the kernel Worker reaches: group
        // storage, from which procfs generates a grouped process's status, or
        // a page of `/` that is not cached. Anything else that reached it
        // keeps its failure, which the docs list as a limit.
        s.release_token();
        s.outcome = Outcome::Fallback;
        return;
    }
    if first && note_after {
        crate::syscall_trace::note(&mut WasmHostIO, pid, tid, nr, s.program_args);
    }
    if errno == Errno::EAGAIN as u32 && matches!(nr, SYS_OPEN | SYS_OPENAT) {
        // An open that must wait (a FIFO with no peer yet) records its
        // waiter and reports EAGAIN; the kernel Worker parks such an open
        // and replays it, and the replay finds the waiter. Handing the call
        // to the channel is that replay, so the kernel Worker does the wait.
        s.outcome = Outcome::Fallback;
        return;
    }
    if errno == Errno::EAGAIN as u32 && awaits_readiness(nr) {
        return readiness_sleep(s);
    }
    if errno == Errno::EAGAIN as u32 && transfer(nr).is_some() {
        let table = unsafe { &*PROCESS_TABLE.0.get() };
        let wait = table.get(pid).and_then(|proc| transfer_wait(proc, nr, &s.args, s.retry_token));
        if let Some(wait) = wait {
            if s.retry_token == 0 {
                let token = kernel_blocking_retry_token(pid, tid, nr);
                if token < 0 {
                    return finish(s, -1, (-token) as u32);
                }
                s.retry_token = token;
            }
            if s.cancel_wake && t.cancel_requested.swap(0, Ordering::Relaxed) != 0 {
                s.release_token();
                return finish(s, -1, Errno::EINTR as u32);
            }
            let blocking = *s.blocking.get_or_insert(wait.blocking);
            let timed = wait.timeout_us > 0;
            let build = timed && crate::image_build_determinism::epoch_sec().is_some();
            if blocking && (t.grouped || build) && !s.slept {
                // A group task never sleeps here (`eligible`), and an image
                // build's timed waits advance its own clock, on the channel
                // (`readiness_eligible`). Nothing was transferred, so the
                // channel can take the call over and wait for it.
                s.release_token();
                s.outcome = Outcome::Fallback;
                return;
            }
            let mut left = None;
            if blocking && (s.deadline.is_some() || timed && !s.slept) {
                let now = match crate::wait_park::now_ns(&mut WasmHostIO) {
                    Ok(now) => now,
                    Err(error) => {
                        s.release_token();
                        return finish(s, -1, error as u32);
                    }
                };
                let length = i64::try_from(wait.timeout_us).unwrap_or(i64::MAX).saturating_mul(1000);
                let deadline = *s.deadline.get_or_insert(now.saturating_add(length));
                left = Some(deadline.saturating_sub(now));
            }
            if blocking && signal_pending(t) {
                // A signal already pending when the call would park interrupts
                // it, as the channel path's park does; libc runs the handler
                // (and SA_RESTART).
                s.release_token();
                return finish(s, -1, Errno::EINTR as u32);
            }
            if left.is_some_and(|left| left <= 0) {
                // The timeout passed and this last look found nothing.
                s.release_token();
                return finish(s, -1, errno);
            }
            if blocking {
                s.timeout = left;
                return transfer_sleep(s, wait.channel);
            }
        }
    }
    if matches!(nr, SYS_FUTEX | SYS_FCNTL | SYS_FLOCK)
        && errno == wasm_posix_shared::wait_completion_wire::PARKED_ERRNO
    {
        // The futex wait or blocking lock request parked in `wait_park`, as
        // on the channel. Claim the park: whatever ends it stores the result
        // here and wakes this thread. A lock request is re-executed by the
        // kernel Worker's settle when lock state changes.
        let generation = ret as u64;
        if t.grouped {
            // Not reached: a group task's futex waits and lock requests
            // that would wait are not eligible. Should one park anyway,
            // withdraw it, as an ineligible wake does, so the channel asks
            // again instead of this replica sleeping in the kernel.
            let token = crate::wait_park::with(|parks| {
                parks.claim_direct(generation);
                parks.withdraw_direct(generation)
            });
            if token > 0 {
                kernel_blocking_retry_release(pid, tid, token);
            }
            s.release_token();
            s.outcome = Outcome::Fallback;
            return;
        }
        if crate::wait_park::with(|parks| parks.claim_direct(generation)) {
            // The kernel Worker's park timer must cover this deadline: its
            // doorbell drain settles the parks and re-arms the timer.
            ring_doorbell();
        }
        s.park = generation;
        // The regions stay registered: a failure here shows again when the
        // park ends (`finish`), and the park must not be abandoned.
        let _ = sync_shared_memory(s);
        // As one just woken: a signal that arrived while the program was
        // computing is pending now, and interrupts the wait before it
        // sleeps, as the channel path's sweep of a new park does.
        return park_woke(s);
    }
    s.release_token();
    finish(s, ret, errno)
}

/// Begin a nanosleep or clock_nanosleep: read the request as the channel's
/// handler does, then sleep here instead of parking (`runtime_core::
/// direct_sleep` says why).
fn start_sleep(s: &mut LockedStep) {
    let (pid, tid) = (s.t.pid.get(), s.t.tid.get());
    if kernel_set_current_tid(pid, tid) < 0 {
        return finish(s, -1, Errno::ESRCH as u32);
    }
    // SAFETY: the kernel lock is held and no other reference into the table
    // is live across these calls.
    let pointer_width = unsafe { &*PROCESS_TABLE.0.get() }.get(pid).map_or(4, |proc| proc.pointer_width);
    let task = syscalls::GuestTask { pid, tid, pointer_width };
    // The channel's host widens these before its kernel sees them.
    let address = |index: usize| {
        let raw = channel_scalar::process_address_argument(s.nr, &s.args, index);
        if pointer_width == 4 { u64::from(raw as u32) } else { raw as u64 }
    };
    let request = if s.nr == SYS_NANOSLEEP {
        syscalls::nanosleep_request(&mut WasmHostIO, task, address(0), address(1))
    } else {
        syscalls::clock_nanosleep_request(
            &mut WasmHostIO, task, s.args[0] as u32, s.args[1] as u32, address(2), address(3),
        )
    };
    unsafe { &mut *PROCESS_TABLE.0.get() }.clear_current_tid_binding();
    match request {
        Ok(request) => {
            // A peer may watch the memory while this thread sleeps, and
            // `finish` publishes only when the sleep ends.
            if sync_shared_memory(s).is_err() {
                return finish(s, -1, Errno::EIO as u32);
            }
            s.sleep = Some(DirectSleep::new(&request));
            sleep_step(s, Some(request.now));
        }
        Err(error) => finish(s, -1, error as u32),
    }
}

/// Sleep, or sleep again after a wakeup or a timeout, until something ends
/// the sleep. `now` is the time if it was just read.
fn sleep_step(s: &mut LockedStep, now: Option<i64>) {
    let t = s.t;
    let (pid, tid) = (t.pid.get(), t.tid.get());
    let Some(sleep) = s.sleep else { return finish(s, -1, Errno::EINVAL as u32) };
    let now = match now.map_or_else(|| crate::wait_park::now_ns(&mut WasmHostIO), Ok) {
        Ok(now) => now,
        Err(error) => return finish(s, -1, error as u32),
    };
    // SAFETY: as in `start_sleep`.
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    // The channel ends a thread of an image exec replaced, or one that no
    // longer exists. Nothing else sends a sleep back there: the channel
    // would start it again at its full length.
    let step = if table.image_request(pid, t.image.get()) == Ok(crate::process_table::ImageRequest::Current) {
        sleep.step(table, pid, tid, now)
    } else {
        SleepStep::Gone
    };
    match step {
        SleepStep::Gone => s.outcome = Outcome::Fallback,
        SleepStep::Done => finish(s, 0, 0),
        SleepStep::Interrupted => {
            let stored = sleep.remainder_at(now).is_none_or(|(address, bytes)| {
                WasmHostIO.proc_write_bytes(pid as i32, address, &bytes) == 0
            });
            finish(s, -1, if stored { Errno::EINTR } else { Errno::EFAULT } as u32);
        }
        SleepStep::Wait { timeout_ns } => {
            if s.cancel_wake && t.cancel_requested.swap(0, Ordering::Relaxed) != 0 {
                return finish(s, -1, Errno::EINTR as u32);
            }
            // The channel would start the sleep again at its full length, as
            // libc does for the request that this completion carries.
            if s.checkpoint && crate::freeze::with(|freeze| freeze.is_armed()) {
                crate::freeze::with(|freeze| freeze.interrupted(pid, tid));
                return finish(s, -1, Errno::EINTR as u32);
            }
            s.timeout = Some(timeout_ns);
            sleep_on_channel(s, WaitChannel::Sleep);
        }
        SleepStep::Stopped { newly } => {
            if newly {
                // The kernel Worker reports the stop to the parent.
                ring_doorbell();
            }
            s.timeout = None;
            sleep_on_channel(s, WaitChannel::Sleep);
        }
    }
}

/// Sleep on this thread's wake word until `channel` is woken.
fn transfer_sleep(s: &mut LockedStep, channel: WaitChannel) {
    if sync_shared_memory(s).is_err() {
        s.release_token();
        return finish(s, -1, Errno::EIO as u32);
    }
    s.slept = true;
    sleep_on_channel(s, channel);
}

/// Drop what an unfinished readiness wait holds in the kernel: an
/// `epoll_wait`'s lease on its instance. An image exec replaced holds none,
/// and its task's id may be the new image's.
fn end_readiness_wait(t: &DirectThread, nr: u32) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    if nr == SYS_EPOLL_PWAIT
        && table.image_request(t.pid.get(), t.image.get()) == Ok(crate::process_table::ImageRequest::Current)
    {
        if let Some(proc) = table.get_mut(t.pid.get()) {
            crate::epoll::finish_wait(proc, t.tid.get());
        }
    }
}

/// Nothing a readiness wait watches is ready: sleep until something changes
/// or its timeout passes.
fn readiness_sleep(s: &mut LockedStep) {
    let t = s.t;
    if t.grouped {
        // A group task never sleeps here (`eligible`); nothing was consumed.
        end_readiness_wait(t, s.nr);
        s.outcome = Outcome::Fallback;
        return;
    }
    // Checked after the attempt, not on waking: a descriptor that is ready
    // answers the call even when a signal is pending, as on the channel.
    if signal_pending(t) || (s.cancel_wake && t.cancel_requested.swap(0, Ordering::Relaxed) != 0) {
        end_readiness_wait(t, s.nr);
        return finish(s, -1, Errno::EINTR as u32);
    }
    if sync_shared_memory(s).is_err() {
        end_readiness_wait(t, s.nr);
        return finish(s, -1, Errno::EIO as u32);
    }
    let timeout_ms = s.args[timeout_arg(s.nr)] as i32;
    if timeout_ms > 0 {
        let now = match crate::wait_park::now_ns(&mut WasmHostIO) {
            Ok(now) => now,
            Err(error) => {
                end_readiness_wait(t, s.nr);
                return finish(s, -1, error as u32);
            }
        };
        let deadline = *s.deadline.get_or_insert(now.saturating_add(i64::from(timeout_ms) * 1_000_000));
        s.timeout = Some(deadline.saturating_sub(now).max(0));
    }
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if let Some(proc) = table.get(t.pid.get()) {
        register_readiness(t, proc, s.nr, &s.args);
    }
    sleep_registered(s);
}

/// A thread asleep in a readiness wait woke. Returns whether to look again
/// here; otherwise the channel takes the call over, with the time it has
/// left. Once the deadline has passed, the last look has no timeout and so
/// answers whatever it finds.
fn readiness_woke(s: &mut LockedStep) -> bool {
    if kernel_get_process_exit_signal(s.t.pid.get()) > 0 {
        // A signal ended the process: the thread reports the exit, as one
        // woken from a transfer does.
        finish(s, -1, Errno::EINTR as u32);
        return false;
    }
    let left = s.deadline.map(|deadline| {
        let now = crate::wait_park::now_ns(&mut WasmHostIO).unwrap_or(deadline);
        deadline.saturating_sub(now).max(0)
    });
    if eligible(s.t, s.nr, &s.args, 0).is_none() {
        // The process stopped, was replaced or acquired a shared file mapping,
        // or a watched descriptor now needs the host.
        end_readiness_wait(s.t, s.nr);
        s.left_ms = left.map(|ns| (ns + 999_999) / 1_000_000);
        s.outcome = Outcome::Fallback;
        return false;
    }
    if left == Some(0) {
        s.args[timeout_arg(s.nr)] = 0;
    }
    true
}

/// Publish this process's stores to its anonymous shared regions and import
/// its peers', as the kernel Worker does at a channel call's boundaries.
///
/// Every in-thread call does this before it releases the kernel lock, whether
/// it returns or sleeps. Whatever the call did that a peer can learn from (a
/// pipe write, a futex wake, a released lock) becomes visible with the lock,
/// so the peer finds the stores made before it. And whatever this call learned
/// from a peer comes with the peer's earlier stores.
///
/// The call has already run, so a failure is reported as the channel reports
/// one: `EIO` for the call.
fn sync_shared_memory(s: &LockedStep) -> Result<(), Errno> {
    if s.t.grouped { Ok(()) } else { super::shared_memory::exchange_in_thread(s.t.pid.get()) }
}

/// Sleep on this thread's wake word until its claimed park is decided.
fn park_sleep(s: &mut LockedStep) {
    let park = WaitChannel::Park(s.park);
    sleep_on_channel(s, park);
}

/// Register this thread on `chan`; the caller sleeps after this step.
fn sleep_on_channel(s: &mut LockedStep, chan: WaitChannel) {
    // SAFETY: the descriptor outlives the registration; the caller
    // unregisters it after the sleep, before the descriptor can be
    // destroyed.
    unsafe { sleepq::register(s.t.pid.get(), s.t.tid.get(), chan, &s.t.wake) };
    sleep_registered(s);
}

/// Sleep after this step: the thread is registered on what it waits for.
fn sleep_registered(s: &mut LockedStep) {
    s.t.sleeps.fetch_add(1, Ordering::Relaxed);
    note_thread_at(s.t.pid.get(), s.t.tid.get(), |_| At::Waiting);
    s.outcome = Outcome::Sleep;
}

/// The CPU clock of a thread whose first call this may be.
fn start_clock(pid: u32, tid: u32) {
    let table = unsafe { &*PROCESS_TABLE.0.get() };
    if table.get(pid).is_some_and(|proc| !proc.cpu.has_clock(tid)) {
        note_thread_at(pid, tid, At::Program);
    }
}

/// A thread claimed a park, or woke asleep on one: take the decided result, or end
/// the wait itself for a signal or a cancellation (EINTR) or when the call
/// is no longer eligible (the channel restarts the wait), or sleep again.
fn park_woke(s: &mut LockedStep) {
    let t = s.t;
    let generation = s.park;
    if let Some((value, _flags, token)) = crate::wait_park::with(|parks| parks.take_direct(generation)) {
        // A finished lock request still pins its descriptor: release it
        // before the call returns, as the channel path does before it
        // publishes the completion.
        if token > 0 {
            kernel_blocking_retry_release(t.pid.get(), t.tid.get(), token);
        }
        s.park = 0;
        return if value < 0 { finish(s, -1, (-value) as u32) } else { finish(s, value as i64, 0) };
    }
    let interrupted = signal_pending(t)
        || (s.cancel_wake && t.cancel_requested.swap(0, Ordering::Relaxed) != 0);
    if interrupted || eligible(t, s.nr, &s.args, 0).is_none() {
        // A parked lock request pins its descriptor until it ends. Ending it
        // here (no result was decided) releases the pin, as a completion
        // does, before the call returns or the channel starts it again.
        let token = crate::wait_park::with(|parks| parks.withdraw_direct(generation));
        if token > 0 {
            kernel_blocking_retry_release(t.pid.get(), t.tid.get(), token);
        }
        s.park = 0;
        if interrupted {
            return finish(s, -1, Errno::EINTR as u32);
        }
        // Nothing observable happened: a futex wait compares again, and a
        // lock request asks again, when the channel restarts it.
        s.outcome = Outcome::Fallback;
        return;
    }
    park_sleep(s);
}

/// The terminal part of a locked step: default signal actions, one caught
/// signal for libc, and work left for the kernel Worker.
fn finish(s: &mut LockedStep, ret: i64, errno: u32) {
    let t = s.t;
    let pid = t.pid.get();
    let (ret, errno) = if sync_shared_memory(s).is_err() { (-1, Errno::EIO as u32) } else { (ret, errno) };
    let errno = if errno == wasm_posix_shared::wait_completion_wire::FINAL_EAGAIN_ERRNO {
        Errno::EAGAIN as u32
    } else {
        errno
    };
    // A default signal action may have ended the process.
    if kernel_get_process_exit_signal(pid) > 0 {
        ring_doorbell();
        s.outcome = Outcome::Exited;
        return;
    }
    // Hand one caught signal to libc, exactly as the record completion
    // export does.
    let sig = t.sig.0.get() as usize;
    unsafe { core::ptr::write_bytes(sig as *mut u8, 0, channel::SIG_DELIVERY_SIZE) };
    if signal_pending(t) || super::checkpoint_requested() {
        if t.grouped {
            // Its channel is idle (`eligible`), so this call holds the
            // caught signal's custody, as an ordinary task's call does.
            super::direct_group_dequeue_signal(pid, t.tid.get(), sig as *mut u8);
        } else {
            kernel_dequeue_signal(
                pid,
                t.tid.get(),
                sig as *mut u8,
                wasm_posix_shared::kernel_scratch_wire::SIGNAL_DELIVERY_BYTES,
            );
        }
        if transfer(s.nr).is_some() && s.deadline.is_some() && header_u32(sig, 0) != 0 {
            // A caught signal ends a call with a socket timeout whatever
            // `SA_RESTART` says: restarted, it would wait its whole timeout
            // again.
            super::kernel_signal_suppress_restart(pid, t.tid.get());
        }
        // The dequeue applies default actions, which can end the process.
        if kernel_get_process_exit_signal(pid) > 0 {
            ring_doorbell();
            s.outcome = Outcome::Exited;
            return;
        }
    }
    // Leave the kernel Worker anything it must settle: wake records for its
    // parked requests, kernel parks one of them concerns, pending exits. With
    // no such park or request, pipe readiness and advisory-lock records have
    // no consumer (direct sleepers were woken when the record was pushed), so
    // drop them instead of waking that Worker for every transfer or lock
    // release. Parks nothing has touched, such as the futex waits of a
    // program's idle threads, are no reason to wake it.
    // A FUTEX_WAKE completes kernel-owned parks: the kernel Worker publishes
    // each completion to its waiter's channel.
    let completions = crate::wait_park::with(|parks| parks.pending_completions()) != 0;
    if completions {
        bump_doorbell(s);
    }
    // What a parked call waits for can change without a record, as when a
    // descriptor is added to an epoll that somebody polls.
    let calls_wait = crate::wait_park::with(|parks| parks.awaits_settle());
    if calls_wait || crate::wakeup::pending() != 0 || crate::process_table::has_pending_exits() {
        let host_waits = calls_wait || HOST_INTEREST.load(Ordering::Relaxed) != 0;
        if !host_waits {
            crate::wakeup::discard_unconsumed_wait_events();
        }
        if host_waits || crate::wakeup::pending() != 0 || crate::process_table::has_pending_exits() {
            bump_doorbell(s);
        }
    }
    s.outcome = Outcome::Done;
    s.ret = ret;
    s.errno = errno;
}

// ---------------------------------------------------------------------------
// The shared kernel stack.
//
// Every lock-held step runs on one stack in kernel memory, so a direct
// thread owns only a small stack for the lock, the sleep and the guest
// copies. The kernel lock serializes the steps; a step never sleeps or
// re-enters (sleeping returns to the caller first). Its size matches the
// kernel Worker's own shadow stack.
// ---------------------------------------------------------------------------

const SHARED_STACK_BYTES: usize = 1024 * 1024;

/// Base of the shared stack, allocated by the first attach (0 before).
/// Written once under the kernel lock; read under it.
static SHARED_STACK_BASE: AtomicUsize = AtomicUsize::new(0);

/// Allocate the shared stack if this is the first attach. The caller holds
/// the kernel lock. A request this large comes from freshly grown linear
/// memory, which is zero and stays non-resident until a step touches it.
fn ensure_shared_stack() -> bool {
    if SHARED_STACK_BASE.load(Ordering::Relaxed) != 0 {
        return true;
    }
    let base = unsafe {
        alloc::alloc::alloc_zeroed(alloc::alloc::Layout::from_size_align_unchecked(SHARED_STACK_BYTES, 16))
    } as usize;
    SHARED_STACK_BASE.store(base, Ordering::Relaxed);
    base != 0
}

// ---------------------------------------------------------------------------
// The engine's own stack.
//
// A direct call runs on what the program left of its Worker's native stack,
// and an overflow of that stack is a trap no Wasm code can catch. Inside the
// kernel lock it would leave kernel state half-changed and stop the machine;
// before the lock it ends only the program, as any overflow does.
//
// So each entry first calls a function whose frame is as large as the kernel's
// need. Engines give a function its whole frame at entry and compare that with
// the stack's limit. The values that make the frame large are in a branch that
// is never taken, so a call costs one compare and no memory is touched.
// ---------------------------------------------------------------------------

/// Whether the kernel needs [`kernel_direct_reserve_64k`]: every engine but
/// JavaScriptCore, until a Worker says otherwise.
static RESERVE_MORE: AtomicU32 = AtomicU32::new(1);

// 4096 i64 values that are live at once take 32 KiB. The loads are atomic so
// that an engine keeps them apart, and the call makes it save them. `never`
// is always 0, which an engine cannot see.
core::arch::global_asm!(
    ".macro kernel_direct_frame_32k",
    "local.get 0",
    "if",
    "local.get 0",
    ".rept 4096",
    "local.get 0",
    "i64.atomic.load 0",
    ".endr",
    "local.get 0",
    "local.get 0",
    "call_indirect (i32) -> ()",
    ".rept 4095",
    "i64.add",
    ".endr",
    "i64.atomic.store 0",
    "end_if",
    ".endm",
    ".globl kernel_direct_reserve_32k",
    ".hidden kernel_direct_reserve_32k",
    ".type kernel_direct_reserve_32k,@function",
    "kernel_direct_reserve_32k:",
    ".functype kernel_direct_reserve_32k (i32) -> ()",
    "kernel_direct_frame_32k",
    "end_function",
    ".globl kernel_direct_reserve_64k",
    ".hidden kernel_direct_reserve_64k",
    ".type kernel_direct_reserve_64k,@function",
    "kernel_direct_reserve_64k:",
    ".functype kernel_direct_reserve_64k (i32) -> ()",
    "kernel_direct_frame_32k",
    "local.get 0",
    "call kernel_direct_reserve_32k",
    "end_function",
    ".globl kernel_direct_reserve_96k",
    ".hidden kernel_direct_reserve_96k",
    ".type kernel_direct_reserve_96k,@function",
    "kernel_direct_reserve_96k:",
    ".functype kernel_direct_reserve_96k (i32) -> ()",
    "kernel_direct_frame_32k",
    "local.get 0",
    "call kernel_direct_reserve_64k",
    "end_function",
);

unsafe extern "C" {
    fn kernel_direct_reserve_32k(never: u32);
    fn kernel_direct_reserve_64k(never: u32);
    fn kernel_direct_reserve_96k(never: u32);
}

/// Trap here, without the kernel lock, unless the engine's stack has room for
/// what follows. `never` must be 0 and not a constant.
#[inline(always)]
pub(super) fn reserve_stack(never: u32) {
    // SAFETY: with 0 they only return, or trap.
    unsafe {
        if RESERVE_MORE.load(Ordering::Relaxed) != 0 {
            kernel_direct_reserve_64k(never);
        } else {
            kernel_direct_reserve_32k(never);
        }
    }
}

/// The host calls this before it attaches a Worker, which takes the boot
/// lock and the kernel lock, and again at a thread's first in-thread call. It
/// asks for 32 KiB more than a call does: calls that follow come from slightly
/// deeper in the program, and a thread that has no room for them had better use
/// the channel from the start. `small` is 1 on JavaScriptCore: its Workers have
/// about 200 KiB for Wasm in all. Elsewhere the kernel needs more than its own
/// calls use, because V8 refuses to compile a JavaScript function, such as the
/// host's clock, with less than 40 KiB left.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_direct_reserve_stack(small: u32) {
    RESERVE_MORE.store(u32::from(small == 0), Ordering::Relaxed);
    let never = u32::from(small > 1);
    // SAFETY: as in `reserve_stack`.
    unsafe {
        if small == 0 {
            kernel_direct_reserve_96k(never);
        } else {
            kernel_direct_reserve_64k(never);
        }
    }
}

/// Set while a step runs on the shared stack. Protected by the kernel lock.
static SHARED_STACK_BUSY: AtomicU32 = AtomicU32::new(0);

// `kernel_direct_on_stack(f, arg, sp)` calls `f(arg)` with `__stack_pointer`
// set to `sp`, then restores it. Rust cannot move its own stack pointer, so
// this one routine is written in WebAssembly text.
core::arch::global_asm!(
    ".globaltype __stack_pointer, i32",
    ".globl kernel_direct_on_stack",
    ".hidden kernel_direct_on_stack",
    ".type kernel_direct_on_stack,@function",
    "kernel_direct_on_stack:",
    ".functype kernel_direct_on_stack (i32, i32, i32) -> ()",
    ".local i32",
    "global.get __stack_pointer",
    "local.set 3",
    "local.get 2",
    "global.set __stack_pointer",
    "local.get 1",
    "local.get 0",
    "call_indirect (i32) -> ()",
    "local.get 3",
    "global.set __stack_pointer",
    "end_function",
);

unsafe extern "C" {
    fn kernel_direct_on_stack(f: extern "C" fn(usize), arg: usize, sp: usize);
}

/// Run `act` with the stack whose top is `top`.
pub(super) fn on_stack<F: FnOnce()>(top: usize, act: F) {
    extern "C" fn entry<F: FnOnce()>(arg: usize) {
        // SAFETY: `arg` is the closure below, which is taken only here.
        if let Some(act) = unsafe { &mut *(arg as *mut Option<F>) }.take() {
            act();
        }
    }
    let mut act = Some(act);
    // SAFETY: the caller owns the stack, and `act` outlives the call.
    unsafe { kernel_direct_on_stack(entry::<F>, &raw mut act as usize, top) };
}

/// Run `act`, such as one locked step, on the shared stack. The caller holds
/// the kernel lock.
pub(super) fn on_shared_stack(act: impl FnOnce()) {
    // A nested entry would overwrite the running step's frames. (The
    // kernel's panic handler is not a trap, so trap explicitly.)
    if SHARED_STACK_BUSY.swap(1, Ordering::Relaxed) != 0 {
        core::arch::wasm32::unreachable();
    }
    let top = SHARED_STACK_BASE.load(Ordering::Relaxed) + SHARED_STACK_BYTES;
    on_stack(top, act);
    SHARED_STACK_BUSY.store(0, Ordering::Relaxed);
}

/// Bytes of the shared stack ever written (it starts zeroed).
fn shared_stack_used() -> usize {
    let base = SHARED_STACK_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    let stack = unsafe { core::slice::from_raw_parts(base as *const u8, SHARED_STACK_BYTES) };
    stack.iter().position(|&b| b != 0).map_or(0, |first| SHARED_STACK_BYTES - first)
}

fn signal_pending(t: &DirectThread) -> bool {
    // `finish` dequeues for a group task too (`direct_group_dequeue_signal`),
    // so membership does not change the answer here.
    super::signal_dequeue_has_work(t.pid.get(), t.tid.get(), false) > 0
}

fn ring_doorbell() {
    DOORBELL.fetch_add(1, Ordering::Release);
    notify_doorbell();
}

/// Ring the doorbell for a finished call, but wake the kernel Worker only
/// after this thread releases the kernel lock: woken while the lock is still
/// held, the Worker's entry finds it busy and waits for the lock word to
/// change, an extra round trip on every direct call that leaves it work
/// (a pipe write that readies a reader parked on the channel).
fn bump_doorbell(s: &mut LockedStep) {
    DOORBELL.fetch_add(1, Ordering::Release);
    s.ring = true;
}

fn notify_doorbell() {
    unsafe {
        core::arch::wasm32::memory_atomic_notify(
            &DOORBELL as *const AtomicU32 as *mut i32,
            u32::MAX,
        );
    }
}
