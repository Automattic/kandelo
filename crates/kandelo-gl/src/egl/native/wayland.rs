//! libwayland-egl's private window hooks, libwayland-client's display
//! hook, and the client calls the swap interval needs, as `extern_weak`
//! imports (Rust GPU slice 5 Task 10, ruling G12); and the two weak EGL
//! hooks libwayland-egl calls, defined here.
//!
//! Ownership: `WlEglFrame` mirrors `struct kandelo_wlegl_frame`
//! (`libc/glue/wayland-native.h`), which has no format or pitch, unlike
//! `kandelo_gbm_frame`; size and offset asserts pin it for wasm32 (review M5),
//! and the link test compiles the same numbers against the header. The
//! hooks belong to libwayland-egl and libwayland-client and do not change;
//! their contracts are `wayland-native.h` and their definitions in
//! `libc/glue/libwayland-egl.c`. Two facts of those definitions shape the
//! driver:
//!
//! - `_kandelo_wlegl_acquire` and `_kandelo_wlegl_prepare` describe the window's
//!   idle back and mark the window active, which refuses
//!   `wl_egl_window_resize` and a later `_kandelo_wlegl_prepare_present`,
//!   until `_kandelo_wlegl_finish(lease, 0)` ends that metadata frame. The
//!   driver always ends it at once.
//! - `_kandelo_wlegl_prepare_present` reserves a front and dispatches the
//!   window's private queue while every front awaits `wl_buffer.release`,
//!   so it can block for as long as the compositor holds them. The driver
//!   calls it without the driver lock (`window::reserve_present`).
//!
//! The frame callbacks of swap interval 1 use the driver's own queue per
//! window: a wrapper of the window's `wl_surface` set to that queue
//! requests `wl_surface.frame`, and the swap after it dispatches that queue
//! until the callback is done, also without the driver lock. The wrapper
//! lives only for the request (Task 11 review M3): libwayland 1.26's
//! `wl_event_queue_release` logs "destroyed while proxies still attached"
//! for every proxy left on a non-default queue, and a fork child, which
//! discards its inherited queue without the inherited display mutex, has
//! no way to detach a wrapper first. Between requests only the callback is
//! on the queue, and the child discards it before the queue.
//!
//! WHY wasm32 only for the imports: a native test binary cannot leave a
//! weak function undefined on Mach-O, and native builds never meet
//! libwayland. There the real device keeps `Native`'s defaults, and the
//! tests use `FakeDevice`. The two exported hooks exist on every target,
//! so the tests call the same functions libwayland-egl does.

use core::ffi::{c_int, c_void};

/// `struct kandelo_wlegl_frame`: one buffer of a Wayland window's GBM ring.
/// `fd` is the window allocation's own DRM file, in whose namespace
/// `handle` names the BO. The driver lists frames with that fd and handle
/// and never imports or closes them (ruling G9).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlEglFrame {
    pub fd: i32,
    pub handle: u32,
    pub width: u32,
    pub height: u32,
    pub owner: *mut c_void,
    pub bo_owner: *mut c_void,
}

impl WlEglFrame {
    pub const EMPTY: WlEglFrame = WlEglFrame {
        fd: -1,
        handle: 0,
        width: 0,
        height: 0,
        owner: core::ptr::null_mut(),
        bo_owner: core::ptr::null_mut(),
    };
}

/// The wasm32 layout of `kandelo_wlegl_frame` (review M5): four 4-byte fields
/// then two pointers. `wlegl_frame_layout_matches_c` in the link test
/// compiles the same numbers against `wayland-native.h`.
#[cfg(target_arch = "wasm32")]
const _: () = {
    assert!(core::mem::size_of::<WlEglFrame>() == 24);
    assert!(core::mem::offset_of!(WlEglFrame, fd) == 0);
    assert!(core::mem::offset_of!(WlEglFrame, handle) == 4);
    assert!(core::mem::offset_of!(WlEglFrame, width) == 8);
    assert!(core::mem::offset_of!(WlEglFrame, height) == 12);
    assert!(core::mem::offset_of!(WlEglFrame, owner) == 16);
    assert!(core::mem::offset_of!(WlEglFrame, bo_owner) == 20);
};

