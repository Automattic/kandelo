//! The native platform hooks the driver reaches windows through (Rust GPU
//! slice 5 ruling G12): libgbm's private window hooks (`gbm`), and
//! libwayland-egl's and libwayland-client's (`wayland`, Task 10), declared
//! `extern_weak`, so a program that links neither library links unchanged.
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
//! a ring it cannot retire yet) stays marked, and the next EGL entry's
//! sweep retries it (Task 9 review M3). GL entries do not retry: a
//! program that keeps a destroyed surface's locked front for long would
//! otherwise pay libgbm's surface mutex on every GL call (Task 10 review
//! M3); its next EGL call (a swap, a make-current) retries. A fork child's handler only sets a
//! flag, since it may not call into libgbm or allocate; the child's first
//! EGL or GL entry marks every capsule it inherited (`adopt_inherited`),
//! and that entry's sweep releases them, before the driver answers as
//! uninitialized.
//!
//! Wayland window leases (`_wpk_wlegl_acquire`) need no capsule:
//! `_wpk_wlegl_release` drops one reference. They are kept in a second
//! leaked list (`WlNode`) and released by the same sweep, outside the
//! lock, since the last release lets libwayland-egl free the window's
//! allocations; a fork child, whose driver state is forgotten, releases
//! each it inherited with `_wpk_wlegl_release_inherited`. Two
//! process-global flags complete the Wayland contract: the retarget epoch
//! (`note_retarget`), which libwayland-egl's resize advances and each
//! window compares at its next use, and the drain request
//! (`request_drain`), which the same sweep serves.

pub mod gbm;
pub mod wayland;

pub use gbm::{GbmFrame, GbmRetirement};
pub use wayland::{WlEglFrame, WlEglRetirement, WlFrames, WlSurfaceRetirement};

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering};

/// `EINVAL`, `EBUSY`, `ENOSYS` and `ENOMEM`, as positive errnos (what the
/// hooks leave in `errno`).
pub const EINVAL: i32 = 22;
pub const EBUSY: i32 = 16;
pub const ENOSYS: i32 = 38;
pub const ENOMEM: i32 = 12;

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

/// A `gbm_bo` as libgbm's public calls describe it, with a new dma-buf fd
/// for it that the caller owns (`gbm_bo_get_fd`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GbmBo {
    pub fd: i32,
    pub width: u32,
    pub height: u32,
    /// Its fourcc.
    pub format: u32,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
}

