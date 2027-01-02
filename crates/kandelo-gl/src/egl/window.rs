//! EGL window surfaces on GBM and Wayland (EGL 1.5 §3.5.1,
//! EGL_KHR_platform_gbm, EGL_KHR_platform_wayland; Rust GPU slice 5 Tasks 9
//! and 10, rulings G9, G11 and G12).
//!
//! Ownership: a window surface holds libgbm's window lease
//! (`_kandelo_gbm_window_acquire`) from its creation until it is destroyed and
//! no longer current, and releases it through a retirement capsule
//! (`native::request_release`, swept without the lock). The acquire's back frame is the window's
//! anchor: never rendered to, it is the window's identity, which keys its
//! depth and stencil in the executor (`SurfaceBo`), and binding the window
//! lists it READ. Each frame's color buffer is a free GPU slot of the
//! window's GBM ring, reserved by `_kandelo_gbm_window_prepare` at the frame's
//! first command that needs the color buffer (a draw, clear, read or copy
//! with the window bound, or the swap itself), and attached with
//! `SurfaceColor`; the driver renders straight into it, y-flipped (the
//! lowering in `gles`), and the swap hands it over with
//! `_kandelo_gbm_window_finish(lease, 1)`. Nothing is copied.
//!
//! The frame state (`Window`) moves into the context while the window is
//! current with it, so the GL calls that reserve a frame reach it through
//! the context they already hold. A window is current to at most one
//! thread, with one context, so at most one context holds it at a time;
//! it moves back to the surface when the context lets go. The window may
//! be current with any context: each context that binds it registers it
//! once (`SurfaceBo`), and its executor surface goes when the window is
//! destroyed or the context is.
//!
//! The frames are listed through the GBM display's alias of the device's
//! DRM file, with libgbm's handles, which the driver never closes (G9).
//!
//! `eglSwapBuffers` (G11), in order: a throttle wait, without the driver
//! lock, for the seqno of the swap two before (`swap_buffers`); the frame
//! reserved if no command did (`EBUSY`: `EGL_BAD_ALLOC`, Review focus 2);
//! the frame detached from the window (`SURFACE_COLOR_NONE`), so no later
//! bind lists the front KMS may scan out as a write (ruling F19); the
//! submission; then `_kandelo_gbm_window_finish(lease, 1)`, or 0 if the
//! submission failed. `EGL_SWAP_BEHAVIOR` is `EGL_BUFFER_DESTROYED`, and
//! the swap interval is stored with no effect, as on Mesa's GBM platform.
//!
//! A Wayland window (Task 10) is a `wl_egl_window`. Its lease comes from
//! `_kandelo_wlegl_acquire`, whose idle back is the anchor; its frames are
//! fronts of libwayland-egl's GBM ring, listed with the ring's own DRM file
//! and handles, which the driver never imports or closes. Two hooks can
//! block for as long as the compositor holds buffers: reserving a front
//! (`_kandelo_wlegl_prepare_present`, which dispatches until a
//! `wl_buffer.release`) and the frame-callback wait of swap interval 1. So
//! both run without the driver lock (`Gpu::unlocked`): a thread whose
//! current surface is a Wayland window reserves the frame before each GL
//! call that may need the color buffer (`reserve_present`), and the swap
//! waits for the previous frame callback and reserves a frame before it
//! takes the lock. Under the lock the call then finds the frame reserved
//! and attaches it, exactly as on GBM; without one, the command is
//! skipped. Review focus 2: an unreleased front blocks only the thread
//! that needs a frame of that window.
//!
//! The Wayland `eglSwapBuffers`, in order: the throttle (G11); with
//! interval 1, a wait for the previous present's frame callback; the frame
//! reserved if no command did; the detach and submission; a
//! `wl_surface.frame` request through a wrapper of the window's surface,
//! set to the driver's own queue for the request alone; then `_kandelo_wlegl_finish(lease, 1)`,
//! which attaches and commits. A failure is `EGL_BAD_SURFACE`, with
//! `_kandelo_wlegl_finish(lease, 0)`.
//!
//! A resize between frames makes libwayland-egl call
//! `_kandelo_egl_window_retarget`, which advances a process-wide epoch. The
//! window's next use (make-current, or the next frame's reservation)
//! re-reads its idle back (`_kandelo_wlegl_prepare`, then `_kandelo_wlegl_finish(
//! lease, 0)`); a new back is a new anchor, so every context's executor
//! surface is replaced (`SurfaceDestroy`, then `SurfaceBo` with new depth
//! storage) and the surface takes the new size. A resize between a
//! frame's first draw and its swap is refused by libwayland-egl while the
//! frame is reserved, and so dropped (G9's recorded boundary, Open
//! decision 7).

use super::native::{self, EBUSY, GbmRetirement, WaylandNative};
use super::*;
use crate::gles::{self, Gpu};
use crate::kgpu::{Device, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE};
use alloc::vec::Vec;
use kgpu_stream::{Command, SURFACE_COLOR_NONE};

