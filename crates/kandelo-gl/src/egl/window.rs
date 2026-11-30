//! EGL window surfaces on GBM (EGL 1.5 §3.5.1, EGL_KHR_platform_gbm; Rust
//! GPU slice 5 Task 9, rulings G9, G11 and G12).
//!
//! Ownership: a window surface holds libgbm's window lease
//! (`_wpk_gbm_window_acquire`) from its creation until it is destroyed and
//! no longer current, and releases it through a retirement capsule
//! (`native::request_release`, swept without the lock). The acquire's back frame is the window's
//! anchor: never rendered to, it is the window's identity, which keys its
//! depth and stencil in the executor (`SurfaceBo`), and binding the window
//! lists it READ. Each frame's color buffer is a free GPU slot of the
//! window's GBM ring, reserved by `_wpk_gbm_window_prepare` at the frame's
//! first command that needs the color buffer (a draw, clear, read or copy
//! with the window bound, or the swap itself), and attached with
//! `SurfaceColor`; the driver renders straight into it, y-flipped (the
//! lowering in `gles`), and the swap hands it over with
//! `_wpk_gbm_window_finish(lease, 1)`. Nothing is copied.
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
//! submission; then `_wpk_gbm_window_finish(lease, 1)`, or 0 if the
//! submission failed. `EGL_SWAP_BEHAVIOR` is `EGL_BUFFER_DESTROYED`, and
//! the swap interval is stored with no effect, as on Mesa's GBM platform.

use super::native::{self, EBUSY, GbmRetirement};
use super::*;
use crate::gles::{self, Gpu};
use crate::kgpu::{Device, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE};
use alloc::vec::Vec;
use kgpu_stream::{Command, SURFACE_COLOR_NONE};

/// `GBM_BO_USE_CURSOR`, `GBM_BO_USE_WRITE` and `GBM_BO_USE_LINEAR`: flags
/// that make libgbm's prepare allocate a CPU-tier front
/// (`libgbm_stub.c` `_wpk_gbm_window_prepare`), which a kgpu window cannot
/// render into (G12, review I8).
pub const GBM_BO_USE_CURSOR: u32 = 1 << 1;
pub const GBM_BO_USE_WRITE: u32 = 1 << 3;
pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;
const CPU_FRONT_FLAGS: u32 = GBM_BO_USE_CURSOR | GBM_BO_USE_WRITE | GBM_BO_USE_LINEAR;

const EINVAL: i32 = 22;
const EOPNOTSUPP: i32 = 95;

/// A window surface's lease and frame state.
pub(crate) struct Window {
    pub(crate) name: u32,
    pub(crate) lease: usize,
    /// Its node in the process-global capsule list (`native`), by
    /// address.
    pub(crate) capsule: usize,
    /// The display's alias of the device's DRM file, which lists the
    /// window's BOs.
    pub(crate) alias: i32,
    /// The idle back frame's handle (G9).
    pub(crate) anchor: u32,
    pub(crate) depth_stencil: (u8, u8),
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

