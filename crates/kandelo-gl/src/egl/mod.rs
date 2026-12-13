//! The EGL 1.5 model: the surfaceless display and one display per live
//! GBM device or Wayland connection (`display`), their configs, pbuffer and
//! GBM and Wayland window surfaces (`surface`, `window`), and OpenGL ES 2.0
//! contexts.
//!
//! Ownership: every EGL object lives in one process-wide `Driver`, behind
//! the global driver lock (`thread::DriverLock`). The calling thread's error,
//! bound API and current context are per-thread state (`thread`). Each
//! exported `egl*` function (`entry`) is a thin wrapper that converts C
//! pointers, takes the lock and calls the safe `Driver` method of the same
//! name over the real `KgpuDevice`; the native tests drive those same
//! methods over `FakeDevice`.
//!
//! Handles are opaque nonzero integers cast to pointers, never addresses:
//! the surfaceless display is 1 and native displays follow it, and configs, contexts and surfaces carry a kind tag in
//! their low two bits over a per-kind counter that is never reused, so a
//! stale or mistyped handle is refused instead of naming another object.
//!
//! The model makes no kgpu call except where the GPU must act: the
//! `eglInitialize` probe (create and destroy one context), `eglCreateContext`
//! and the destruction of a context, submissions when a context is
//! flushed (released by `eglMakeCurrent`, `eglSwapBuffers`, `eglWaitClient`,
//! surface destruction, `eglCreateSync`), and sync objects' status polls,
//! fence exports and waits (`sync`). Only `eglClientWaitSync` and
//! `eglWaitSync` on a `sync_file` wait, with the driver lock released.
//! Other queries never reach the device.
//!
//! Skeleton limits (docs/plans/2026-11-28-rust-gpu-slice2-plan.md): no
//! share contexts; a pbuffer's storage lives in the kgpu context it was
//! first made current with (a window may be current with any context);
//! draw and read surfaces must be the same.

pub mod config;
pub mod context;
pub mod display;
mod entry;
pub mod image;
pub mod native;
pub mod window;
pub mod surface;
pub mod sync;
pub mod thread;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod window_tests;
#[cfg(test)]
mod wayland_tests;
#[cfg(test)]
mod wlroots_tests;

use crate::gles;
use crate::kgpu::Device;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

pub use context::Context;
pub use entry::{Proc, eglGetError, get_proc_address, with_driver};
pub(crate) use entry::with_driver_locked;
#[cfg(test)]
pub(crate) use entry::exported_names;
#[cfg(test)]
pub(crate) use entry::fork_child_reset_for_test;
pub use surface::Surface;
pub use thread::{ContextRef, DisplayRef, current};

/// `EGLint` (`khronos_int32_t`).
pub type EGLint = i32;
/// `EGLenum` (`unsigned int`).
pub type EGLenum = u32;
/// `EGLBoolean` (`unsigned int`).
pub type EGLBoolean = u32;
/// `EGLAttrib` (`intptr_t`).
pub type EGLAttrib = isize;

/// An EGL call's outcome before it is reported: `Err` is the EGL error
/// code the calling thread's `eglGetError` will return.
pub type Result<T> = core::result::Result<T, EGLint>;