/// `GBM_BO_USE_CURSOR`, `GBM_BO_USE_WRITE` and `GBM_BO_USE_LINEAR`: flags
/// that make libgbm's prepare allocate a CPU-tier front
/// (`libgbm_stub.c` `_kandelo_gbm_window_prepare`), which a kgpu window cannot
/// render into (G12, review I8).
pub const GBM_BO_USE_CURSOR: u32 = 1 << 1;
pub const GBM_BO_USE_WRITE: u32 = 1 << 3;
pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;
const CPU_FRONT_FLAGS: u32 = GBM_BO_USE_CURSOR | GBM_BO_USE_WRITE | GBM_BO_USE_LINEAR;

const EINVAL: i32 = 22;
const EOPNOTSUPP: i32 = 95;

/// The platform half of a window.
pub(crate) enum WindowKind {
    /// A `gbm_surface`, its lease in this node of the process-global
    /// capsule list (`native`), by address.
    Gbm { capsule: usize },
    /// A `wl_egl_window` (Task 10).
    Wayland(WlWindow),
}

/// A Wayland window's own state.
pub(crate) struct WlWindow {
    /// The `wl_egl_window`.
    native: usize,
    /// Its lease's node in the process-global Wayland lease list.
    node: usize,
    /// The driver's frame-callback queue and the window's surface.
    frames: native::WlFrames,
    /// The last present's frame callback, until a swap waits for it.
    callback: Option<usize>,
    /// The retarget epoch when the anchor was last read; `None` forces a
    /// re-read (a front that did not match the anchor).
    epoch: Option<u32>,
    /// The anchor's size.
    width: u32,
    height: u32,
}

/// A window surface's lease and frame state.
pub(crate) struct Window {
    pub(crate) name: u32,
    pub(crate) lease: usize,
    pub(crate) kind: WindowKind,
    /// The DRM file the window's BOs are listed through: a GBM display's
    /// alias of the device's file, or a Wayland window allocation's own
    /// file.
    pub(crate) alias: i32,
    /// The idle back frame's handle (G9).
    pub(crate) anchor: u32,
    pub(crate) depth_stencil: (u8, u8),
    /// Its config's samples per pixel: nonzero, the executor keeps them
    /// beside the frames and resolves them into a frame on request
    /// (`SurfaceResolve`).
    pub(crate) samples: u8,
    /// The current frame's handle, once reserved.
    pub(crate) frame: Option<u32>,
    /// The contexts whose executor has `frame` attached as this window's
    /// color buffer.
    pub(crate) color_in: Vec<usize>,
    /// The contexts that registered the window (`SurfaceBo`).
    pub(crate) registered: Vec<usize>,
    /// The last two swaps' submissions, oldest first: (kgpu context,
    /// seqno). A swap waits for the older one (G11).
    pub(crate) swaps: Vec<(u32, u64)>,
    /// A prepare failure other than `EBUSY` was reported.
    reported: bool,
}

impl Context {
    /// Before a command that needs the draw target's color buffer: true
    /// unless the target is a window whose frame cannot be reserved now
    /// (`EBUSY`), in which case the command is skipped, with no GL error,
    /// and the next one tries again (G9, Review focus 2).
    pub(crate) fn color_ready(&mut self, dev: &mut impl Device) -> bool {
        if self.gl.flip_height().is_none() {
            return true;
        }
        self.reserve_frame(dev, self.call)
    }

    /// `color_ready` for a read, copy or blit of the read framebuffer's
    /// color buffer, which is the window's while the default framebuffer
    /// is bound for reading, whatever is bound for drawing.
    pub(crate) fn read_color_ready(&mut self, dev: &mut impl Device) -> bool {
        if self.gl.read_flip_height().is_none() {
            return true;
        }
        self.reserve_frame(dev, self.call)
    }

    /// `read_color_ready` for a read or copy, which reads the window's
    /// frame: a multisampled window's samples are first resolved into it
    /// (EGL 1.5 §3.4: reading the color buffer resolves the multisample
    /// buffer). A blit reads the samples themselves, so it needs no
    /// resolve.
    pub(crate) fn read_color_resolved(&mut self, dev: &mut impl Device) -> bool {
        if !self.read_color_ready(dev) {
            return false;
        }
        if self.gl.read_default_multisampled() {
            self.resolve_window(dev, self.call);
        }
        true
    }

    /// Resolves the current window's samples into its frame, if it is
    /// multisampled and has a frame attached in this context.
    pub(crate) fn resolve_window(&mut self, dev: &mut impl Device, call: &'static str) {
        let handle = self.handle;
        let Some(w) = self.window.as_ref() else { return };
        if w.samples > 0 && w.color_in.contains(&handle) {
            let name = w.name;
            self.push(dev, call, Command::SurfaceResolve { surface: name });
        }
    }