    /// Reserves the current window's frame, if it has none, and attaches
    /// it in this context's executor. True with no window.
    pub(crate) fn reserve_frame(&mut self, dev: &mut impl Device, call: &'static str) -> bool {
        let handle = self.handle;
        let Some(w) = self.window.as_mut() else { return true };
        let frame = match w.frame {
            Some(frame) => frame,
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
    /// GBM display the window is a `gbm_surface`.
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
            self.create_gbm_window(dev, dpy, config, window, attribs)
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
        let display = self.gbm_display(dpy).expect("an initialized GBM display");
        let (alias, device_fd) = (display.alias.expect("initialized with an alias"), display.device_fd);
        let handle = next_handle(&mut self.next_surface, TAG_SURFACE)?;
        let (lease, anchor) = dev.gbm_window_acquire(window).map_err(|errno| match errno {
            // A surface another EGL surface holds (§3.5.1), or no free slot.
            EBUSY => EGL_BAD_ALLOC,
            EOPNOTSUPP => EGL_BAD_MATCH,
            EINVAL => EGL_BAD_NATIVE_WINDOW,
            _ => EGL_BAD_NATIVE_WINDOW,
        })?;
        let capsule = native::capsule_for(lease) as usize;
        // Its frames must name BOs of this display's device file.
        if anchor.fd != device_fd {
            native::request_release(capsule as *mut GbmRetirement);
            return Err(EGL_BAD_NATIVE_WINDOW);
        }
        let depth_stencil = config.depth_stencil();
        let mut s = super::Surface::new(handle, dpy, config, meta.width as EGLint, meta.height as EGLint);
        s.window = Some(Window {
            name: s.name(),
            lease,
            capsule,
            alias,
            anchor: anchor.handle,
            depth_stencil,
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
        let c = self.contexts.get_mut(&context).expect("live");
        if !w.registered.contains(&context) {
            w.registered.push(context);
            c.storage_count += 1;
            let (name, (depth_bits, stencil_bits)) = (w.name, w.depth_stencil);
            c.push_bo(
                dev,
                "eglMakeCurrent",
                |anchor| Command::SurfaceBo { surface: name, anchor, depth_bits, stencil_bits },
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
        if w.frame.is_some() {
            dev.gbm_window_finish(w.lease, false);
        }
        // The release itself runs once the lock is released (Task 9
        // review M4): libgbm may destroy the ring's BOs, whose user-data
        // callbacks may call EGL.
        native::request_release(w.capsule as *mut GbmRetirement);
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
        for i in 0..self.gbm_displays.len() {
            let dpy = GBM_DISPLAY_BASE + i;
            let in_use = self.surfaces.values().any(|s| s.display == dpy);
            let d = &mut self.gbm_displays[i];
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
        let c = self.contexts.get_mut(&context).expect("current");
        if c.lost {
            return Err(EGL_CONTEXT_LOST);
        }
        if !c.reserve_frame(dev, CALL) {
            // Review focus 2: every slot is locked or in flight; only this
            // program's frame fails.
            return Err(EGL_BAD_ALLOC);
        }
        let w = c.window.as_ref().expect("a window context");
        let (name, lease) = (w.name, w.lease);
        let others: Vec<usize> = w.color_in.iter().copied().filter(|&o| o != context).collect();
        // Ruling F19: the frame is detached before it is handed over.
        c.push(dev, CALL, Command::SurfaceColor { surface: name, buffer: SURFACE_COLOR_NONE });
        let flushed = c.flush(dev, CALL);
        let kgpu = c.kgpu;
        dev.gbm_window_finish(lease, matches!(flushed, Ok(Some(_))));
        let w = c.window.as_mut().expect("a window context");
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
            Ok(_) => Ok(EGL_TRUE as EGLBoolean),
            Err(()) => Err(EGL_CONTEXT_LOST),
        }
    }
}

/// `eglSwapBuffers` through `g`: the window throttle (G11) waits without
/// the driver lock for the swap two before; then the swap runs under it.
/// A failed throttle wait is left to the swap's own submission to report.
pub fn swap_buffers<G: Gpu>(g: &mut G, dpy: usize, surface: usize) -> EGLBoolean {
    if let Some((kgpu, seqno)) = g.locked(|drv, _| drv.swap_throttle(dpy, surface))
        && g.wait(kgpu, seqno).is_ok()
    {
        g.locked(|drv, _| drv.retire_throttled(kgpu, seqno));
    }
    gles::call(g, |drv, dev| drv.swap_buffers(dev, dpy, surface))
}

/// The configs a window surface can take, for the tests.
#[cfg(test)]
pub(crate) fn window_config(id: EGLint) -> usize {
    config_handle(super::config::WINDOW_CONFIGS.iter().find(|c| c.id() == id).expect("a window config").key())
}
