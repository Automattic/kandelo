//! The native platform hooks the driver reaches windows through (Rust GPU
//! slice 5 ruling G12): libgbm's private window hooks (`gbm`), declared
//! `extern_weak`, so a program that links no libgbm links unchanged.
//!
//! Ownership: `Native` is a supertrait of `kgpu::Device`, so every path
//! that already holds the device (the EGL calls and the GL calls that
//! reserve a window's frame at its first color use) reaches the hooks
//! through it. Its defaults answer "libgbm is not linked"; the real
//! device implements it over the hooks (`gbm`), and `FakeDevice` over a
//! fake ring, which the EGL tests drive.
//!
//! Window leases are released through retirement capsules
//! (`wpk_gbm_window_retirement`), which `gbm_window.h` requires to stay
//! globally reachable until both of their fields clear: one actor per
//! process may own each, and a fork child adopts its parent's. So every
//! capsule lives in a leaked, lock-free, process-global list (`Capsules`)
//! from the window's creation until its release completes, and a node is
//! reused only once both fields are clear.
//!
//! A release runs without the driver lock (Task 9 review M4): retiring a
//! ring destroys its BOs, and `gbm_bo_destroy` runs the program's
//! user-data callbacks, which may call EGL. So destroying a window only
//! marks its capsule for release (`request_release`, under the lock), and
//! every entry, once it has released the lock, sweeps the marked capsules
//! (`release_requested`). A release that leaves a field set (libgbm keeps
//! a ring it cannot retire yet) stays marked, and the next entry's sweep
//! retries it (Task 9 review M3). A fork child's handler only sets a
//! flag, since it may not call into libgbm or allocate; the child's first
//! EGL or GL entry marks every capsule it inherited (`adopt_inherited`),
//! and that entry's sweep releases them, before the driver answers as
//! uninitialized.

pub mod gbm;

pub use gbm::{GbmFrame, GbmRetirement};

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};

/// `EINVAL`, `EBUSY` and `ENOSYS`, as positive errnos (what the hooks
/// leave in `errno`).
pub const EINVAL: i32 = 22;
pub const EBUSY: i32 = 16;
pub const ENOSYS: i32 = 38;

/// What `_wpk_gbm_surface_metadata` reports of a live `gbm_surface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceMetadata {
    pub width: u32,
    pub height: u32,
    /// The canonical fourcc libgbm made the surface with.
    pub format: u32,
    /// Its `GBM_BO_USE_*` flags.
    pub flags: u32,
}

/// libgbm's private window hooks (`libc/glue/gbm_window.h`, and the
/// definitions of `_wpk_gbm_device_metadata` and
/// `_wpk_gbm_surface_metadata` in `libc/glue/libgbm_stub.c`). Every
/// default answers as a program that links no libgbm. Errors are
/// positive errnos.
pub trait Native {
    /// Whether the program links libgbm: every hook below is defined.
    fn gbm_linked(&mut self) -> bool {
        false
    }
    /// `_wpk_gbm_device_metadata`: the device's own fd and its identity,
    /// if `native` is a live `gbm_device` of this process.
    fn gbm_device_metadata(&mut self, _native: usize) -> Option<(i32, u64)> {
        None
    }
    /// `_wpk_gbm_device_acquire_fd`: a caller-owned close-on-exec alias of
    /// the device's file, sharing its GEM handle namespace, while that
    /// exact device (`native`, `identity`) is live.
    fn gbm_device_acquire_fd(&mut self, _native: usize, _identity: u64) -> Result<i32, i32> {
        Err(ENOSYS)
    }
    /// `_wpk_gbm_surface_metadata`, if `window` is a live `gbm_surface`.
    fn gbm_surface_metadata(&mut self, _window: usize) -> Option<SurfaceMetadata> {
        None
    }
    /// `_wpk_gbm_window_acquire`: the window lease and its idle back frame.
    fn gbm_window_acquire(&mut self, _window: usize) -> Result<(usize, GbmFrame), i32> {
        Err(ENOSYS)
    }
    /// `_wpk_gbm_window_prepare`: reserves a free GPU slot as the frame's
    /// buffer (`EBUSY` when none is free).
    fn gbm_window_prepare(&mut self, _lease: usize) -> Result<GbmFrame, i32> {
        Err(ENOSYS)
    }
    /// `_wpk_gbm_window_finish`: the reserved frame becomes the front
    /// `gbm_surface_lock_front_buffer` returns (`accepted`), or is dropped.
    fn gbm_window_finish(&mut self, _lease: usize, _accepted: bool) {}
    /// `_wpk_gbm_window_release_pending`: releases the lease in
    /// `capsule.live`, clearing it (and `retired` once the ring is gone).
    /// `capsule` is a node of the process-global list.
    fn gbm_window_release_pending(&mut self, _capsule: *mut GbmRetirement) {}
}

/// One capsule of the process-global list. Nodes are leaked, never
/// freed, so a capsule stays reachable for the process's life.
struct Node {
    capsule: UnsafeCell<GbmRetirement>,
    /// `FREE`, `HELD`, `RELEASE` or `RELEASING`.
    state: AtomicU8,
    next: AtomicPtr<Node>,
}

/// Neither field set: the node may take a new lease.
const FREE: u8 = 0;
/// A window holds the lease in `live`.
const HELD: u8 = 1;
/// The window is gone: the next sweep releases the capsule.
const RELEASE: u8 = 2;
/// A sweep is releasing it, with no lock held.
const RELEASING: u8 = 3;

// SAFETY: the capsule is written by the one actor that moved `state` to
// `HELD` or `RELEASING` (or by libgbm under its own guard, through the
// pointer that actor passes), and `state` and `next` are atomics.
unsafe impl Sync for Node {}