    /// Reserves the current window's frame, if it has none, and attaches
    /// it in this context's executor. True with no window.
    pub(crate) fn reserve_frame(&mut self, dev: &mut impl Device, call: &'static str) -> bool {
        let handle = self.handle;
        let Some(w) = self.window.as_mut() else { return true };
        let frame = match w.frame {
            Some(frame) => frame,
            // A Wayland frame is reserved without the lock, before the
            // call (`reserve_present`); none means that failed.
            None if matches!(w.kind, WindowKind::Wayland(_)) => return false,
            None => match dev.gbm_window_prepare(w.lease) {
                Ok(frame) => {
                    w.frame = Some(frame.handle);
                    frame.handle
                }
                Err(EBUSY) => return false,
                Err(errno) => {
                    if !w.reported {
                        w.reported = true;
                        crate::diag(format_args!("{call}: GBM window frame unavailable: {}", crate::Errno(-errno)));
                    }
                    return false;
                }
            },
        };
        if !w.color_in.contains(&handle) {
            w.color_in.push(handle);
            let (name, alias) = (w.name, w.alias);
            self.push_bo(dev, call, |buffer| Command::SurfaceColor { surface: name, buffer }, (alias, frame), KGPU_ACCESS_WRITE);
        }
        true
    }
}

/// The attributes `eglCreateWindowSurface` accepts (§3.5.1).
fn parse_window_attribs(list: &[EGLint]) -> Result<()> {
    for pair in attrib_pairs(list) {
        let (attribute, value) = pair?;
        let ok = match attribute {
            // A single-buffered request is a hint the config cannot honor:
            // the window renders to its back buffer (§3.5.1).
            EGL_RENDER_BUFFER => [EGL_BACK_BUFFER, EGL_SINGLE_BUFFER].contains(&value),
            // GLES 2.0 has no sRGB framebuffers (§3.5.1 note 11).
            EGL_GL_COLORSPACE => [EGL_GL_COLORSPACE_LINEAR, EGL_GL_COLORSPACE_SRGB].contains(&value),
            EGL_VG_COLORSPACE => {
                if value == EGL_VG_COLORSPACE_LINEAR {
                    return Err(EGL_BAD_MATCH);
                }
                value == EGL_VG_COLORSPACE_sRGB
            }
            EGL_VG_ALPHA_FORMAT => {
                if value == EGL_VG_ALPHA_FORMAT_PRE {
                    return Err(EGL_BAD_MATCH);
                }
                value == EGL_VG_ALPHA_FORMAT_NONPRE
            }
            _ => false,
        };
        if !ok {
            return Err(EGL_BAD_ATTRIBUTE);
        }
    }
    Ok(())
}

impl Driver {
    /// `eglCreateWindowSurface` and `eglCreatePlatformWindowSurface` (EGL
    /// 1.5 §3.5.1 makes the first behave as the second). On the
    /// surfaceless platform every window is invalid: `EGL_BAD_NATIVE_WINDOW`
    /// before the config is examined (EGL_MESA_platform_surfaceless). On a
    /// GBM display the window is a `gbm_surface`, on a Wayland display a
    /// `wl_egl_window`.
    pub fn create_window_surface(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        config: usize,
        window: usize,
        attribs: &[EGLint],
    ) -> usize {
        let result = self.initialized_display(dpy).and_then(|()| {
            if dpy == DISPLAY {
                return Err(EGL_BAD_NATIVE_WINDOW);
            }
            match self.native_display(dpy).map(|d| d.kind) {
                Some(NativeKind::Wayland) => self.create_wayland_window(dev, dpy, config, window, attribs),
                _ => self.create_gbm_window(dev, dpy, config, window, attribs),
            }
        });
        thread::report(result, NO_HANDLE)
    }

