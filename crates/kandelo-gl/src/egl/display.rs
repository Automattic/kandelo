//! The displays (EGL 1.5 §3.2, §3.3): the surfaceless platform, one GBM
//! display per live `gbm_device` (EGL_KHR_platform_gbm, slice 5 Task 9),
//! and one Wayland display per live `wl_display` (EGL_KHR_platform_wayland,
//! Task 10).
//!
//! Ownership: `EGL_DEFAULT_DISPLAY` and `EGL_PLATFORM_SURFACELESS_MESA` name
//! the surfaceless display. A `gbm_device` libgbm's
//! `_wpk_gbm_device_metadata` accepts names a GBM display, the same one
//! for the same device (by identity), through `eglGetPlatformDisplay` or
//! `eglGetDisplay`; each has its own initialized state, contexts and
//! surfaces. Without libgbm linked the GBM platform is
//! `EGL_BAD_PARAMETER`. A `wl_display` libwayland-client's
//! `_wpk_wl_display_metadata` accepts names a Wayland display the same way;
//! without libwayland-client and libwayland-egl linked that platform is
//! `EGL_BAD_PARAMETER`. Initializing a display probes the device once: it creates one
//! kgpu context, waits for an empty submission on it, and destroys it. A
//! machine without a renderer answers the create `-ENODEV`, a task outside
//! a memory group `-EOPNOTSUPP`, and either leaves EGL uninitialized,
//! truthfully, with one diagnostic naming the boundary. The wait is what
//! learns that the renderer refused the context: the executor refuses
//! every context of a renderer that cannot meet the driver's fixed limits
//! (`kgpu_stream::REQUIRED_LIMITS`) or lacks a required WebGL 2 extension
//! (`kgpu_stream::REQUIRED_EXTENSIONS`), answered `ENOTSUP` with a host
//! diagnostic naming which, and the kernel reports that loss to the wait
//! as `-EIO`, so
//! eglInitialize fails with one diagnostic rather than every later context
//! being lost at its first wait. The probe's submission also asks for
//! OpenGL ES 3.0's limits (`kgpu_stream::REQUIRED_LIMITS_ES3`); a renderer
//! below them loses that probe the same way, and a second probe that does
//! not ask learns whether it serves ES 2.0, in which case configs offer
//! ES 2.0 only and an ES 3.0 context is `EGL_BAD_MATCH`.

use super::*;
use crate::kgpu::Device;
use core::ffi::CStr;

const ENODEV: i32 = 19;
const EOPNOTSUPP: i32 = 95;
const EIO: i32 = 5;

pub const VENDOR: &CStr = c"Kandelo";
/// Display and client version alike: `<major>.<minor> <vendor info>`.
pub const VERSION: &CStr = c"1.5 kandelo-gl";
pub const CLIENT_APIS: &CStr = c"OpenGL_ES";
/// `EGL_KHR_create_context`: its attributes are EGL 1.5's version
/// attributes plus a flag word (`context`), and clients ask for an ES 3.0
/// context only where the string lists it, whatever the EGL version.
/// `EGL_EXT_create_context_robustness` (ruling G6): robust buffer access,
/// which WebGL 2 guarantees, and a reset notification strategy, which
/// `GL_EXT_robustness` reports. The three sync extensions (slice 5 Task
/// 5) are EGL sync objects over kgpu fences (`sync`). The three GL-object
/// image extensions (Task 12) are core in EGL 1.5 and listed for clients
/// that check the string; a native pixmap is a GBM display's `gbm_bo`, as
/// in Mesa. ES 2.0 has no 3D textures, so
/// `EGL_KHR_gl_texture_3D_image` is not offered.
pub const DISPLAY_EXTENSIONS: &CStr = c"EGL_KHR_create_context EGL_KHR_surfaceless_context \
    EGL_KHR_no_config_context EGL_EXT_create_context_robustness \
    EGL_KHR_fence_sync EGL_KHR_wait_sync EGL_ANDROID_native_fence_sync \
    EGL_KHR_image_base EGL_KHR_image_pixmap EGL_EXT_image_dma_buf_import EGL_EXT_image_dma_buf_import_modifiers \
    EGL_KHR_gl_texture_2D_image EGL_KHR_gl_texture_cubemap_image EGL_KHR_gl_renderbuffer_image";