macro_rules! egl_tokens {
    ($($name:ident = $value:expr;)*) => {
        // The Khronos spellings, including EGL_VG_COLORSPACE_sRGB.
        $(#[allow(non_upper_case_globals)] pub const $name: EGLint = $value;)*
        /// Every token above with its value, checked against the Khronos
        /// headers in `libc/musl-overlay/include/EGL` by the tests.
        #[cfg(test)]
        pub(crate) const HEADER_TOKENS: &[(&str, EGLint)] = &[$((stringify!($name), $value)),*];
    };
}

egl_tokens! {
    EGL_FALSE = 0;
    EGL_TRUE = 1;
    EGL_DONT_CARE = -1;
    EGL_UNKNOWN = -1;
    EGL_DISPLAY_SCALING = 10000;

    EGL_SUCCESS = 0x3000;
    EGL_NOT_INITIALIZED = 0x3001;
    EGL_BAD_ACCESS = 0x3002;
    EGL_BAD_ALLOC = 0x3003;
    EGL_BAD_ATTRIBUTE = 0x3004;
    EGL_BAD_CONFIG = 0x3005;
    EGL_BAD_CONTEXT = 0x3006;
    EGL_BAD_CURRENT_SURFACE = 0x3007;
    EGL_BAD_DISPLAY = 0x3008;
    EGL_BAD_MATCH = 0x3009;
    EGL_BAD_NATIVE_PIXMAP = 0x300A;
    EGL_BAD_NATIVE_WINDOW = 0x300B;
    EGL_BAD_PARAMETER = 0x300C;
    EGL_BAD_SURFACE = 0x300D;
    EGL_CONTEXT_LOST = 0x300E;

    EGL_BUFFER_SIZE = 0x3020;
    EGL_ALPHA_SIZE = 0x3021;
    EGL_BLUE_SIZE = 0x3022;
    EGL_GREEN_SIZE = 0x3023;
    EGL_RED_SIZE = 0x3024;
    EGL_DEPTH_SIZE = 0x3025;
    EGL_STENCIL_SIZE = 0x3026;
    EGL_CONFIG_CAVEAT = 0x3027;
    EGL_CONFIG_ID = 0x3028;
    EGL_LEVEL = 0x3029;
    EGL_MAX_PBUFFER_HEIGHT = 0x302A;
    EGL_MAX_PBUFFER_PIXELS = 0x302B;
    EGL_MAX_PBUFFER_WIDTH = 0x302C;
    EGL_NATIVE_RENDERABLE = 0x302D;
    EGL_NATIVE_VISUAL_ID = 0x302E;
    EGL_NATIVE_VISUAL_TYPE = 0x302F;
    EGL_SAMPLES = 0x3031;
    EGL_SAMPLE_BUFFERS = 0x3032;
    EGL_SURFACE_TYPE = 0x3033;
    EGL_TRANSPARENT_TYPE = 0x3034;
    EGL_TRANSPARENT_BLUE_VALUE = 0x3035;
    EGL_TRANSPARENT_GREEN_VALUE = 0x3036;
    EGL_TRANSPARENT_RED_VALUE = 0x3037;
    EGL_NONE = 0x3038;
    EGL_BIND_TO_TEXTURE_RGB = 0x3039;
    EGL_BIND_TO_TEXTURE_RGBA = 0x303A;
    EGL_MIN_SWAP_INTERVAL = 0x303B;
    EGL_MAX_SWAP_INTERVAL = 0x303C;
    EGL_LUMINANCE_SIZE = 0x303D;
    EGL_ALPHA_MASK_SIZE = 0x303E;
    EGL_COLOR_BUFFER_TYPE = 0x303F;
    EGL_RENDERABLE_TYPE = 0x3040;
    EGL_MATCH_NATIVE_PIXMAP = 0x3041;
    EGL_CONFORMANT = 0x3042;

    EGL_SLOW_CONFIG = 0x3050;
    EGL_NON_CONFORMANT_CONFIG = 0x3051;
    EGL_TRANSPARENT_RGB = 0x3052;
    EGL_RGB_BUFFER = 0x308E;
    EGL_LUMINANCE_BUFFER = 0x308F;

    EGL_PBUFFER_BIT = 0x0001;
    EGL_PIXMAP_BIT = 0x0002;
    EGL_WINDOW_BIT = 0x0004;
    EGL_VG_COLORSPACE_LINEAR_BIT = 0x0020;
    EGL_VG_ALPHA_FORMAT_PRE_BIT = 0x0040;
    EGL_MULTISAMPLE_RESOLVE_BOX_BIT = 0x0200;
    EGL_SWAP_BEHAVIOR_PRESERVED_BIT = 0x0400;

    EGL_OPENGL_ES_BIT = 0x0001;
    EGL_OPENVG_BIT = 0x0002;
    EGL_OPENGL_ES2_BIT = 0x0004;
    EGL_OPENGL_BIT = 0x0008;
    EGL_OPENGL_ES3_BIT = 0x0040;

    EGL_VENDOR = 0x3053;
    EGL_VERSION = 0x3054;
    EGL_EXTENSIONS = 0x3055;
    EGL_CLIENT_APIS = 0x308D;

    EGL_HEIGHT = 0x3056;
    EGL_WIDTH = 0x3057;
    EGL_LARGEST_PBUFFER = 0x3058;
    EGL_DRAW = 0x3059;
    EGL_READ = 0x305A;
    EGL_NO_TEXTURE = 0x305C;
    EGL_TEXTURE_RGB = 0x305D;
    EGL_TEXTURE_RGBA = 0x305E;
    EGL_TEXTURE_2D = 0x305F;
    EGL_TEXTURE_FORMAT = 0x3080;
    EGL_TEXTURE_TARGET = 0x3081;
    EGL_MIPMAP_TEXTURE = 0x3082;
    EGL_MIPMAP_LEVEL = 0x3083;
    EGL_BACK_BUFFER = 0x3084;
    EGL_SINGLE_BUFFER = 0x3085;
    EGL_RENDER_BUFFER = 0x3086;
    EGL_VG_COLORSPACE = 0x3087;
    EGL_VG_ALPHA_FORMAT = 0x3088;
    EGL_VG_COLORSPACE_sRGB = 0x3089;
    EGL_VG_COLORSPACE_LINEAR = 0x308A;
    EGL_VG_ALPHA_FORMAT_NONPRE = 0x308B;
    EGL_VG_ALPHA_FORMAT_PRE = 0x308C;
    EGL_HORIZONTAL_RESOLUTION = 0x3090;
    EGL_VERTICAL_RESOLUTION = 0x3091;
    EGL_PIXEL_ASPECT_RATIO = 0x3092;
    EGL_SWAP_BEHAVIOR = 0x3093;
    EGL_BUFFER_PRESERVED = 0x3094;
    EGL_BUFFER_DESTROYED = 0x3095;
    EGL_MULTISAMPLE_RESOLVE = 0x3099;
    EGL_MULTISAMPLE_RESOLVE_DEFAULT = 0x309A;
    EGL_MULTISAMPLE_RESOLVE_BOX = 0x309B;
    EGL_GL_COLORSPACE = 0x309D;
    EGL_GL_COLORSPACE_SRGB = 0x3089;
    EGL_GL_COLORSPACE_LINEAR = 0x308A;

    EGL_CONTEXT_CLIENT_TYPE = 0x3097;
    EGL_CONTEXT_CLIENT_VERSION = 0x3098;
    EGL_CONTEXT_MAJOR_VERSION = 0x3098;
    EGL_CONTEXT_MINOR_VERSION = 0x30FB;
    EGL_CONTEXT_OPENGL_PROFILE_MASK = 0x30FD;
    // EGL_KHR_create_context's flag word and its bits.
    EGL_CONTEXT_FLAGS_KHR = 0x30FC;
    EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR = 0x1;
    EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR = 0x2;
    EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR = 0x4;
    EGL_CONTEXT_OPENGL_DEBUG = 0x31B0;
    EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE = 0x31B1;
    EGL_CONTEXT_OPENGL_ROBUST_ACCESS = 0x31B2;
    EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY = 0x31BD;
    EGL_NO_RESET_NOTIFICATION = 0x31BE;
    EGL_LOSE_CONTEXT_ON_RESET = 0x31BF;
    // EGL_EXT_create_context_robustness's names for an OpenGL ES context;
    // the strategy values are the EGL 1.5 ones above.
    EGL_CONTEXT_OPENGL_ROBUST_ACCESS_EXT = 0x30BF;
    EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT = 0x3138;

    EGL_OPENGL_ES_API = 0x30A0;
    EGL_OPENVG_API = 0x30A1;
    EGL_OPENGL_API = 0x30A2;

    EGL_CORE_NATIVE_ENGINE = 0x305B;
    EGL_OPENVG_IMAGE = 0x3096;

    EGL_PLATFORM_SURFACELESS_MESA = 0x31DD;

    // Sync objects (EGL 1.5 §3.8, EGL_KHR_fence_sync, EGL_KHR_wait_sync,
    // EGL_ANDROID_native_fence_sync).
    EGL_SYNC_PRIOR_COMMANDS_COMPLETE = 0x30F0;
    EGL_SYNC_STATUS = 0x30F1;
    EGL_SIGNALED = 0x30F2;
    EGL_UNSIGNALED = 0x30F3;
    EGL_TIMEOUT_EXPIRED = 0x30F5;
    EGL_CONDITION_SATISFIED = 0x30F6;
    EGL_SYNC_TYPE = 0x30F7;
    EGL_SYNC_CONDITION = 0x30F8;
    EGL_SYNC_FENCE = 0x30F9;
    EGL_SYNC_REUSABLE_KHR = 0x30FA;
    EGL_SYNC_CL_EVENT = 0x30FE;
    EGL_SYNC_FLUSH_COMMANDS_BIT = 0x0001;
    EGL_SYNC_NATIVE_FENCE_ANDROID = 0x3144;
    EGL_SYNC_NATIVE_FENCE_FD_ANDROID = 0x3145;
    EGL_SYNC_NATIVE_FENCE_SIGNALED_ANDROID = 0x3146;
    EGL_NO_NATIVE_FENCE_FD_ANDROID = -1;
}

/// `EGL_DEFAULT_DISPLAY`, `EGL_NO_DISPLAY`, `EGL_NO_CONTEXT`,
/// `EGL_NO_SURFACE` and `EGL_NO_CONFIG_KHR` are all the null handle.
pub const NO_HANDLE: usize = 0;
/// The surfaceless display's handle.
pub const DISPLAY: usize = 1;
/// The first native display's handle: GBM and Wayland displays are
/// `GBM_DISPLAY_BASE + index`, one per live native display, never reused.
pub const GBM_DISPLAY_BASE: usize = 2;

/// `EGL_PLATFORM_GBM_KHR` (= `EGL_PLATFORM_GBM_MESA`).
#[allow(non_upper_case_globals)]
pub const EGL_PLATFORM_GBM_KHR: EGLint = 0x31D7;
/// `EGL_PLATFORM_WAYLAND_KHR` (= `EGL_PLATFORM_WAYLAND_EXT`).
#[allow(non_upper_case_globals)]
pub const EGL_PLATFORM_WAYLAND_KHR: EGLint = 0x31D8;

/// Which native platform a display belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeKind {
    Gbm,
    Wayland,
}