/// The list's head, the fork child's flag, and whether any capsule is
/// marked for release. Process-global in the library; each test thread
/// has its own, so parallel tests never see another test's windows.
struct Capsules {
    head: AtomicPtr<Node>,
    inherited: AtomicBool,
    pending: AtomicBool,
}

#[cfg(not(test))]
static CAPSULES: Capsules = Capsules {
    head: AtomicPtr::new(core::ptr::null_mut()),
    inherited: AtomicBool::new(false),
    pending: AtomicBool::new(false),
};

#[cfg(not(test))]
fn capsules() -> &'static Capsules {
    &CAPSULES
}

#[cfg(test)]
fn capsules() -> &'static Capsules {
    std::thread_local! {
        static LIST: &'static Capsules = alloc::boxed::Box::leak(alloc::boxed::Box::new(Capsules {
            head: AtomicPtr::new(core::ptr::null_mut()),
            inherited: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        }));
    }
    LIST.with(|l| *l)
}

fn nodes() -> impl Iterator<Item = &'static Node> {
    let mut at = capsules().head.load(Ordering::Acquire);
    core::iter::from_fn(move || {
        // SAFETY: nodes are leaked, so every pointer in the list stays
        // valid.
        let node = unsafe { at.as_ref()? };
        at = node.next.load(Ordering::Acquire);
        Some(node)
    })
}

/// A capsule holding `lease`, from a free node or a new leaked one. Runs
/// under the driver lock, which serializes every claim and every push.
pub(crate) fn capsule_for(lease: usize) -> *mut GbmRetirement {
    let free = nodes().find(|n| n.state.compare_exchange(FREE, HELD, Ordering::AcqRel, Ordering::Acquire).is_ok());
    let node = match free {
        Some(node) => node,
        None => {
            let node: &'static Node = alloc::boxed::Box::leak(alloc::boxed::Box::new(Node {
                capsule: UnsafeCell::new(GbmRetirement::EMPTY),
                state: AtomicU8::new(HELD),
                next: AtomicPtr::new(capsules().head.load(Ordering::Acquire)),
            }));
            capsules().head.store(node as *const Node as *mut Node, Ordering::Release);
            node
        }
    };
    // SAFETY: the node was free (both fields clear) and this call moved
    // it to HELD.
    unsafe { *node.capsule.get() = GbmRetirement { live: lease as *mut _, retired: core::ptr::null_mut() } };
    node.capsule.get()
}

/// Marks the capsule of a window that is gone for release by the next
/// sweep (`release_requested`). Runs under the driver lock; calls nothing.
pub(crate) fn request_release(capsule: *mut GbmRetirement) {
    if let Some(node) = nodes().find(|n| n.capsule.get() == capsule)
        && node.state.compare_exchange(HELD, RELEASE, Ordering::AcqRel, Ordering::Acquire).is_ok()
    {
        capsules().pending.store(true, Ordering::Release);
    }
}

/// Releases every capsule marked for release, with no driver lock held
/// (`gles::call` runs it after each entry). A node is freed once both
/// fields are clear; otherwise it stays marked and the next sweep retries
/// it. One atomic load when nothing is marked.
pub(crate) fn release_requested(dev: &mut impl Native) {
    if !capsules().pending.load(Ordering::Acquire) || !capsules().pending.swap(false, Ordering::AcqRel) {
        return;
    }
    for node in nodes() {
        // Another thread's sweep may hold a node; each node is released
        // by one actor at a time.
        if node.state.compare_exchange(RELEASE, RELEASING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            continue;
        }
        let capsule = node.capsule.get();
        dev.gbm_window_release_pending(capsule);
        // SAFETY: the node is leaked and this sweep owns it.
        let c = unsafe { *capsule };
        if c.live.is_null() && c.retired.is_null() {
            node.state.store(FREE, Ordering::Release);
        } else {
            node.state.store(RELEASE, Ordering::Release);
            capsules().pending.store(true, Ordering::Release);
        }
    }
}

/// The fork child's handler: the leases in the list are the parent's
/// windows, which the child's copy of libgbm still holds. It only sets a
/// flag (no libgbm call, no allocation).
pub(crate) fn note_fork_child() {
    capsules().inherited.store(true, Ordering::Release);
}

/// The fork child's first EGL or GL entry, under the driver lock: marks
/// every inherited capsule for release by that entry's sweep. A capsule
/// the parent's sweep held at the fork is marked too. Cheap (one atomic
/// load) otherwise.
pub(crate) fn adopt_inherited() {
    if !capsules().inherited.swap(false, Ordering::AcqRel) {
        return;
    }
    for node in nodes() {
        if matches!(node.state.load(Ordering::Acquire), HELD | RELEASING) {
            node.state.store(RELEASE, Ordering::Release);
        }
        if node.state.load(Ordering::Acquire) == RELEASE {
            capsules().pending.store(true, Ordering::Release);
        }
    }
}

/// The capsules in use, for tests.
#[cfg(test)]
pub(crate) fn used_capsules_for_test() -> alloc::vec::Vec<(*mut GbmRetirement, GbmRetirement)> {
    nodes()
        .filter(|n| n.state.load(Ordering::Acquire) != FREE)
        .map(|n| (n.capsule.get(), unsafe { *n.capsule.get() }))
        .collect()
}

/// Every capsule's address, for tests.
#[cfg(test)]
pub(crate) fn capsule_addresses_for_test() -> alloc::vec::Vec<*mut GbmRetirement> {
    nodes().map(|n| n.capsule.get()).collect()
}