/// The client extensions. `EGL_EXT_platform_base` names the EXT forms of
/// EGL 1.5's platform entry points, `eglGetPlatformDisplayEXT`,
/// `eglCreatePlatformWindowSurfaceEXT` and
/// `eglCreatePlatformPixmapSurfaceEXT`, which take `EGLint` attributes and
/// otherwise do what the core forms do (`entry`). wlroots refuses to start
/// without it and loads `eglGetPlatformDisplayEXT` by name (slice 7 ruling
/// J3). `EGL_MESA_platform_surfaceless` needs EGL 1.5 or
/// `EGL_EXT_platform_base`, and both serve it.
/// `EGL_KHR_platform_gbm` and `EGL_MESA_platform_gbm` (the same token)
/// use either form of the platform entry points, as do
/// `EGL_KHR_platform_wayland` and `EGL_EXT_platform_wayland` (the same
/// token too).
pub const CLIENT_EXTENSIONS: &CStr = c"EGL_EXT_client_extensions EGL_EXT_platform_base EGL_MESA_platform_surfaceless \
    EGL_KHR_platform_gbm EGL_MESA_platform_gbm EGL_KHR_platform_wayland EGL_EXT_platform_wayland";

impl Driver {
    /// `eglGetDisplay`: `EGL_DEFAULT_DISPLAY` names the surfaceless
    /// display, a live `gbm_device` its GBM display and a live `wl_display`
    /// its Wayland display (as Mesa's `eglGetDisplay` takes either); any
    /// other native display is unavailable, which is `EGL_NO_DISPLAY` and
    /// no error (§3.2). Both metadata hooks only compare the pointer
    /// against their library's live objects, so probing both is safe.
    pub fn get_display(&mut self, dev: &mut impl Device, native: usize) -> usize {
        thread::set_error(EGL_SUCCESS);
        if native == NO_HANDLE {
            return DISPLAY;
        }
        if dev.gbm_linked()
            && let Some(dpy) = self.native_display_for(dev, NativeKind::Gbm, native)
        {
            return dpy;
        }
        if dev.wl_linked()
            && let Some(dpy) = self.native_display_for(dev, NativeKind::Wayland, native)
        {
            return dpy;
        }
        NO_HANDLE
    }

    /// The display of `native` on platform `kind`, one per live native
    /// display by identity, if its library accepts it.
    fn native_display_for(&mut self, dev: &mut impl Device, kind: NativeKind, native: usize) -> Option<usize> {
        let (device_fd, identity) = match kind {
            NativeKind::Gbm => dev.gbm_device_metadata(native)?,
            NativeKind::Wayland => (-1, dev.wl_display_metadata(native)?),
        };
        let same = |d: &NativeDisplay| d.kind == kind && d.native == native && d.identity == identity;
        let index = match self.native_displays.iter().position(same) {
            Some(index) => index,
            None => {
                let d = NativeDisplay { kind, native, identity, device_fd, alias: None, initialized: false };
                self.native_displays.push(d);
                self.native_displays.len() - 1
            }
        };
        Some(GBM_DISPLAY_BASE + index)
    }

    /// `eglGetPlatformDisplay`. The surfaceless platform defines no
    /// attributes, and its native display must be `EGL_DEFAULT_DISPLAY`
    /// (EGL_MESA_platform_surfaceless). The GBM platform defines no
    /// attributes either, and its native display must be a live
    /// `gbm_device` (EGL_KHR_platform_gbm); without libgbm linked the
    /// platform is not supported. The Wayland platform likewise takes a
    /// live `wl_display` and no attributes (EGL_KHR_platform_wayland).
    pub fn get_platform_display(
        &mut self,
        dev: &mut impl Device,
        platform: EGLenum,
        native: usize,
        attribs: &[EGLAttrib],
    ) -> usize {
        let no_attribs = attribs.first().is_none_or(|&a| a == EGL_NONE as EGLAttrib);
        let result = if platform == EGL_PLATFORM_SURFACELESS_MESA as EGLenum {
            if !no_attribs {
                Err(EGL_BAD_ATTRIBUTE)
            } else if native != NO_HANDLE {
                Err(EGL_BAD_PARAMETER)
            } else {
                Ok(DISPLAY)
            }
        } else if platform == EGL_PLATFORM_GBM_KHR as EGLenum && dev.gbm_linked() {
            if !no_attribs {
                Err(EGL_BAD_ATTRIBUTE)
            } else {
                self.native_display_for(dev, NativeKind::Gbm, native).ok_or(EGL_BAD_PARAMETER)
            }
        } else if platform == EGL_PLATFORM_WAYLAND_KHR as EGLenum && dev.wl_linked() {
            if !no_attribs {
                Err(EGL_BAD_ATTRIBUTE)
            } else {
                self.native_display_for(dev, NativeKind::Wayland, native).ok_or(EGL_BAD_PARAMETER)
            }
        } else {
            Err(EGL_BAD_PARAMETER)
        };
        thread::report(result, NO_HANDLE)
    }