/// libgbm's private window hooks (`libc/glue/gbm_window.h`, and the
/// definitions of `_wpk_gbm_device_metadata` and
/// `_wpk_gbm_surface_metadata` in `libc/glue/libgbm_stub.c`), with the
/// Wayland hooks as a supertrait. Every default answers as a program that
/// links no libgbm. Errors are positive errnos.
pub trait Native: WaylandNative {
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
    /// `gbm_bo` `bo`, exported. As in Mesa, `bo` must be a live `gbm_bo`:
    /// libgbm keeps no list of them to check against.
    fn gbm_bo_export(&mut self, _bo: usize) -> Result<GbmBo, i32> {
        Err(ENOSYS)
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

/// libwayland-egl's window hooks and libwayland-client's display hook
/// (`libc/glue/wayland-native.h`, defined in `libc/glue/libwayland-egl.c`
/// and libwayland-client), and the client calls of swap interval 1
/// (`wayland`). Every default answers as a program that links no
/// libwayland. Errors are positive errnos.
pub trait WaylandNative {
    /// Whether the program links libwayland-client and libwayland-egl:
    /// every hook and call below is defined.
    fn wl_linked(&mut self) -> bool {
        false
    }
    /// `_wpk_wl_display_metadata`: the connection's identity, if `native`
    /// is a live `wl_display` of this process.
    fn wl_display_metadata(&mut self, _native: usize) -> Option<u64> {
        None
    }
    /// `_wpk_wlegl_acquire`: a lease on the `wl_egl_window` and its idle
    /// back frame. The window is then active until `wlegl_finish(lease,
    /// false)`.
    fn wlegl_acquire(&mut self, _window: usize, _display: usize, _identity: u64) -> Result<(usize, WlEglFrame), i32> {
        Err(ENOSYS)
    }
    /// `_wpk_wlegl_prepare`: the current allocation's idle back. The window
    /// is then active until `wlegl_finish(lease, false)`.
    fn wlegl_prepare(&mut self, _lease: usize) -> Result<WlEglFrame, i32> {
        Err(ENOSYS)
    }
    /// `_wpk_wlegl_prepare_present`: reserves a front, dispatching the
    /// window's private queue until the compositor releases one. Called
    /// without the driver lock.
    fn wlegl_prepare_present(&mut self, _lease: usize) -> Result<WlEglFrame, i32> {
        Err(ENOSYS)
    }
    /// `_wpk_wlegl_finish`: presents the reserved front (attach and
    /// commit), or drops it, and ends the window's active frame.
    fn wlegl_finish(&mut self, _lease: usize, _present: bool) -> bool {
        false
    }
    /// `_wpk_wlegl_release_pending` (`libc/glue/wayland-retirement.h`):
    /// drops the lease in `capsule.live`, clearing it in the same critical
    /// section as the reference it drops, and finishes any continuation
    /// in `retired`; both clear once it is complete. `capsule` is a node
    /// of the process-global list, so a fork child that inherits it in any
    /// state can call this again without dropping the reference twice
    /// (Task 10 review M4). Returns the hook's `enum wpk_wl_retire_result`
    /// (`WL_RETIRE_ERROR` when it is not linked).
    fn wlegl_release_pending(&mut self, _capsule: *mut WlEglRetirement) -> i32 {
        WL_RETIRE_ERROR
    }
    /// `_wpk_wl_surface_acquire`: a hold on the `wl_surface` of the
    /// `wl_egl_window` `window`, which the fork child's discard hooks
    /// need (Task 10 review M5).
    fn wl_surface_hold(&mut self, _window: usize) -> Result<usize, i32> {
        Err(ENOSYS)
    }
    /// `_wpk_wl_surface_release_pending`: drops the hold in `capsule.live`,
    /// as `wlegl_release_pending` drops a lease, and returns its result.
    fn wl_surface_release_pending(&mut self, _capsule: *mut WlSurfaceRetirement) -> i32 {
        WL_RETIRE_ERROR
    }
    /// In a fork child: discards the inherited frame callback `callback`
    /// (a token, or 0) and queue `queue` through
    /// `_wpk_wl_proxy_discard_inherited` and
    /// `_wpk_wl_queue_discard_inherited` with the inherited `hold`, which
    /// touch none of the parent's state.
    fn wl_discard_inherited(&mut self, _hold: usize, _callback: usize, _queue: usize) {}
    /// `_wpk_wlegl_drain_deferred` then `_wpk_wl_log_drain_deferred`, with
    /// no driver lock held. True if libwayland-egl asks for another pass.
    fn wl_drain_deferred(&mut self) -> bool {
        false
    }
    /// The driver's frame-callback queue for the `wl_egl_window` `window`
    /// of `display` (`wl_display_create_queue`), with its `wl_surface`.
    fn wl_frames_create(&mut self, _display: usize, _window: usize) -> Result<WlFrames, i32> {
        Err(ENOSYS)
    }
    /// Requests `wl_surface.frame` through a wrapper of the surface set to
    /// the queue, destroyed at once (`wl_proxy_create_wrapper`,
    /// `wl_proxy_set_queue`, `wl_proxy_marshal_flags`,
    /// `wl_proxy_wrapper_destroy`, `wl_proxy_add_listener`): a callback
    /// token on the queue.
    fn wl_frame_request(&mut self, _frames: &WlFrames) -> Result<usize, i32> {
        Err(ENOSYS)
    }
    /// Dispatches the queue until `callback` is done
    /// (`wl_display_dispatch_queue`), then destroys it. Called without the
    /// driver lock.
    fn wl_frame_wait(&mut self, _frames: &WlFrames, _callback: usize) -> Result<(), i32> {
        Err(ENOSYS)
    }
    /// Destroys a callback without waiting for it (`wl_proxy_destroy`).
    fn wl_frame_cancel(&mut self, _callback: usize) {}
    /// Destroys the queue.
    fn wl_frames_destroy(&mut self, _frames: WlFrames) {}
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
/// A Wayland release failed for good (`WL_RETIRE_ERROR`): the node is
/// never retried or reused (Task 11 review M5).
const FAILED: u8 = 4;

/// `WPK_WL_RETIRE_ERROR` of `enum wpk_wl_retire_result`
/// (`libc/glue/wayland-retirement.h`): the hook found no such hold or
/// lease, or no reference left to drop, and changed nothing, so a retry
/// cannot succeed.
pub(crate) const WL_RETIRE_ERROR: i32 = -1;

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
    /// A sweep left a capsule marked: retried at EGL entries only.
    retry: AtomicBool,
}

#[cfg(not(test))]
static CAPSULES: Capsules = Capsules {
    head: AtomicPtr::new(core::ptr::null_mut()),
    inherited: AtomicBool::new(false),
    pending: AtomicBool::new(false),
    retry: AtomicBool::new(false),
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
            retry: AtomicBool::new(false),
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

/// The deferred native work, with no driver lock held (`gles::call` runs
/// it after each entry): every capsule and Wayland lease marked for
/// release, then libwayland-egl's drain hooks if it asked for them. A
/// capsule is freed once both fields are clear; otherwise it stays marked
/// and the next EGL entry's sweep (`egl`) retries it. Three atomic loads
/// when nothing is pending.
pub(crate) fn release_requested(dev: &mut impl Native, egl: bool) {
    let new = capsules().pending.load(Ordering::Acquire) && capsules().pending.swap(false, Ordering::AcqRel);
    let retry = egl && capsules().retry.load(Ordering::Acquire) && capsules().retry.swap(false, Ordering::AcqRel);
    if new || retry {
        release_marked(dev);
    }
    if take_drain_request() && dev.wl_drain_deferred() {
        // libwayland-egl has work for another live actor: the next entry
        // drains again.
        request_drain();
    }
}

fn release_marked(dev: &mut impl Native) {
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
            capsules().retry.store(true, Ordering::Release);
        }
    }
    for node in wl_nodes() {
        if node.state.compare_exchange(RELEASE, RELEASING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            continue;
        }
        // libwayland-egl clears `live` in the critical section that drops
        // the reference, so a fork at any point here leaves the child a
        // capsule that says whether the reference is gone (review M4).
        // A fork child's inherited callback and queue: discarded with the
        // hold before the hold goes (Task 10 review M5). The parent zeroes
        // both before it destroys them, so this runs only in a child.
        let (callback, queue) = (node.callback.swap(0, Ordering::AcqRel), node.queue.swap(0, Ordering::AcqRel));
        // SAFETY: the node is leaked and this sweep owns it.
        let hold = unsafe { (*node.surface.get()).live } as usize;
        if (callback != 0 || queue != 0) && hold != 0 {
            dev.wl_discard_inherited(hold, callback, queue);
        }
        let surface = node.surface.get();
        let held = dev.wl_surface_release_pending(surface);
        let capsule = node.capsule.get();
        let leased = dev.wlegl_release_pending(capsule);
        // A release the hook refused (no such hold or lease, or no
        // reference left) changed nothing, and no retry can succeed: say
        // so once and stop retrying the node, which is never reused, rather
        // than retry it at every EGL entry with no word (Task 11 review
        // M5). It should not happen; the node and its reference leak.
        if held == WL_RETIRE_ERROR || leased == WL_RETIRE_ERROR {
            crate::diag(format_args!(
                "Wayland window release failed for good (WPK_WL_RETIRE_ERROR from the {}); its reference leaks",
                if leased == WL_RETIRE_ERROR { "wl_egl_window lease" } else { "wl_surface hold" }
            ));
            node.state.store(FAILED, Ordering::Release);
            continue;
        }
        // SAFETY: as above.
        let (c, h) = unsafe { (*capsule, *surface) };
        if c.live.is_null() && c.retired.is_null() && h.live.is_null() && h.retired.is_null() {
            node.state.store(FREE, Ordering::Release);
        } else {
            node.state.store(RELEASE, Ordering::Release);
            capsules().retry.store(true, Ordering::Release);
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
    for node in wl_nodes() {
        if matches!(node.state.load(Ordering::Acquire), HELD | RELEASE | RELEASING) {
            node.state.store(RELEASE, Ordering::Release);
            capsules().pending.store(true, Ordering::Release);
        }
    }
}

/// One Wayland lease of the process-global list, in a retirement capsule
/// (`struct wpk_wlegl_retirement`), in the same states as a GBM capsule.
/// Nodes are leaked, never freed, so a capsule stays reachable.
struct WlNode {
    capsule: UnsafeCell<WlEglRetirement>,
    /// The window's `wl_surface` hold, in its own capsule.
    surface: UnsafeCell<WlSurfaceRetirement>,
    /// The frame callback token and queue while the window lives (0 once
    /// the parent destroyed them). Nonzero at a sweep only in a fork
    /// child, which discards them before it drops the hold.
    callback: AtomicUsize,
    queue: AtomicUsize,
    /// As `Node::state`, or `FAILED`.
    state: AtomicU8,
    next: AtomicPtr<WlNode>,
}

// SAFETY: a node's capsule is written only by the actor that moved its
// state to HELD or RELEASING, as for `Node`.
unsafe impl Sync for WlNode {}

/// The Wayland lease list, the retarget epoch and the drain request.
/// Process-global in the library; per test thread in the tests.
struct WlGlobals {
    head: AtomicPtr<WlNode>,
    retargets: AtomicU32,
    drain: AtomicBool,
}

#[cfg(not(test))]
static WL: WlGlobals =
    WlGlobals { head: AtomicPtr::new(core::ptr::null_mut()), retargets: AtomicU32::new(0), drain: AtomicBool::new(false) };

#[cfg(not(test))]
fn wl() -> &'static WlGlobals {
    &WL
}

#[cfg(test)]
fn wl() -> &'static WlGlobals {
    std::thread_local! {
        static G: &'static WlGlobals = alloc::boxed::Box::leak(alloc::boxed::Box::new(WlGlobals {
            head: AtomicPtr::new(core::ptr::null_mut()),
            retargets: AtomicU32::new(0),
            drain: AtomicBool::new(false),
        }));
    }
    G.with(|g| *g)
}

