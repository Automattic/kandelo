//! libgbm's private window hooks and its public `gbm_bo` accessors, as `extern_weak` imports (Rust GPU slice
//! 5 ruling G12; the probe of Task 0 showed rustc and wasm-ld lower such a
//! declaration to an undefined weak function symbol, which a program that
//! links no libgbm leaves null).
//!
//! Ownership: the layouts here mirror `libc/glue/gbm_window.h`
//! (`wpk_gbm_frame`, `wpk_gbm_window_retirement`); size and offset
//! asserts pin them for wasm32 (review M5), and the link test compiles
//! the same numbers against the header. The hooks belong to libgbm and do
//! not change; their contracts are `gbm_window.h` and, for the two
//! metadata hooks, their definitions in `libc/glue/libgbm_stub.c`.
//!
//! WHY wasm32 only: a native test binary cannot leave a weak function
//! undefined on Mach-O, and native builds never meet libgbm. There the
//! real device keeps `Native`'s defaults, and the tests use `FakeDevice`.

use core::ffi::c_void;

/// `struct wpk_gbm_frame`: one buffer of a GBM window's ring. `fd` is the
/// GBM device's own file, in whose namespace `handle` names the BO; the
/// driver lists the BO through its alias of that file instead
/// (`_wpk_gbm_device_acquire_fd`, ruling G9) and never closes `handle`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GbmFrame {
    pub fd: i32,
    pub handle: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub pitch: u32,
    pub owner: *mut c_void,
    pub bo_owner: *mut c_void,
}

impl GbmFrame {
    pub const EMPTY: GbmFrame = GbmFrame {
        fd: -1,
        handle: 0,
        width: 0,
        height: 0,
        format: 0,
        pitch: 0,
        owner: core::ptr::null_mut(),
        bo_owner: core::ptr::null_mut(),
    };
}

/// `struct wpk_gbm_window_retirement`: the lease being released (`live`)
/// and the ring it retired (`retired`). It must stay globally reachable
/// until both clear (`native::Capsules`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GbmRetirement {
    pub live: *mut c_void,
    pub retired: *mut c_void,
}

impl GbmRetirement {
    pub const EMPTY: GbmRetirement = GbmRetirement { live: core::ptr::null_mut(), retired: core::ptr::null_mut() };
}

/// The wasm32 layouts of `gbm_window.h` (review M5): `wpk_gbm_frame` is
/// six 4-byte fields then two pointers; the retirement capsule is two
/// pointers. `gbm_frame_layout_matches_c` in the link test compiles the
/// same numbers against the header.
#[cfg(target_arch = "wasm32")]
const _: () = {
    assert!(core::mem::size_of::<GbmFrame>() == 32);
    assert!(core::mem::offset_of!(GbmFrame, fd) == 0);
    assert!(core::mem::offset_of!(GbmFrame, handle) == 4);
    assert!(core::mem::offset_of!(GbmFrame, width) == 8);
    assert!(core::mem::offset_of!(GbmFrame, height) == 12);
    assert!(core::mem::offset_of!(GbmFrame, format) == 16);
    assert!(core::mem::offset_of!(GbmFrame, pitch) == 20);
    assert!(core::mem::offset_of!(GbmFrame, owner) == 24);
    assert!(core::mem::offset_of!(GbmFrame, bo_owner) == 28);
    assert!(core::mem::size_of::<GbmRetirement>() == 8);
    assert!(core::mem::offset_of!(GbmRetirement, live) == 0);
    assert!(core::mem::offset_of!(GbmRetirement, retired) == 4);
};

#[cfg(target_arch = "wasm32")]
mod hooks {
    use super::{GbmFrame, GbmRetirement};
    use core::ffi::{c_int, c_void};

    unsafe extern "C" {
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_device_metadata: Option<unsafe extern "C" fn(*const c_void, *mut c_int, *mut u64) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_device_acquire_fd: Option<unsafe extern "C" fn(*const c_void, u64) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_surface_metadata:
            Option<unsafe extern "C" fn(*const c_void, *mut u32, *mut u32, *mut u32, *mut u32) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_window_acquire:
            Option<unsafe extern "C" fn(*const c_void, *mut *mut c_void, *mut GbmFrame) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_window_prepare: Option<unsafe extern "C" fn(*mut c_void, *mut GbmFrame) -> c_int>;
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_window_finish: Option<unsafe extern "C" fn(*mut c_void, c_int)>;
        #[linkage = "extern_weak"]
        pub static _wpk_gbm_window_release_pending: Option<unsafe extern "C" fn(*mut GbmRetirement)>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_fd: Option<unsafe extern "C" fn(*mut c_void) -> c_int>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_width: Option<unsafe extern "C" fn(*mut c_void) -> u32>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_height: Option<unsafe extern "C" fn(*mut c_void) -> u32>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_format: Option<unsafe extern "C" fn(*mut c_void) -> u32>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_stride: Option<unsafe extern "C" fn(*mut c_void) -> u32>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_offset: Option<unsafe extern "C" fn(*mut c_void, c_int) -> u32>;
        #[linkage = "extern_weak"]
        pub static gbm_bo_get_modifier: Option<unsafe extern "C" fn(*mut c_void) -> u64>;
    }

    unsafe extern "C" {
        fn __errno_location() -> *mut c_int;
    }

    /// The `errno` a hook left (positive).
    pub fn errno() -> i32 {
        // SAFETY: musl's per-thread errno.
        unsafe { *__errno_location() }
    }
}