/// `struct kandelo_wlegl_retirement` (`libc/glue/wayland-retirement.h`): the
/// lease being released (`live`) and the window it retired (`retired`).
/// Two pointers, as `GbmRetirement`; it must stay globally reachable until
/// both clear (`native::WlNode`).
pub type WlEglRetirement = super::GbmRetirement;

/// `struct kandelo_wl_surface_retirement`: a `wl_surface` hold being released,
/// with the same two-pointer layout.
pub type WlSurfaceRetirement = super::GbmRetirement;

/// The driver's frame-callback machinery for one window: its own event
/// queue and the window's `wl_surface`, with the `wl_display` they belong
/// to. Each frame request wraps the surface on the queue for the request
/// alone (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlFrames {
    pub display: usize,
    pub queue: usize,
    pub surface: usize,
}

/// `_kandelo_egl_window_retarget`, which `wl_egl_window_resize` calls once it
/// has allocated the new size, from inside its resize operation. Any
/// window's next use then re-reads its idle back (`window`), so it takes
/// the new anchor and size between frames. It never blocks and takes no
/// lock: libwayland-egl holds its window claimed while it runs.
///
/// # Safety
/// Called by libwayland-egl with its `wl_egl_window`, which is not read.
#[unsafe(no_mangle)]
pub extern "C" fn _kandelo_egl_window_retarget(_egl_window: *mut c_void) -> c_int {
    super::note_retarget();
    1
}

/// `_kandelo_egl_request_native_drain`, which libwayland-egl calls when a
/// frame operation leaves deferred work (`finish_frame_operation`),
/// possibly under the driver lock. It only sets a flag; the next entry
/// runs both drain hooks once the lock is released (`gles::call`).
#[unsafe(no_mangle)]
pub extern "C" fn _kandelo_egl_request_native_drain() {
    super::request_drain();
}

#[cfg(target_arch = "wasm32")]
mod hooks {
    use super::WlEglFrame;
    use core::ffi::{c_int, c_void};

    unsafe extern "C" {
        #[linkage = "extern_weak"]
        pub static _kandelo_wl_display_metadata: Option<unsafe extern "C" fn(*const c_void, *mut u64) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wlegl_acquire: Option<
            unsafe extern "C" fn(*const c_void, *const c_void, u64, *mut *mut c_void, *mut WlEglFrame) -> c_int,
        >;
        #[linkage = "extern_weak"]
        pub static _kandelo_wlegl_prepare: Option<unsafe extern "C" fn(*mut c_void, *mut WlEglFrame) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wlegl_prepare_present: Option<unsafe extern "C" fn(*mut c_void, *mut WlEglFrame) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wlegl_finish: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wlegl_release_pending: Option<unsafe extern "C" fn(*mut super::WlEglRetirement) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wl_surface_acquire:
            Option<unsafe extern "C" fn(*const c_void, *mut *const c_void, *mut u64) -> *mut c_void>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wl_surface_release_pending:
            Option<unsafe extern "C" fn(*mut super::WlSurfaceRetirement) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wl_proxy_discard_inherited: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wl_queue_discard_inherited: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wlegl_drain_deferred: Option<unsafe extern "C" fn() -> c_int>;
        #[linkage = "extern_weak"]
        pub static _kandelo_wl_log_drain_deferred: Option<unsafe extern "C" fn() -> c_int>;

        #[linkage = "extern_weak"]
        pub static wl_display_create_queue: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>;
        #[linkage = "extern_weak"]
        pub static wl_proxy_create_wrapper: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>;
        #[linkage = "extern_weak"]
        pub static wl_proxy_wrapper_destroy: Option<unsafe extern "C" fn(*mut c_void)>;
        #[linkage = "extern_weak"]
        pub static wl_proxy_set_queue: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
        #[linkage = "extern_weak"]
        pub static wl_proxy_marshal_flags:
            Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void, u32, u32, ...) -> *mut c_void>;
        #[linkage = "extern_weak"]
        pub static wl_proxy_add_listener:
            Option<unsafe extern "C" fn(*mut c_void, *const Option<Done>, *mut c_void) -> c_int>;
        #[linkage = "extern_weak"]
        pub static wl_display_dispatch_queue: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>;
        #[linkage = "extern_weak"]
        pub static wl_proxy_destroy: Option<unsafe extern "C" fn(*mut c_void)>;
        #[linkage = "extern_weak"]
        pub static wl_event_queue_destroy: Option<unsafe extern "C" fn(*mut c_void)>;
        /// `wl_callback_interface`, the new object of `wl_surface.frame`:
        /// data, so its weak address is null without libwayland-client.
        #[linkage = "extern_weak"]
        pub static wl_callback_interface: *const c_void;
    }

    /// `wl_callback.done`'s handler type.
    pub type Done = unsafe extern "C" fn(*mut c_void, *mut c_void, u32);

    unsafe extern "C" {
        fn __errno_location() -> *mut c_int;
    }

    /// The `errno` a hook left (positive), or `EIO` when it left none.
    pub fn errno() -> i32 {
        // SAFETY: musl's per-thread errno.
        let e = unsafe { *__errno_location() };
        if e > 0 { e } else { 5 }
    }

    /// Clears `errno` before a hook that reports failure only through it.
    pub fn clear_errno() {
        // SAFETY: as `errno`.
        unsafe { *__errno_location() = 0 };
    }
}