/// A native display: a GBM display (EGL_KHR_platform_gbm, slice 5 Task 9)
/// per live `gbm_device`, or a Wayland display (EGL_KHR_platform_wayland,
/// Task 10) per live `wl_display`, each by its identity, with its own
/// initialized state. A GBM display holds the driver's alias of the
/// device's DRM file (`_wpk_gbm_device_acquire_fd`), through which its
/// window frames are listed (ruling G9); a Wayland display needs none,
/// since libwayland-egl's frames are listed with their own file.
pub(crate) struct NativeDisplay {
    pub(crate) kind: NativeKind,
    pub(crate) native: usize,
    pub(crate) identity: u64,
    /// The GBM device's own fd, as `_wpk_gbm_device_metadata` reported it:
    /// a window's frames must come from that file. -1 on Wayland.
    pub(crate) device_fd: i32,
    pub(crate) alias: Option<i32>,
    pub(crate) initialized: bool,
}

/// Syncs take tag 0: their counter starts at 1, so no sync is the null
/// handle.
const TAG_SYNC: usize = 0;
const TAG_CONFIG: usize = 1;
const TAG_CONTEXT: usize = 2;
const TAG_SURFACE: usize = 3;

/// The handle of config `id`.
pub const fn config_handle(id: EGLint) -> usize {
    ((id as usize) << 2) | TAG_CONFIG
}