    fn create_gbm_window(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        config: usize,
        window: usize,
        attribs: &[EGLint],
    ) -> Result<usize> {
        let config = self.config_on(dpy, config)?;
        parse_window_attribs(attribs)?;
        if config.get(EGL_SURFACE_TYPE).unwrap_or(0) & EGL_WINDOW_BIT == 0 {
            return Err(EGL_BAD_MATCH);
        }
        let meta = dev.gbm_surface_metadata(window).ok_or(EGL_BAD_NATIVE_WINDOW)?;
        // The config's visual must be the surface's format.
        if config.get(EGL_NATIVE_VISUAL_ID) != Some(meta.format as EGLint) {
            return Err(EGL_BAD_MATCH);
        }
        // G12, review I8: these flags make libgbm prepare CPU-tier fronts,
        // and the driver renders into the front directly, which needs a
        // kgpu BO. Refused before any lease is taken.
        if meta.flags & CPU_FRONT_FLAGS != 0 {
            crate::diag(format_args!(
                "GBM surface flags {:#x} need a CPU front, which kgpu windows do not support",
                meta.flags
            ));
            return Err(EGL_BAD_MATCH);
        }
        let display = self.native_display(dpy).expect("an initialized GBM display");
        let (alias, device_fd) = (display.alias.expect("initialized with an alias"), display.device_fd);
        let handle = next_handle(&mut self.next_surface, TAG_SURFACE)?;
        let (lease, anchor) = dev.gbm_window_acquire(window).map_err(|errno| match errno {
            // A surface another EGL surface holds (§3.5.1), or no free slot.
            EBUSY => EGL_BAD_ALLOC,
            EOPNOTSUPP => EGL_BAD_MATCH,
            // The surface is live (its metadata answered), so libgbm could
            // not allocate a GPU frame for it. A kgpu GPU frame exists only
            // on a kgpu display computer; on any other the kernel's GPU BOs
            // are the old stack's (Rust GPU slice 6 ruling H2). Each such
            // failed call says so in one line naming that boundary, rather
            // than failing silently.
            _ => {
                crate::diag(format_args!(
                    "eglCreateWindowSurface: the GBM surface has no kgpu frame ({}): kgpu windows draw only on a \
                     kgpu display computer",
                    crate::Errno(-errno)
                ));
                EGL_BAD_NATIVE_WINDOW
            }
        })?;
        let capsule = native::capsule_for(lease) as usize;
        // Its frames must name BOs of this display's device file.
        if anchor.fd != device_fd {
            native::request_release(capsule as *mut GbmRetirement);
            crate::diag(format_args!(
                "eglCreateWindowSurface: the GBM surface belongs to another device than the display"
            ));
            return Err(EGL_BAD_NATIVE_WINDOW);
        }
        let depth_stencil = config.depth_stencil();
        let mut s = super::Surface::new(handle, dpy, config, meta.width as EGLint, meta.height as EGLint);
        s.window = Some(Window {
            name: s.name(),
            lease,
            kind: WindowKind::Gbm { capsule },
            alias,
            anchor: anchor.handle,
            depth_stencil,
            samples: config.samples(),
            frame: None,
            color_in: Vec::new(),
            registered: Vec::new(),
            swaps: Vec::new(),
            reported: false,
        });
        s.is_window = true;
        self.surfaces.insert(handle, s);
        Ok(handle)
    }

    fn create_wayland_window(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        config: usize,
        window: usize,
        attribs: &[EGLint],
    ) -> Result<usize> {
        let config = self.config_on(dpy, config)?;
        parse_window_attribs(attribs)?;
        if config.get(EGL_SURFACE_TYPE).unwrap_or(0) & EGL_WINDOW_BIT == 0 {
            return Err(EGL_BAD_MATCH);
        }
        // libwayland-egl's frames are XBGR8888, which kgpu stores as RGB8
        // with no alpha, so a Wayland display's alpha configs lack
        // EGL_WINDOW_BIT (config.rs) and were refused just above.
        debug_assert_eq!(config.color_bits()[3], 0);
        // §3.5.1: one EGL surface per native window.
        let taken = |w: &Window| matches!(&w.kind, WindowKind::Wayland(wl) if wl.native == window);
        let in_surfaces = self.surfaces.values().filter_map(|s| s.window.as_ref()).any(taken);
        let in_contexts = self.contexts.values().filter_map(|c| c.window.as_ref()).any(taken);
        if in_surfaces || in_contexts {
            return Err(EGL_BAD_ALLOC);
        }
        let d = self.native_display(dpy).expect("an initialized Wayland display");
        let (display, identity) = (d.native, d.identity);
        let handle = next_handle(&mut self.next_surface, TAG_SURFACE)?;
        let (lease, back) = dev.wlegl_acquire(window, display, identity).map_err(|_| EGL_BAD_NATIVE_WINDOW)?;
        // The acquire leaves the window active (a metadata frame), which
        // refuses a resize and a present until it ends.
        dev.wlegl_finish(lease, false);
        let node = native::wl_lease_claim(lease);
        // A hold on the window's wl_surface, which a fork child's discard
        // of the inherited queue and callback needs (Task 10 review M5).
        let frames = dev.wl_surface_hold(window).and_then(|hold| {
            native::wl_node_set_hold(node, hold);
            dev.wl_frames_create(display, window)
        });
        let frames = match frames {
            Ok(frames) => frames,
            Err(errno) => {
                crate::diag(format_args!(
                    "eglCreateWindowSurface: the Wayland frame-callback queue is not available: {}",
                    crate::Errno(-errno)
                ));
                native::wl_lease_request_release(node);
                return Err(EGL_BAD_ALLOC);
            }
        };
        native::wl_node_set_queue(node, frames.queue);
        let depth_stencil = config.depth_stencil();
        let mut s = super::Surface::new(handle, dpy, config, back.width as EGLint, back.height as EGLint);
        s.window = Some(Window {
            name: s.name(),
            lease,
            kind: WindowKind::Wayland(WlWindow {
                native: window,
                node,
                frames,
                callback: None,
                epoch: Some(native::retarget_epoch()),
                width: back.width,
                height: back.height,
            }),
            alias: back.fd,
            anchor: back.handle,
            depth_stencil,
            samples: config.samples(),
            frame: None,
            color_in: Vec::new(),
            registered: Vec::new(),
            swaps: Vec::new(),
            reported: false,
        });
        s.is_window = true;
        self.surfaces.insert(handle, s);
        Ok(handle)
    }

