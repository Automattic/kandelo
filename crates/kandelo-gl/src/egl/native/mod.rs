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
//! reused only once both fields are clear. The parent releases a lease
//! through its capsule (`release_lease`); a fork child's handler only sets
//! a flag, since it may not call into libgbm or allocate, and the child's
//! first EGL or GL entry, under the driver lock and outside the handler,
//! releases every capsule it inherited (`release_inherited`), before the
//! driver answers as uninitialized.

pub mod gbm;

pub use gbm::{GbmFrame, GbmRetirement};

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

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
    /// Held by a window, or by a release that has not cleared both
    /// fields yet.
    used: AtomicBool,
    next: AtomicPtr<Node>,
}

// SAFETY: the capsule is written only under the driver lock (or by
// libgbm under its own guard, through the pointer the driver passes),
// and `used` and `next` are atomics.
unsafe impl Sync for Node {}

/// The list's head and the fork child's flag. Process-global in the
/// library; each test thread has its own, so parallel tests never see
/// another test's windows.
struct Capsules {
    head: AtomicPtr<Node>,
    inherited: AtomicBool,
}

#[cfg(not(test))]
static CAPSULES: Capsules = Capsules { head: AtomicPtr::new(core::ptr::null_mut()), inherited: AtomicBool::new(false) };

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
/// under the driver lock, which serializes every claim.
pub(crate) fn capsule_for(lease: usize) -> *mut GbmRetirement {
    let node = match nodes().find(|n| !n.used.load(Ordering::Acquire)) {
        Some(node) => node,
        None => {
            let node: &'static Node = alloc::boxed::Box::leak(alloc::boxed::Box::new(Node {
                capsule: UnsafeCell::new(GbmRetirement::EMPTY),
                used: AtomicBool::new(false),
                next: AtomicPtr::new(capsules().head.load(Ordering::Acquire)),
            }));
            capsules().head.store(node as *const Node as *mut Node, Ordering::Release);
            node
        }
    };
    node.used.store(true, Ordering::Release);
    // SAFETY: the node is free (both fields clear) and claimed under the
    // driver lock.
    unsafe { *node.capsule.get() = GbmRetirement { live: lease as *mut _, retired: core::ptr::null_mut() } };
    node.capsule.get()
}

/// Releases the lease `capsule` holds. The node is freed for reuse once
/// both fields are clear; otherwise it stays held, and the next release
/// of an inherited or pending capsule retries it.
pub(crate) fn release_lease(dev: &mut impl Native, capsule: *mut GbmRetirement) {
    dev.gbm_window_release_pending(capsule);
    if let Some(node) = nodes().find(|n| n.capsule.get() == capsule) {
        // SAFETY: the node is leaked and the release has returned.
        let c = unsafe { *capsule };
        if c.live.is_null() && c.retired.is_null() {
            node.used.store(false, Ordering::Release);
        }
    }
}

/// The fork child's handler: the leases in the list are the parent's
/// windows, which the child's copy of libgbm still holds. It only sets a
/// flag (no libgbm call, no allocation).
pub(crate) fn note_fork_child() {
    capsules().inherited.store(true, Ordering::Release);
}

/// The fork child's first EGL or GL entry, under the driver lock:
/// releases every inherited capsule. Cheap (one atomic load) otherwise.
pub(crate) fn release_inherited(dev: &mut impl Native) {
    if !capsules().inherited.swap(false, Ordering::AcqRel) {
        return;
    }
    for node in nodes().filter(|n| n.used.load(Ordering::Acquire)) {
        release_lease(dev, node.capsule.get());
    }
}

/// The capsules in use, for tests.
#[cfg(test)]
pub(crate) fn used_capsules_for_test() -> alloc::vec::Vec<(*mut GbmRetirement, GbmRetirement)> {
    nodes()
        .filter(|n| n.used.load(Ordering::Acquire))
        .map(|n| (n.capsule.get(), unsafe { *n.capsule.get() }))
        .collect()
}

/// Every capsule's address, for tests.
#[cfg(test)]
pub(crate) fn capsule_addresses_for_test() -> alloc::vec::Vec<*mut GbmRetirement> {
    nodes().map(|n| n.capsule.get()).collect()
}