/// `WL_SURFACE_FRAME`: `wl_surface.frame`'s request opcode.
#[cfg(target_arch = "wasm32")]
const WL_SURFACE_FRAME: u32 = 3;

/// The listener of every frame callback: its data is the callback's done
/// flag (`frame_request`).
#[cfg(target_arch = "wasm32")]
unsafe extern "C" fn frame_done(data: *mut c_void, _callback: *mut c_void, _time: u32) {
    // SAFETY: `data` is the flag `frame_request` leaked for this callback,
    // freed only after the callback is destroyed.
    unsafe { (*data.cast::<core::sync::atomic::AtomicBool>()).store(true, core::sync::atomic::Ordering::Release) };
}

#[cfg(target_arch = "wasm32")]
static FRAME_LISTENER: [Option<hooks::Done>; 1] = [Some(frame_done)];

/// A requested frame callback: the proxy and its leaked done flag.
#[cfg(target_arch = "wasm32")]
struct Callback {
    proxy: *mut c_void,
    done: *mut core::sync::atomic::AtomicBool,
}

#[cfg(target_arch = "wasm32")]
impl Callback {
    fn into_token(self) -> usize {
        alloc::boxed::Box::into_raw(alloc::boxed::Box::new(self)) as usize
    }

    /// # Safety
    /// `token` came from `into_token` and is taken once.
    unsafe fn from_token(token: usize) -> alloc::boxed::Box<Callback> {
        unsafe { alloc::boxed::Box::from_raw(token as *mut Callback) }
    }

    /// Destroys the proxy, then frees the flag its listener wrote.
    fn destroy(self) {
        if let Some(destroy) = unsafe { hooks::wl_proxy_destroy } {
            // SAFETY: the callback proxy the driver created, destroyed once.
            unsafe { destroy(self.proxy) };
        }
        // SAFETY: the flag was leaked for this callback, whose proxy (and
        // so its listener) is gone.
        drop(unsafe { alloc::boxed::Box::from_raw(self.done) });
    }
}