    /// The window `context` holds goes back to its surface.
    pub(crate) fn stow_window(&mut self, context: usize) {
        let Some(c) = self.contexts.get_mut(&context) else { return };
        let Some(w) = c.window.take() else { return };
        let surface = c.surface;
        if let Some(s) = self.surfaces.get_mut(&surface) {
            s.window = Some(w);
        } else {
            debug_assert!(false, "a held window's surface exists");
        }
    }

    /// `context` takes window surface `surface` as its draw surface:
    /// registered in its executor once (`SurfaceBo`), and its frame state
    /// moves into the context.
    pub(crate) fn lend_window(&mut self, dev: &mut impl Device, context: usize, surface: usize) {
        let s = self.surfaces.get_mut(&surface).expect("live");
        let Some(mut w) = s.window.take() else { return };
        // A Wayland window resized since its last use takes its new anchor
        // and size now, before any context registers it again.
        if let Some((width, height)) = refresh_anchor(dev, &mut w) {
            s.width = width as EGLint;
            s.height = height as EGLint;
            self.unregister_window(dev, &mut w, None, "eglMakeCurrent");
        }
        let c = self.contexts.get_mut(&context).expect("live");
        if !w.registered.contains(&context) {
            w.registered.push(context);
            c.storage_count += 1;
            let (name, (depth_bits, stencil_bits), samples) = (w.name, w.depth_stencil, w.samples);
            c.push_bo(
                dev,
                "eglMakeCurrent",
                |anchor| Command::SurfaceBo { surface: name, anchor, depth_bits, stencil_bits, samples },
                (w.alias, w.anchor),
                KGPU_ACCESS_READ,
            );
        }
        c.window = Some(w);
    }

    /// A destroyed window that no thread has current: each context that
    /// registered it drops its executor surface and submits (so no queued
    /// record names its BOs once libgbm may destroy them), a reserved
    /// frame is dropped, and the lease's capsule is marked for release,
    /// which the entry's sweep performs without the lock.
    pub(crate) fn retire_window(&mut self, dev: &mut impl Device, call: &'static str, name: u32, w: Window) {
        for context in &w.registered {
            if let Some(c) = self.contexts.get_mut(context) {
                c.storage_count -= 1;
                if !(c.deleted && c.thread.is_none()) {
                    c.push(dev, call, Command::SurfaceDestroy { surface: name });
                    if c.bound_name == name {
                        c.bound_name = 0;
                    }
                }
                let _ = c.flush(dev, call);
            }
        }
        match w.kind {
            WindowKind::Gbm { capsule } => {
                if w.frame.is_some() {
                    dev.gbm_window_finish(w.lease, false);
                }
                // The release itself runs once the lock is released (Task
                // 9 review M4): libgbm may destroy the ring's BOs, whose
                // user-data callbacks may call EGL.
                native::request_release(capsule as *mut GbmRetirement);
            }
            WindowKind::Wayland(wl) => {
                if w.frame.is_some() {
                    dev.wlegl_finish(w.lease, false);
                }
                // The node forgets them first, so a fork child never
                // discards what the parent destroyed.
                native::wl_node_set_callback(wl.node, 0);
                native::wl_node_set_queue(wl.node, 0);
                if let Some(callback) = wl.callback {
                    dev.wl_frame_cancel(callback);
                }
                dev.wl_frames_destroy(wl.frames);
                // As on GBM: the last release lets libwayland-egl free the
                // window's allocations, outside the lock.
                native::wl_lease_request_release(wl.node);
            }
        }
    }

    /// A destroyed context leaves every window's registration.
    pub(crate) fn forget_context_in_windows(&mut self, context: usize) {
        let windows = self
            .surfaces
            .values_mut()
            .filter_map(|s| s.window.as_mut())
            .chain(self.contexts.values_mut().filter_map(|c| c.window.as_mut()));
        for w in windows {
            w.registered.retain(|&c| c != context);
            w.color_in.retain(|&c| c != context);
        }
    }

    /// Closes the alias of every terminated GBM display no surface uses
    /// any more.
    pub(crate) fn release_unused_aliases(&mut self, dev: &mut impl Device) {
        for i in 0..self.native_displays.len() {
            let dpy = GBM_DISPLAY_BASE + i;
            let in_use = self.surfaces.values().any(|s| s.display == dpy);
            let d = &mut self.native_displays[i];
            if !d.initialized
                && !in_use
                && let Some(alias) = d.alias.take()
            {
                dev.fd_close(alias);
            }
        }
    }