/// The next handle of a kind, or `EGL_BAD_ALLOC` once its counter is spent.
/// Counters never wrap, so a handle is never reused for another object.
fn next_handle(counter: &mut usize, tag: usize) -> Result<usize> {
    let n = *counter;
    if n > usize::MAX >> 2 {
        return Err(EGL_BAD_ALLOC);
    }
    *counter = n + 1;
    Ok((n << 2) | tag)
}

/// The process's EGL state: the display, and every context and surface
/// created on it. All of it is behind the global driver lock.
pub struct Driver {
    /// `eglInitialize` succeeded on the surfaceless display and no
    /// `eglTerminate` followed.
    initialized: bool,
    /// The renderer meets OpenGL ES 3.0's limits, as the last display
    /// probe found (`display::probe`): only then do configs offer ES 3.0
    /// and `eglCreateContext` make one.
    pub(crate) es3: bool,
    /// The GBM and Wayland displays (`GBM_DISPLAY_BASE + index`).
    pub(crate) native_displays: Vec<NativeDisplay>,
    /// Tags the per-thread current-context records that belong to this
    /// state. A fresh `eglInitialize` and a fork reset take a new epoch, so
    /// a thread's record from before either names nothing.
    epoch: u32,
    next_context: usize,
    next_surface: usize,
    next_sync: usize,
    contexts: BTreeMap<usize, Context>,
    surfaces: BTreeMap<usize, Surface>,
    /// EGL sync objects (`sync`).
    syncs: BTreeMap<usize, sync::Sync>,
    /// EGLImages (`image`), by handle: they take sync handles' tag and
    /// counter, so no handle names both.
    images: BTreeMap<usize, image::Image>,
    /// EGLImages of GL objects (`image::GlImage`), by handle from the same
    /// counter, so no handle names both kinds.
    pub(crate) gl_images: BTreeMap<usize, image::GlImage>,
    /// The driver's own DRM file and its GEM handle references (ruling
    /// G9, review I4).
    pub(crate) drm: crate::drm::Handles,
    /// Destroyed contexts' command buffers whose submissions have not all
    /// retired, each with its kgpu context still undestroyed (Ruling S13,
    /// `gles::cmdbuf`). `poll_retiring` frees each, then destroys its
    /// kgpu context, once its work retires.
    retiring: Vec<gles::CommandBuffer>,
    /// Counts drops of driver states, so the fork tests can prove the
    /// child handler frees nothing.
    #[cfg(test)]
    _drop_probe: DropProbe,
}