    /// `eglInitialize`. A repeat call only reports the version again; it is
    /// not reference counted.
    pub fn initialize(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        major: Option<&mut EGLint>,
        minor: Option<&mut EGLint>,
    ) -> EGLBoolean {
        let result = (|| {
            let initialized = self.display_initialized(dpy).ok_or(EGL_BAD_DISPLAY)?;
            if !initialized {
                self.es3 = probe(dev)?;
                if let Some(d) = self.native_display(dpy)
                    && d.kind == NativeKind::Gbm
                    && d.alias.is_none()
                {
                    // The driver's alias of the device's file, which every
                    // window frame of the display is listed through (G9).
                    let (native, identity) = (d.native, d.identity);
                    let alias = dev.gbm_device_acquire_fd(native, identity).map_err(|errno| {
                        crate::diag(format_args!(
                            "eglInitialize: the GBM device's DRM file is not available: {}",
                            crate::Errno(-errno)
                        ));
                        EGL_NOT_INITIALIZED
                    })?;
                    self.native_display_mut(dpy).expect("named").alias = Some(alias);
                }
                if self.contexts.is_empty() && self.surfaces.is_empty() {
                    // Nothing survives from an earlier initialization, so
                    // no thread's current-context record may name state.
                    self.epoch = thread::fresh_epoch();
                }
                match self.native_display_mut(dpy) {
                    Some(d) => d.initialized = true,
                    None => self.initialized = true,
                }
            }
            if let Some(major) = major {
                *major = 1;
            }
            if let Some(minor) = minor {
                *minor = 5;
            }
            Ok(EGL_TRUE as EGLBoolean)
        })();
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglTerminate`: every context and surface is marked for deletion and
    /// its handle is invalid at once; those current to a thread are
    /// destroyed when released (§3.2).
    pub fn terminate(&mut self, dev: &mut impl Device, dpy: usize) -> EGLBoolean {
        let result = if let Some(initialized) = self.display_initialized(dpy) {
            if initialized {
                match self.native_display_mut(dpy) {
                    Some(d) => d.initialized = false,
                    None => self.initialized = false,
                }
                for c in self.contexts.values_mut().filter(|c| c.display == dpy) {
                    c.deleted = true;
                }
                for s in self.surfaces.values_mut().filter(|s| s.display == dpy) {
                    s.deleted = true;
                }
                self.terminate_syncs(dev, dpy);
                self.terminate_images(dev, dpy);
                self.reap(dev, "eglTerminate");
            }
            // Destroyed contexts whose work has retired since are freed
            // now; one still pending stays listed (Ruling S13).
            self.poll_retiring(dev, "eglTerminate");
            Ok(EGL_TRUE as EGLBoolean)
        } else {
            Err(EGL_BAD_DISPLAY)
        };
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglQueryString`. With `EGL_NO_DISPLAY` it answers the client
    /// extensions and the client version.
    pub fn query_string(&mut self, dpy: usize, name: EGLint) -> Option<&'static CStr> {
        let result = if dpy == NO_HANDLE {
            match name {
                EGL_EXTENSIONS => Ok(CLIENT_EXTENSIONS),
                EGL_VERSION => Ok(VERSION),
                _ => Err(EGL_BAD_DISPLAY),
            }
        } else {
            self.initialized_display(dpy).and_then(|()| match name {
                EGL_VENDOR => Ok(VENDOR),
                EGL_VERSION => Ok(VERSION),
                EGL_CLIENT_APIS => Ok(CLIENT_APIS),
                EGL_EXTENSIONS => Ok(DISPLAY_EXTENSIONS),
                _ => Err(EGL_BAD_PARAMETER),
            })
        };
        thread::report(result.map(Some), None)
    }
}