    /// The submission the swap of `surface` must wait for first: the swap
    /// two before it, if the calling thread has the window current.
    pub(crate) fn swap_throttle(&self, dpy: usize, surface: usize) -> Option<(u32, u64)> {
        self.initialized_display(dpy).ok()?;
        let current = self.current().filter(|c| c.surface == surface)?;
        let w = self.contexts.get(&current.context)?.window.as_ref()?;
        (w.swaps.len() == 2).then(|| w.swaps[0])
    }

    /// The window half of `eglSwapBuffers`, once the throttle has waited.
    pub(crate) fn swap_window(&mut self, dev: &mut impl Device, context: usize) -> Result<EGLBoolean> {
        const CALL: &str = "eglSwapBuffers";
        let interval = self.surfaces.get(&self.contexts[&context].surface).map_or(1, |s| s.swap_interval);
        let c = self.contexts.get_mut(&context).expect("current");
        let wayland = matches!(c.window.as_ref().expect("a window context").kind, WindowKind::Wayland(_));
        if c.lost {
            // A reserved Wayland front keeps the window active, which
            // refuses resizes and later frames: it is dropped.
            let w = c.window.as_mut().expect("a window context");
            if wayland && w.frame.take().is_some() {
                w.color_in.clear();
                dev.wlegl_finish(w.lease, false);
            }
            return Err(EGL_CONTEXT_LOST);
        }
        if !c.reserve_frame(dev, CALL) {
            // Review focus 2: every GBM slot is locked or in flight; only
            // this program's frame fails. A Wayland front that could not be
            // reserved (`reserve_present`) is a failed present.
            return Err(if wayland { EGL_BAD_SURFACE } else { EGL_BAD_ALLOC });
        }
        let w = c.window.as_ref().expect("a window context");
        let (name, lease) = (w.name, w.lease);
        let others: Vec<usize> = w.color_in.iter().copied().filter(|&o| o != context).collect();
        // A multisampled window's frame holds what it shows only once its
        // samples are resolved into it (EGL 1.5 §3.4).
        c.resolve_window(dev, CALL);
        // Ruling F19: the frame is detached before it is handed over.
        c.push(dev, CALL, Command::SurfaceColor { surface: name, buffer: SURFACE_COLOR_NONE });
        let flushed = c.flush(dev, CALL);
        let submitted = matches!(flushed, Ok(Some(_)));
        let kgpu = c.kgpu;
        let w = c.window.as_mut().expect("a window context");
        let presented = match &mut w.kind {
            WindowKind::Gbm { .. } => {
                dev.gbm_window_finish(lease, submitted);
                true
            }
            WindowKind::Wayland(wl) => {
                // G11: interval 1 asks for this commit's frame callback,
                // which the next swap waits for.
                if submitted && interval == 1 {
                    if let Some(old) = wl.callback.take() {
                        native::wl_node_set_callback(wl.node, 0);
                        dev.wl_frame_cancel(old);
                    }
                    match dev.wl_frame_request(&wl.frames) {
                        Ok(callback) => {
                            wl.callback = Some(callback);
                            native::wl_node_set_callback(wl.node, callback);
                        }
                        Err(errno) => crate::diag(format_args!(
                            "{CALL}: wl_surface.frame request failed: {}",
                            crate::Errno(-errno)
                        )),
                    }
                }
                let presented = dev.wlegl_finish(lease, submitted);
                // A present that did not commit leaves the frame request
                // pending server state no later commit of this frame
                // applies, so waiting for its `done` at the next swap would
                // block forever (Task 10 review I1). It is cancelled;
                // events for a destroyed proxy are dropped, so this is safe
                // even if a commit did go out.
                if !presented && let Some(callback) = wl.callback.take() {
                    native::wl_node_set_callback(wl.node, 0);
                    dev.wl_frame_cancel(callback);
                }
                presented
            }
        };
        w.frame = None;
        w.color_in.clear();
        if let Ok(Some(seqno)) = flushed {
            w.swaps.push((kgpu, seqno));
            if w.swaps.len() > 2 {
                w.swaps.remove(0);
            }
        }
        for other in others {
            if let Some(o) = self.contexts.get_mut(&other) {
                o.push(dev, CALL, Command::SurfaceColor { surface: name, buffer: SURFACE_COLOR_NONE });
            }
        }
        self.poll_retiring(dev, CALL);
        match flushed {
            Err(()) => Err(EGL_CONTEXT_LOST),
            Ok(_) if !presented => Err(EGL_BAD_SURFACE),
            Ok(_) => Ok(EGL_TRUE as EGLBoolean),
        }
    }

    /// The previous present's frame callback a Wayland swap of `surface`
    /// must wait for first (G11): with swap interval 1, if the calling
    /// thread has the window current. Taken, so the wait runs once.
    pub(crate) fn take_frame_wait(&mut self, dpy: usize, surface: usize) -> Option<(native::WlFrames, usize)> {
        self.initialized_display(dpy).ok()?;
        let current = self.current().filter(|c| c.surface == surface)?;
        if self.surfaces.get(&surface)?.swap_interval != 1 {
            return None;
        }
        let w = self.contexts.get_mut(&current.context)?.window.as_mut()?;
        let WindowKind::Wayland(wl) = &mut w.kind else { return None };
        let callback = wl.callback.take()?;
        native::wl_node_set_callback(wl.node, 0);
        Some((wl.frames, callback))
    }