/// A test-only member whose drop is counted per thread.
#[cfg(test)]
struct DropProbe;

#[cfg(test)]
std::thread_local! {
    static DRIVER_DROPS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        DRIVER_DROPS.with(|d| d.set(d.get() + 1));
    }
}

/// How many driver states this thread has dropped.
#[cfg(test)]
pub(crate) fn driver_drops_for_test() -> usize {
    DRIVER_DROPS.with(|d| d.get())
}

impl Default for Driver {
    fn default() -> Self {
        Self::new()
    }
}

impl Driver {
    pub const fn new() -> Self {
        Self {
            initialized: false,
            es3: false,
            native_displays: Vec::new(),
            epoch: 0,
            next_context: 1,
            next_surface: 1,
            next_sync: 1,
            contexts: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            syncs: BTreeMap::new(),
            images: BTreeMap::new(),
            gl_images: BTreeMap::new(),
            drm: crate::drm::Handles::new(),
            retiring: Vec::new(),
            #[cfg(test)]
            _drop_probe: DropProbe,
        }
    }

    /// The live context `r` names, if it still exists in this state. The GL
    /// entry points reach their context's state through this.
    pub fn context_mut(&mut self, r: ContextRef) -> Option<&mut Context> {
        if r.epoch != self.epoch {
            return None;
        }
        self.contexts.get_mut(&r.handle)
    }

    #[cfg(test)]
    pub(crate) fn initialized_for_test(&self) -> bool {
        self.initialized
    }

    /// The surface `handle` names, including one marked for deletion that
    /// is still current.
    pub fn surface(&self, handle: usize) -> Option<&Surface> {
        self.surfaces.get(&handle)
    }

    /// Polls each retiring command buffer once, without waiting (it never
    /// parks, so it runs under the driver lock): one whose work retired, or
    /// whose poll answered `-EIO`, is freed and then its kgpu context is
    /// destroyed (Ruling S13). Any other errno is a defect: it is reported,
    /// the memory the GPU might still read is never freed, and the kgpu
    /// context is destroyed. Called after any submission, by
    /// `eglMakeCurrent` and by `eglTerminate`; `call` is that entry point,
    /// which a diagnostic names.
    pub(crate) fn poll_retiring(&mut self, dev: &mut impl Device, call: &str) {
        let mut i = 0;
        while i < self.retiring.len() {
            match self.retiring[i].poll_retired(dev) {
                Ok(false) => i += 1,
                done => {
                    let cmds = self.retiring.swap_remove(i);
                    let kgpu = cmds.kgpu();
                    if let Err(errno) = done {
                        crate::diag(format_args!("{call}: kgpu wait failed: {}", crate::Errno(errno)));
                    }
                    drop(cmds);
                    context::destroy_kgpu(dev, call, kgpu);
                }
            }
        }
    }