fn wl_nodes() -> impl Iterator<Item = &'static WlNode> {
    let mut at = wl().head.load(Ordering::Acquire);
    core::iter::from_fn(move || {
        // SAFETY: nodes are leaked, so every pointer in the list stays
        // valid.
        let node = unsafe { at.as_ref()? };
        at = node.next.load(Ordering::Acquire);
        Some(node)
    })
}

/// Records a Wayland window's lease in the process-global list, from a free
/// node or a new leaked one; the node's address identifies it. Runs under
/// the driver lock, which serializes every claim and every push.
pub(crate) fn wl_lease_claim(lease: usize) -> usize {
    let free = wl_nodes().find(|n| n.state.compare_exchange(FREE, HELD, Ordering::AcqRel, Ordering::Acquire).is_ok());
    let node = match free {
        Some(node) => node,
        None => {
            let node: &'static WlNode = alloc::boxed::Box::leak(alloc::boxed::Box::new(WlNode {
                capsule: UnsafeCell::new(WlEglRetirement::EMPTY),
                surface: UnsafeCell::new(WlSurfaceRetirement::EMPTY),
                callback: AtomicUsize::new(0),
                queue: AtomicUsize::new(0),
                state: AtomicU8::new(HELD),
                next: AtomicPtr::new(wl().head.load(Ordering::Acquire)),
            }));
            wl().head.store(node as *const WlNode as *mut WlNode, Ordering::Release);
            node
        }
    };
    // SAFETY: the node was free (both fields clear) and this call moved it
    // to HELD.
    unsafe { *node.capsule.get() = WlEglRetirement { live: lease as *mut _, retired: core::ptr::null_mut() } };
    node as *const WlNode as usize
}