    /// Under the lock, before a Wayland frame is reserved without it: the
    /// lease of the calling thread's window, if its context needs a frame
    /// now (the draw target is the window, or `swap` is that surface's
    /// swap) and has none. A window resized since its last frame takes its
    /// new anchor first.
    pub(crate) fn wayland_frame_wanted(
        &mut self,
        dev: &mut impl Device,
        r: ContextRef,
        swap: Option<usize>,
    ) -> Option<usize> {
        let current = self.current()?;
        if swap.is_some_and(|s| s != current.surface) {
            return None;
        }
        let c = self.context_mut(r)?;
        // A read, copy or blit from the window needs its frame as a draw
        // to it does.
        let window_bound = c.gl.flip_height().is_some() || c.gl.read_flip_height().is_some();
        if c.is_lost() || (swap.is_none() && !window_bound) {
            return None;
        }
        let w = c.window.as_ref()?;
        if !matches!(w.kind, WindowKind::Wayland(_)) || w.frame.is_some() {
            return None;
        }
        let call = if swap.is_some() { "eglSwapBuffers" } else { c.call };
        self.refresh_held_window(dev, r.handle, call);
        self.contexts.get(&r.handle)?.window.as_ref().map(|w| w.lease)
    }

    /// Under the lock, after `_kandelo_wlegl_prepare_present` returned
    /// without it: the front becomes the frame of the window `lease`, if
    /// the calling thread's context still holds that window with no frame
    /// and the front belongs to the window's current allocation. Otherwise
    /// it is dropped (`_kandelo_wlegl_finish(lease, 0)`), and a front of
    /// another allocation (a resize the driver had not seen) makes the
    /// next reservation re-read the anchor.
    ///
    /// Returns whether a second reservation may succeed where this one did
    /// not: after a front of another allocation, or a failed prepare, both
    /// of which another thread's resize between the two halves causes
    /// (Task 10 review M2). A failure is reported only when `last`.
    pub(crate) fn install_wayland_frame(
        &mut self,
        dev: &mut impl Device,
        r: ContextRef,
        lease: usize,
        front: core::result::Result<native::WlEglFrame, i32>,
        last: bool,
    ) -> bool {
        let held = self
            .context_mut(r)
            .and_then(|c| c.window.as_mut())
            .filter(|w| w.lease == lease && w.frame.is_none() && matches!(w.kind, WindowKind::Wayland(_)));
        match (held, front) {
            (Some(w), Ok(front)) => {
                let WindowKind::Wayland(wl) = &mut w.kind else { unreachable!("filtered") };
                if front.fd == w.alias && (front.width, front.height) == (wl.width, wl.height) {
                    w.frame = Some(front.handle);
                    false
                } else {
                    wl.epoch = None;
                    dev.wlegl_finish(lease, false);
                    true
                }
            }
            (None, Ok(_)) => {
                dev.wlegl_finish(lease, false);
                false
            }
            (Some(_), Err(_)) if !last => true,
            (Some(w), Err(errno)) => {
                if !w.reported {
                    w.reported = true;
                    crate::diag(format_args!("Wayland window frame unavailable: {}", crate::Errno(-errno)));
                }
                false
            }
            (None, Err(_)) => false,
        }
    }

    /// Re-reads the anchor of the window `context` holds (`refresh_anchor`)
    /// and, if it changed, replaces the window's executor surface in every
    /// context and gives the context's GL state the new size.
    fn refresh_held_window(&mut self, dev: &mut impl Device, context: usize, call: &'static str) {
        let Some(c) = self.contexts.get_mut(&context) else { return };
        let Some(mut w) = c.window.take() else { return };
        let surface = c.surface;
        if let Some((width, height)) = refresh_anchor(dev, &mut w) {
            if let Some(s) = self.surfaces.get_mut(&surface) {
                s.width = width as EGLint;
                s.height = height as EGLint;
            }
            self.unregister_window(dev, &mut w, Some(context), call);
            let info = self.surfaces.get(&surface).map(super::Surface::info);
            let c = self.contexts.get_mut(&context).expect("live");
            let (name, (depth_bits, stencil_bits), samples) = (w.name, w.depth_stencil, w.samples);
            c.push_bo(
                dev,
                call,
                |anchor| Command::SurfaceBo { surface: name, anchor, depth_bits, stencil_bits, samples },
                (w.alias, w.anchor),
                KGPU_ACCESS_READ,
            );
            w.registered.push(context);
            c.bound_name = 0;
            c.bind_name(dev, call, name);
            c.gl.bind_surface(info);
            c.gl.set_window(Some(height as i32));
            c.sync_gl(dev, call);
        }
        self.contexts.get_mut(&context).expect("live").window = Some(w);
    }