    /// The calling thread's current context in this state, by handle.
    pub(crate) fn current_handle(&self) -> Option<usize> {
        self.current().map(|c| c.context)
    }

    /// Takes the submission throttles (`gles::CommandBuffer::take_throttle`)
    /// of the calling thread's current context as the call found it
    /// (`before`) and as it leaves it: (kgpu context, seqno) pairs for
    /// `gles::call` to wait on once the lock is released. No allocation
    /// unless one is armed.
    ///
    /// WHY only those (slice review M1): a call may flush a context that
    /// is not the caller's, as `gl_image_in` flushes an image's exporter,
    /// and a zero-timeout `eglClientWaitSync` flushes without waiting.
    /// Their throttles stay armed on their own command buffers, so the
    /// context's next call on the thread it is current to waits for them:
    /// F15's bound still holds, paid by the context whose backlog it is,
    /// and no unrelated call of another thread makes a hidden wait on
    /// another context's work. `eglMakeCurrent` still waits for the
    /// context it switched away from, which was the caller's.
    pub(crate) fn take_throttles(&mut self, before: Option<usize>) -> Vec<(u32, u64)> {
        let mut armed = Vec::new();
        let after = self.current_handle();
        for handle in before.into_iter().chain(after.filter(|&a| Some(a) != before)) {
            if let Some(c) = self.contexts.get_mut(&handle)
                && let Some(seqno) = c.cmds.take_throttle()
            {
                armed.push((c.kgpu, seqno));
            }
        }
        armed
    }

    /// A throttle wait on `seqno` of kgpu context `kgpu` succeeded: release
    /// what retired, wherever the command buffer is now (destroyed contexts
    /// move theirs to the retiring list).
    pub(crate) fn retire_throttled(&mut self, kgpu: u32, seqno: u64) {
        if let Some(c) = self.contexts.values_mut().find(|c| c.kgpu == kgpu) {
            c.cmds.retire(seqno);
        } else if let Some(cmds) = self.retiring.iter_mut().find(|cmds| cmds.kgpu() == kgpu) {
            cmds.retire(seqno);
        }
    }

    /// How many destroyed contexts still wait for their work to retire.
    #[cfg(test)]
    pub(crate) fn retiring_for_test(&self) -> usize {
        self.retiring.len()
    }

    /// The bytes the retiring command buffers hold beyond their submitted
    /// work: unsubmitted records and staging, and spare allocations.
    #[cfg(test)]
    pub(crate) fn retiring_extra_for_test(&self) -> usize {
        self.retiring.iter().map(gles::CommandBuffer::extra_for_test).sum()
    }

    /// The fork child's reset (`entry`'s `pthread_atfork` child handler).
    /// The parent's kgpu contexts belong to the parent, so the child
    /// forgets every display, context and surface without destroying any
    /// kgpu context, and answers as a never-initialized display; it may
    /// initialize anew. The calling thread is the child's only thread, so
    /// its current-context record is the only one to clear, and GL calls
    /// then find no current context.
    ///
    /// The inherited state is always leaked, never freed. Kandelo's
    /// `fork` runs the atfork handlers without musl's malloc-lock handling
    /// (`libc/musl-overlay/src/process/wasm32posix/fork.c`), so `free` in
    /// the child can deadlock on an allocator lock another parent thread
    /// held at the fork, as in a multithreaded fork-then-exec. Another
    /// thread may also have held the driver lock midway through changing
    /// this state. The leak is the parent's state at the fork, once per
    /// fork, and an exec or exit reclaims it.
    pub(crate) fn reset_after_fork(&mut self) {
        // `Driver::new` allocates nothing. The child's libgbm still holds
        // the parent's window leases: its first EGL or GL entry releases
        // them (`native::adopt_inherited`), outside this handler.
        native::note_fork_child();
        core::mem::forget(core::mem::replace(self, Driver::new()));
        self.epoch = thread::fresh_epoch();
        thread::set_current(None);
    }