/// Records the window's `wl_surface` hold in `node`. Under the lock.
pub(crate) fn wl_node_set_hold(node: usize, hold: usize) {
    // SAFETY: `node` came from `wl_lease_claim` and is HELD by the caller.
    let node = unsafe { &*(node as *const WlNode) };
    unsafe { *node.surface.get() = WlSurfaceRetirement { live: hold as *mut _, retired: core::ptr::null_mut() } };
}

/// Records the window's frame queue (0 before the parent destroys it).
pub(crate) fn wl_node_set_queue(node: usize, queue: usize) {
    // SAFETY: as `wl_node_set_hold`.
    unsafe { &*(node as *const WlNode) }.queue.store(queue, Ordering::Release);
}

/// Records the window's pending frame callback token (0: none).
pub(crate) fn wl_node_set_callback(node: usize, callback: usize) {
    // SAFETY: as `wl_node_set_hold`.
    unsafe { &*(node as *const WlNode) }.callback.store(callback, Ordering::Release);
}

/// Marks the lease in `node` for release (`_wpk_wlegl_release_pending`)
/// by the next sweep, outside the lock. Calls nothing.
pub(crate) fn wl_lease_request_release(node: usize) {
    // SAFETY: `node` came from `wl_lease_claim`; nodes are leaked.
    let node = unsafe { &*(node as *const WlNode) };
    if node.state.compare_exchange(HELD, RELEASE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        capsules().pending.store(true, Ordering::Release);
    }
}