#[cfg(target_arch = "wasm32")]
impl super::WaylandNative for crate::kgpu::KgpuDevice {
    fn wl_linked(&mut self) -> bool {
        // SAFETY: reading weak imports' addresses.
        unsafe {
            hooks::_kandelo_wl_display_metadata.is_some()
                && hooks::_kandelo_wlegl_acquire.is_some()
                && hooks::_kandelo_wlegl_prepare.is_some()
                && hooks::_kandelo_wlegl_prepare_present.is_some()
                && hooks::_kandelo_wlegl_finish.is_some()
                && hooks::_kandelo_wlegl_release_pending.is_some()
                && hooks::_kandelo_wl_surface_acquire.is_some()
                && hooks::_kandelo_wl_surface_release_pending.is_some()
                && hooks::_kandelo_wl_proxy_discard_inherited.is_some()
                && hooks::_kandelo_wl_queue_discard_inherited.is_some()
                && hooks::_kandelo_wlegl_drain_deferred.is_some()
                && hooks::_kandelo_wl_log_drain_deferred.is_some()
                && hooks::wl_display_create_queue.is_some()
                && hooks::wl_proxy_create_wrapper.is_some()
                && hooks::wl_proxy_wrapper_destroy.is_some()
                && hooks::wl_proxy_set_queue.is_some()
                && hooks::wl_proxy_marshal_flags.is_some()
                && hooks::wl_proxy_add_listener.is_some()
                && hooks::wl_display_dispatch_queue.is_some()
                && hooks::wl_proxy_destroy.is_some()
                && hooks::wl_event_queue_destroy.is_some()
                && !hooks::wl_callback_interface.is_null()
        }
    }

    fn wl_display_metadata(&mut self, native: usize) -> Option<u64> {
        let hook = unsafe { hooks::_kandelo_wl_display_metadata }?;
        let mut identity = 0u64;
        // SAFETY: the hook compares `native` against libwayland-client's
        // live connections before it dereferences anything.
        let found = unsafe { hook(native as *const c_void, &mut identity) };
        (found != 0).then_some(identity)
    }

    fn wlegl_acquire(&mut self, window: usize, display: usize, identity: u64) -> Result<(usize, WlEglFrame), i32> {
        let hook = unsafe { hooks::_kandelo_wlegl_acquire }.ok_or(super::ENOSYS)?;
        let (mut lease, mut frame) = (core::ptr::null_mut(), WlEglFrame::EMPTY);
        hooks::clear_errno();
        // SAFETY: the hook looks `window` up among libwayland-egl's live
        // windows; the outputs are ours.
        let ok = unsafe { hook(window as *const c_void, display as *const c_void, identity, &mut lease, &mut frame) };
        if ok != 0 { Ok((lease as usize, frame)) } else { Err(hooks::errno()) }
    }

    fn wlegl_prepare(&mut self, lease: usize) -> Result<WlEglFrame, i32> {
        let hook = unsafe { hooks::_kandelo_wlegl_prepare }.ok_or(super::ENOSYS)?;
        let mut frame = WlEglFrame::EMPTY;
        hooks::clear_errno();
        // SAFETY: the hook looks the lease up before using it.
        let ok = unsafe { hook(lease as *mut c_void, &mut frame) };
        if ok != 0 { Ok(frame) } else { Err(hooks::errno()) }
    }

    fn wlegl_prepare_present(&mut self, lease: usize) -> Result<WlEglFrame, i32> {
        let hook = unsafe { hooks::_kandelo_wlegl_prepare_present }.ok_or(super::ENOSYS)?;
        let mut frame = WlEglFrame::EMPTY;
        hooks::clear_errno();
        // SAFETY: as `wlegl_prepare`. It may dispatch the window's private
        // queue; the caller holds no driver lock.
        let ok = unsafe { hook(lease as *mut c_void, &mut frame) };
        if ok != 0 { Ok(frame) } else { Err(hooks::errno()) }
    }

    fn wlegl_finish(&mut self, lease: usize, present: bool) -> bool {
        match unsafe { hooks::_kandelo_wlegl_finish } {
            // SAFETY: as `wlegl_prepare`.
            Some(hook) => unsafe { hook(lease as *mut c_void, present as c_int) != 0 },
            None => false,
        }
    }