    /// A window's anchor changed: each context that registered it drops
    /// its executor surface (`keep` re-registers at once; the others when
    /// they next bind the window), and no context has a frame attached.
    fn unregister_window(&mut self, dev: &mut impl Device, w: &mut Window, keep: Option<usize>, call: &'static str) {
        for context in core::mem::take(&mut w.registered) {
            let Some(c) = self.contexts.get_mut(&context) else { continue };
            if c.deleted && c.thread.is_none() {
                continue;
            }
            c.push(dev, call, Command::SurfaceDestroy { surface: w.name });
            if c.bound_name == w.name {
                c.bound_name = 0;
            }
            if Some(context) != keep {
                c.storage_count -= 1;
            }
        }
        w.color_in.clear();
    }
}

/// If libwayland-egl resized the window since its anchor was last read (a
/// retarget), reads its idle back again (`_kandelo_wlegl_prepare`, then
/// `_kandelo_wlegl_finish(lease, 0)` to end that metadata frame). Returns the
/// new size if the anchor changed. GBM windows never change.
fn refresh_anchor(dev: &mut impl Device, w: &mut Window) -> Option<(u32, u32)> {
    let Window { kind, lease, alias, anchor, .. } = w;
    let WindowKind::Wayland(wl) = kind else { return None };
    let epoch = native::retarget_epoch();
    if wl.epoch == Some(epoch) {
        return None;
    }
    // A failed read (another thread mid-resize) keeps the old anchor and
    // retries at the next use.
    let back = dev.wlegl_prepare(*lease).ok()?;
    dev.wlegl_finish(*lease, false);
    wl.epoch = Some(epoch);
    if (back.fd, back.handle, back.width, back.height) == (*alias, *anchor, wl.width, wl.height) {
        return None;
    }
    *alias = back.fd;
    *anchor = back.handle;
    wl.width = back.width;
    wl.height = back.height;
    Some((back.width, back.height))
}

/// Before a GL call that may need the draw target's color buffer: if the
/// calling thread's current surface is a Wayland window with no frame,
/// reserves one without the driver lock (`_kandelo_wlegl_prepare_present`,
/// which may dispatch until the compositor releases a front), then
/// installs it under the lock, where the call attaches it. One
/// thread-local read on every other surface.
pub fn reserve_present<G: Gpu>(g: &mut G) {
    reserve(g, None);
}

fn reserve<G: Gpu>(g: &mut G, swap: Option<usize>) {
    if !thread::current_is_wayland() {
        return;
    }
    let Some((_, r)) = super::current() else { return };
    // A resize on another thread between the two halves gives a front of
    // the new allocation or a refused prepare; the second attempt re-reads
    // the anchor first (`wayland_frame_wanted`), so the command is not
    // dropped (Task 10 review M2).
    for attempt in 0..2 {
        let Some(lease) = g.locked(|drv, dev| drv.wayland_frame_wanted(dev, r, swap)) else { return };
        let front = g.unlocked(|dev| dev.wlegl_prepare_present(lease));
        let last = attempt == 1;
        if !gles::call(g, |drv, dev| drv.install_wayland_frame(dev, r, lease, front, last)) {
            return;
        }
    }
}

/// `eglSwapBuffers` through `g`: the window throttle (G11) waits without
/// the driver lock for the swap two before. On Wayland, the wait for the
/// previous frame callback (interval 1) and the frame's reservation also
/// run without it. Then the swap runs under it. A failed throttle wait is
/// left to the swap's own submission to report.
pub fn swap_buffers<G: Gpu>(g: &mut G, dpy: usize, surface: usize) -> EGLBoolean {
    if let Some((kgpu, seqno)) = g.locked(|drv, _| drv.swap_throttle(dpy, surface))
        && g.wait(kgpu, seqno).is_ok()
    {
        g.locked(|drv, _| drv.retire_throttled(kgpu, seqno));
    }
    if thread::current_is_wayland() {
        if let Some((frames, callback)) = g.locked(|drv, _| drv.take_frame_wait(dpy, surface))
            && let Err(errno) = g.unlocked(|dev| dev.wl_frame_wait(&frames, callback))
        {
            crate::diag(format_args!("eglSwapBuffers: waiting for the frame callback failed: {}", crate::Errno(-errno)));
        }
        reserve(g, Some(surface));
    }
    gles::call_egl(g, |drv, dev| drv.swap_buffers(dev, dpy, surface))
}

/// The configs a window surface can take, for the tests: a GBM display's.
#[cfg(test)]
pub(crate) fn window_config(id: EGLint) -> usize {
    config_handle(super::config::WINDOW_CONFIGS.iter().find(|c| c.id() == id).expect("a window config").key())
}

/// A Wayland display's config `id`, for the tests.
#[cfg(test)]
pub(crate) fn wayland_config(id: EGLint) -> usize {
    config_handle(super::config::WAYLAND_CONFIGS.iter().find(|c| c.id() == id).expect("a Wayland config").key())
}