/// Learns whether the machine can render at all, whether its renderer
/// accepts contexts, and whether it meets OpenGL ES 3.0's limits: whether
/// a probe context asking for them (`Op::RequireEs3Limits`) survives. A
/// renderer below them refuses that context, as one below ES 2.0's
/// refuses every context, so a refused probe is retried without asking:
/// if that one is accepted, the renderer serves ES 2.0 only.
fn probe(dev: &mut impl Device) -> Result<bool> {
    if probe_context(dev, true, false)? {
        return Ok(true);
    }
    probe_context(dev, false, true)?;
    crate::diag(format_args!(
        "eglInitialize: the renderer is below OpenGL ES 3.0's limits, so it offers OpenGL ES 2.0 only"
    ));
    Ok(false)
}

/// Creates a kgpu context, waits for a submission on it, asking for
/// ES 3.0's limits if `es3`, and destroys it. `Ok(false)`: the renderer
/// refused the context, which `report` says is not yet worth a
/// diagnostic.
fn probe_context(dev: &mut impl Device, es3: bool, report: bool) -> Result<bool> {
    // One diagnostic for each refusal, naming the boundary (Rust GPU slice
    // 6, ruling H2): a program linked to this driver draws only as a member
    // of the memory group that has the GPU, on a machine with a renderer,
    // and anywhere else its eglInitialize fails rather than falling back.
    let context = dev.context_create().map_err(|errno| {
        match -errno {
            // The line also says how to start the program grouped: on a
            // kgpu display machine an ordinary terminal is where a user
            // meets this (maintainer ruling 2026-12-02), and the dock or a
            // `--display=kms` terminal request is the way in. The kernel
            // checks group membership before the renderer, so on a display
            // machine this, not ENODEV, is what an ordinary process sees,
            // and what a member of a group without the GPU sees.
            EOPNOTSUPP => crate::diag(format_args!(
                "eglInitialize: the GPU serves only programs in the memory group that has it, and this process is not in that group ({}); \
                 on a kgpu display computer, start it from the dock, with \
                 `kandelo-page-terminal --display=kms COMMAND`, or with \
                 `kandelo-memgroup` in that group",
                crate::Errno(errno)
            )),
            ENODEV => crate::diag(format_args!(
                "eglInitialize: this machine has no GPU renderer ({})",
                crate::Errno(errno)
            )),
            _ => crate::diag(format_args!("eglInitialize: kgpu context create failed: {}", crate::Errno(errno))),
        }
        EGL_NOT_INITIALIZED
    })?;
    let mut stream = [0u8; kgpu_stream::STREAM_HEADER_SIZE + kgpu_stream::RECORD_HEADER_SIZE];
    let mut e = kgpu_stream::Encoder::new(&mut stream, context);
    if es3 {
        e.command(&kgpu_stream::Command::RequireEs3Limits).expect("the record fits");
    }
    let len = e.finish().expect("the stream fits its size");
    let mut refused = false;
    let accepted = dev
        .submit(context, &stream[..len], &[])
        .and_then(|seqno| dev.wait(context, seqno, -1))
        .or_else(|errno| {
            // The executor's refusal: the context is lost with ENOTSUP.
            if errno == -EIO && !report && matches!(dev.status(context), Ok((s, _)) if s == -EOPNOTSUPP) {
                refused = true;
                return Ok(());
            }
            // A loss names the executor's errno, as a context's does (G6).
            if errno == -EIO {
                super::context::report_context_lost(dev, "eglInitialize", context);
            } else {
                super::context::report_kgpu_failure("eglInitialize", "probe", errno);
            }
            Err(())
        });
    let destroyed = dev.context_destroy(context).map_err(|errno| {
        crate::diag(format_args!("eglInitialize: kgpu context destroy failed: {}", crate::Errno(errno)));
    });
    accepted.and(destroyed).map_err(|()| EGL_NOT_INITIALIZED)?;
    Ok(!refused)
}