#[cfg(target_arch = "wasm32")]
impl super::Native for crate::kgpu::KgpuDevice {
    fn gbm_linked(&mut self) -> bool {
        // SAFETY: reading a weak import's address.
        unsafe {
            hooks::_wpk_gbm_device_metadata.is_some()
                && hooks::_wpk_gbm_device_acquire_fd.is_some()
                && hooks::_wpk_gbm_surface_metadata.is_some()
                && hooks::_wpk_gbm_window_acquire.is_some()
                && hooks::_wpk_gbm_window_prepare.is_some()
                && hooks::_wpk_gbm_window_finish.is_some()
                && hooks::_wpk_gbm_window_release_pending.is_some()
        }
    }

    fn gbm_device_metadata(&mut self, native: usize) -> Option<(i32, u64)> {
        let hook = unsafe { hooks::_wpk_gbm_device_metadata }?;
        let (mut fd, mut identity) = (-1, 0u64);
        // SAFETY: the hook compares `native` against libgbm's live devices
        // before it dereferences anything.
        let found = unsafe { hook(native as *const c_void, &mut fd, &mut identity) };
        (found != 0).then_some((fd, identity))
    }

    fn gbm_device_acquire_fd(&mut self, native: usize, identity: u64) -> Result<i32, i32> {
        let hook = unsafe { hooks::_wpk_gbm_device_acquire_fd }.ok_or(super::ENOSYS)?;
        // SAFETY: as `gbm_device_metadata`.
        let fd = unsafe { hook(native as *const c_void, identity) };
        if fd < 0 { Err(hooks::errno()) } else { Ok(fd) }
    }

    fn gbm_surface_metadata(&mut self, window: usize) -> Option<super::SurfaceMetadata> {
        let hook = unsafe { hooks::_wpk_gbm_surface_metadata }?;
        let (mut width, mut height, mut format, mut flags) = (0, 0, 0, 0);
        // SAFETY: the hook looks `window` up among libgbm's live surfaces.
        let found = unsafe { hook(window as *const c_void, &mut width, &mut height, &mut format, &mut flags) };
        (found != 0).then_some(super::SurfaceMetadata { width, height, format, flags })
    }

    fn gbm_bo_export(&mut self, bo: usize) -> Result<super::GbmBo, i32> {
        let bo = bo as *mut c_void;
        // SAFETY: the program passed a live `gbm_bo`, as
        // EGL_NATIVE_PIXMAP_KHR requires on a GBM display; each accessor
        // only reads it.
        unsafe {
            let export = hooks::gbm_bo_get_fd.ok_or(super::ENOSYS)?;
            let mut out = super::GbmBo {
                fd: -1,
                width: hooks::gbm_bo_get_width.ok_or(super::ENOSYS)?(bo),
                height: hooks::gbm_bo_get_height.ok_or(super::ENOSYS)?(bo),
                format: hooks::gbm_bo_get_format.ok_or(super::ENOSYS)?(bo),
                offset: hooks::gbm_bo_get_offset.ok_or(super::ENOSYS)?(bo, 0),
                stride: hooks::gbm_bo_get_stride.ok_or(super::ENOSYS)?(bo),
                modifier: hooks::gbm_bo_get_modifier.ok_or(super::ENOSYS)?(bo),
            };
            out.fd = export(bo);
            if out.fd < 0 { Err(hooks::errno()) } else { Ok(out) }
        }
    }

    fn gbm_window_acquire(&mut self, window: usize) -> Result<(usize, GbmFrame), i32> {
        let hook = unsafe { hooks::_wpk_gbm_window_acquire }.ok_or(super::ENOSYS)?;
        let (mut lease, mut frame) = (core::ptr::null_mut(), GbmFrame::EMPTY);
        // SAFETY: as `gbm_surface_metadata`; the outputs are ours.
        let accepted = unsafe { hook(window as *const c_void, &mut lease, &mut frame) };
        if accepted != 0 { Ok((lease as usize, frame)) } else { Err(hooks::errno()) }
    }

    fn gbm_window_prepare(&mut self, lease: usize) -> Result<GbmFrame, i32> {
        let hook = unsafe { hooks::_wpk_gbm_window_prepare }.ok_or(super::ENOSYS)?;
        let mut frame = GbmFrame::EMPTY;
        // SAFETY: the hook looks the lease up before using it.
        let accepted = unsafe { hook(lease as *mut c_void, &mut frame) };
        if accepted != 0 { Ok(frame) } else { Err(hooks::errno()) }
    }

    fn gbm_window_finish(&mut self, lease: usize, accepted: bool) {
        if let Some(hook) = unsafe { hooks::_wpk_gbm_window_finish } {
            // SAFETY: as `gbm_window_prepare`.
            unsafe { hook(lease as *mut c_void, accepted as core::ffi::c_int) };
        }
    }

    fn gbm_window_release_pending(&mut self, capsule: *mut GbmRetirement) {
        if let Some(hook) = unsafe { hooks::_wpk_gbm_window_release_pending } {
            // SAFETY: `capsule` is a node of the leaked process-global list
            // (`native::capsule_for`), reachable for the process's life.
            unsafe { hook(capsule) };
        }
    }
}

/// Native builds link no libgbm: the defaults answer so.
#[cfg(not(target_arch = "wasm32"))]
impl super::Native for crate::kgpu::KgpuDevice {}