    /// Whether display `dpy` is initialized, if it names a display.
    pub(crate) fn display_initialized(&self, dpy: usize) -> Option<bool> {
        if dpy == DISPLAY {
            return Some(self.initialized);
        }
        self.native_display(dpy).map(|d| d.initialized)
    }

    /// The GBM display `dpy` names.
    pub(crate) fn native_display(&self, dpy: usize) -> Option<&NativeDisplay> {
        self.native_displays.get(dpy.checked_sub(GBM_DISPLAY_BASE)?)
    }

    pub(crate) fn native_display_mut(&mut self, dpy: usize) -> Option<&mut NativeDisplay> {
        self.native_displays.get_mut(dpy.checked_sub(GBM_DISPLAY_BASE)?)
    }

    /// The config table display `dpy` serves.
    /// The client APIs a context can be made for (`EGL_RENDERABLE_TYPE`
    /// bits): OpenGL ES 3.0 only on a renderer that meets its limits.
    pub(crate) fn apis(&self) -> EGLint {
        if self.es3 { EGL_OPENGL_ES2_BIT | EGL_OPENGL_ES3_BIT } else { EGL_OPENGL_ES2_BIT }
    }

    pub(crate) fn platform(&self, dpy: usize) -> config::Platform {
        match self.native_display(dpy).map(|d| d.kind) {
            Some(NativeKind::Wayland) => config::Platform::Wayland,
            Some(NativeKind::Gbm) => config::Platform::Gbm,
            None => config::Platform::Surfaceless,
        }
    }

    /// `dpy` names a display (`EGL_BAD_DISPLAY` otherwise) and it is
    /// initialized (`EGL_NOT_INITIALIZED` otherwise).
    fn initialized_display(&self, dpy: usize) -> Result<()> {
        match self.display_initialized(dpy) {
            None => Err(EGL_BAD_DISPLAY),
            Some(false) => Err(EGL_NOT_INITIALIZED),
            Some(true) => Ok(()),
        }
    }

    /// After a GL call on context `r`: the GEM handle references the
    /// context's EGLImage siblings let go of (orphaned or destroyed) are
    /// released once no queued record can name them. Until the flush a
    /// queued record may still touch the BO (Task 7 review I1), and each
    /// such record lists it (ruling F19, `gles::listing`), which needs
    /// the handle open.
    pub(crate) fn settle_siblings(&mut self, dev: &mut impl Device, r: ContextRef) {
        let Some(c) = self.context_mut(r) else { return };
        if !c.gl.siblings_changed || !c.cmds.is_empty() {
            return;
        }
        c.gl.siblings_changed = false;
        let released = core::mem::take(&mut c.gl.released_siblings);
        for handle in released {
            self.drm.release(dev, handle);
        }
    }

    /// A destroyed context's siblings let go of their references.
    pub(crate) fn release_context_siblings(&mut self, dev: &mut impl Device, gl: &mut gles::State) {
        for handle in gl.sibling_handles().into_iter().chain(core::mem::take(&mut gl.released_siblings)) {
            self.drm.release(dev, handle);
        }
    }

    /// The calling thread's current context in this state, if any.
    fn current(&self) -> Option<thread::Current> {
        thread::get_current().filter(|c| c.epoch == self.epoch && self.contexts.contains_key(&c.context))
    }
}

/// Parses an EGL attribute list into `(name, value)` pairs. It ends at the
/// first `EGL_NONE` name; a name without a value is `EGL_BAD_ATTRIBUTE`.
fn attrib_pairs(list: &[EGLint]) -> impl Iterator<Item = Result<(EGLint, EGLint)>> + '_ {
    let mut i = 0;
    core::iter::from_fn(move || {
        let name = *list.get(i)?;
        if name == EGL_NONE {
            return None;
        }
        let Some(&value) = list.get(i + 1) else {
            i = list.len();
            return Some(Err(EGL_BAD_ATTRIBUTE));
        };
        i += 2;
        Some(Ok((name, value)))
    })
}