/// A fork that lands in a sweep right after `_wpk_wlegl_release_pending`
/// returned, for tests: the parent's call completes, but the node keeps
/// the state the child copies (RELEASING), as a fork before the sweep's
/// next store would leave it.
#[cfg(test)]
pub(crate) fn wl_release_then_fork_for_test(dev: &mut impl Native) {
    let node = wl_nodes().find(|n| n.state.compare_exchange(RELEASE, RELEASING, Ordering::AcqRel, Ordering::Acquire).is_ok());
    let node = node.expect("a lease marked for release");
    dev.wlegl_release_pending(node.capsule.get());
    note_fork_child();
}

/// A fork that lands in a sweep after it took a node marked for release
/// (RELEASING) and before it called `_wpk_wlegl_release_pending`, for
/// tests: the child copies the node with its lease still in `live`.
#[cfg(test)]
pub(crate) fn wl_fork_before_release_for_test() {
    let node = wl_nodes().find(|n| n.state.compare_exchange(RELEASE, RELEASING, Ordering::AcqRel, Ordering::Acquire).is_ok());
    assert!(node.is_some(), "a lease marked for release");
    note_fork_child();
}

/// The leases in the list, for tests.
#[cfg(test)]
pub(crate) fn wl_leases_for_test() -> alloc::vec::Vec<usize> {
    // SAFETY: tests read the capsules of their own thread's list.
    wl_nodes().filter(|n| !matches!(n.state.load(Ordering::Acquire), FREE | FAILED)).map(|n| unsafe { (*n.capsule.get()).live as usize }).collect()
}

/// libwayland-egl resized a window (`_wpk_egl_window_retarget`).
pub(crate) fn note_retarget() {
    wl().retargets.fetch_add(1, Ordering::AcqRel);
}

/// How many retargets the process has seen: a window whose last look at
/// its back predates the current count re-reads it.
pub(crate) fn retarget_epoch() -> u32 {
    wl().retargets.load(Ordering::Acquire)
}

/// libwayland-egl asked for its deferred work to be drained
/// (`_wpk_egl_request_native_drain`).
pub(crate) fn request_drain() {
    wl().drain.store(true, Ordering::Release);
}

/// Takes the drain request, if one is pending: one atomic load otherwise.
pub(crate) fn take_drain_request() -> bool {
    wl().drain.load(Ordering::Acquire) && wl().drain.swap(false, Ordering::AcqRel)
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