    fn wlegl_release_pending(&mut self, capsule: *mut WlEglRetirement) -> i32 {
        match unsafe { hooks::_kandelo_wlegl_release_pending } {
            // SAFETY: `capsule` is a leaked node of the process-global
            // list, owned by the calling sweep. Completion is read from
            // the capsule's fields, as the header requires; the result
            // says only whether the hook refused it.
            Some(hook) => unsafe { hook(capsule) },
            None => super::WL_RETIRE_ERROR,
        }
    }

    fn wl_surface_hold(&mut self, window: usize) -> Result<usize, i32> {
        let hook = unsafe { hooks::_kandelo_wl_surface_acquire }.ok_or(super::ENOSYS)?;
        // SAFETY: `window` is a live `wl_egl_window` (the acquire found
        // it), whose `surface` field libwayland-egl set at creation.
        let surface = unsafe { (*(window as *const WlEglWindow)).surface };
        let (mut display, mut identity) = (core::ptr::null(), 0u64);
        hooks::clear_errno();
        // SAFETY: the hook looks `surface` up among the live connections'
        // proxies before it uses it; the outputs are ours.
        let hold = unsafe { hook(surface, &mut display, &mut identity) };
        if hold.is_null() { Err(hooks::errno()) } else { Ok(hold as usize) }
    }

    fn wl_surface_release_pending(&mut self, capsule: *mut WlSurfaceRetirement) -> i32 {
        match unsafe { hooks::_kandelo_wl_surface_release_pending } {
            // SAFETY: as `wlegl_release_pending`.
            Some(hook) => unsafe { hook(capsule) },
            None => super::WL_RETIRE_ERROR,
        }
    }

    fn wl_discard_inherited(&mut self, hold: usize, callback: usize, queue: usize) {
        // SAFETY: the parent's hold, callback token and queue, inherited
        // and taken once by the child's sweep. The hooks discard the proxy
        // and the queue without a request or the inherited display mutex.
        // No surface wrapper is on the queue: each frame request destroys
        // its own (module docs), so the queue's release finds no proxy
        // still attached once the callback is discarded first.
        unsafe {
            if callback != 0 {
                let cb = Callback::from_token(callback);
                hooks::_kandelo_wl_proxy_discard_inherited.unwrap()(hold as *mut c_void, cb.proxy);
                drop(alloc::boxed::Box::from_raw(cb.done));
            }
            if queue != 0 {
                hooks::_kandelo_wl_queue_discard_inherited.unwrap()(hold as *mut c_void, queue as *mut c_void);
            }
        }
    }

    fn wl_drain_deferred(&mut self) -> bool {
        let mut again = false;
        if let Some(hook) = unsafe { hooks::_kandelo_wlegl_drain_deferred } {
            // SAFETY: cold work, called with no driver lock held.
            again = unsafe { hook() } != 0;
        }
        if let Some(hook) = unsafe { hooks::_kandelo_wl_log_drain_deferred } {
            // SAFETY: as above.
            unsafe { hook() };
        }
        again
    }

    fn wl_frames_create(&mut self, display: usize, window: usize) -> Result<WlFrames, i32> {
        if !self.wl_linked() {
            return Err(super::ENOSYS);
        }
        // SAFETY: `window` is a live `wl_egl_window` (the acquire found
        // it), whose `surface` field libwayland-egl set at creation.
        let surface = unsafe { (*(window as *const WlEglWindow)).surface };
        if surface.is_null() {
            return Err(super::EINVAL);
        }
        // SAFETY: the hooks are linked (checked above); `display` is a live
        // `wl_display` (the metadata hook accepted it) and `surface` its
        // proxy.
        unsafe {
            let queue = hooks::wl_display_create_queue.unwrap()(display as *mut c_void);
            if queue.is_null() {
                return Err(super::ENOMEM);
            }
            Ok(WlFrames { display, queue: queue as usize, surface: surface as usize })
        }
    }

    fn wl_frame_request(&mut self, frames: &WlFrames) -> Result<usize, i32> {
        let done = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(core::sync::atomic::AtomicBool::new(false)));
        // SAFETY: `frames` came from `wl_frames_create`, so every hook is
        // linked, and its surface is the live window's proxy. The new
        // callback takes the wrapper's queue; the wrapper goes at once, so
        // between requests nothing but callbacks is on the queue (module
        // docs).
        let proxy = unsafe {
            let wrapper = hooks::wl_proxy_create_wrapper.unwrap()(frames.surface as *mut c_void);
            if wrapper.is_null() {
                drop(alloc::boxed::Box::from_raw(done));
                return Err(super::ENOMEM);
            }
            hooks::wl_proxy_set_queue.unwrap()(wrapper, frames.queue as *mut c_void);
            let proxy = hooks::wl_proxy_marshal_flags.unwrap()(
                wrapper,
                WL_SURFACE_FRAME,
                hooks::wl_callback_interface,
                1,
                0,
                core::ptr::null_mut::<c_void>(),
            );
            hooks::wl_proxy_wrapper_destroy.unwrap()(wrapper);
            proxy
        };
        if proxy.is_null() {
            // SAFETY: never shared.
            drop(unsafe { alloc::boxed::Box::from_raw(done) });
            return Err(super::ENOMEM);
        }
        // SAFETY: a fresh proxy; the listener and its data outlive it.
        if unsafe { hooks::wl_proxy_add_listener.unwrap()(proxy, FRAME_LISTENER.as_ptr(), done.cast()) } != 0 {
            Callback { proxy, done }.destroy();
            return Err(super::EINVAL);
        }
        Ok(Callback { proxy, done }.into_token())
    }

    fn wl_frame_wait(&mut self, frames: &WlFrames, callback: usize) -> Result<(), i32> {
        // SAFETY: a token `wl_frame_request` made, taken once here.
        let cb = unsafe { Callback::from_token(callback) };
        let mut result = Ok(());
        // SAFETY: the flag lives until `destroy`.
        while !unsafe { &*cb.done }.load(core::sync::atomic::Ordering::Acquire) {
            // SAFETY: the driver's own queue, dispatched with no driver lock.
            let dispatched = unsafe {
                hooks::wl_display_dispatch_queue.unwrap()(frames.display as *mut c_void, frames.queue as *mut c_void)
            };
            if dispatched < 0 {
                result = Err(hooks::errno());
                break;
            }
        }
        cb.destroy();
        result
    }

    fn wl_frame_cancel(&mut self, callback: usize) {
        // SAFETY: a token `wl_frame_request` made, taken once here.
        unsafe { Callback::from_token(callback) }.destroy();
    }

    fn wl_frames_destroy(&mut self, frames: WlFrames) {
        // SAFETY: made by `wl_frames_create`; its callbacks are destroyed.
        unsafe {
            hooks::wl_event_queue_destroy.unwrap()(frames.queue as *mut c_void);
        }
    }
}

/// The head of `struct wl_egl_window` (`wayland-egl-backend.h`, version
/// 3), up to the `surface` field the frame callbacks need.
#[cfg(target_arch = "wasm32")]
#[repr(C)]
struct WlEglWindow {
    version: isize,
    width: c_int,
    height: c_int,
    dx: c_int,
    dy: c_int,
    attached_width: c_int,
    attached_height: c_int,
    driver_private: *mut c_void,
    resize_callback: *mut c_void,
    destroy_window_callback: *mut c_void,
    surface: *mut c_void,
}

#[cfg(target_arch = "wasm32")]
const _: () = assert!(core::mem::offset_of!(WlEglWindow, surface) == 40);

/// Native builds link no libwayland: the defaults answer so.
#[cfg(not(target_arch = "wasm32"))]
impl super::WaylandNative for crate::kgpu::KgpuDevice {}
