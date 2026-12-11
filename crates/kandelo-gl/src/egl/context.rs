//! OpenGL ES 2.0 contexts and binding (EGL 1.5 §3.7, §3.10, §3.12).
//!
//! Ownership: each EGL context owns one kgpu context, created by
//! `eglCreateContext` and destroyed once the EGL context is destroyed and no
//! longer current. The context's command stream is queued in process and
//! submitted, without waiting, when the context is flushed: when
//! `eglMakeCurrent` releases it, on `eglSwapBuffers` and `eglWaitClient`,
//! and when a surface's storage is released while the context is not
//! current. The stream is the context's `gles::CommandBuffer`, and its GL
//! state is `gles::State`.

use super::config;
use super::surface::Storage;
use super::*;
use crate::gles::{self, CommandBuffer, state::Api};
use crate::kgpu::Device;
use alloc::vec::Vec;
use kgpu_stream::Command;

/// The most surfaces one kgpu context may hold; the executor's
/// `MAX_SURFACES_PER_CONTEXT` (`crates/gpu-executor/src/lib.rs`), which
/// faults a context that creates more. A test pins the two together.
pub const MAX_SURFACES_PER_CONTEXT: usize = 64;

const EACCES: i32 = 13;
const EIO: i32 = 5;
const ENODEV: i32 = 19;
const ENOTSUP: i32 = 95;
const ENOMEM: i32 = 12;
const ENOSPC: i32 = 28;
const EPROTO: i32 = 71;

pub struct Context {
    pub(crate) handle: usize,
    /// The display it was created on.
    pub(crate) display: usize,
    pub(crate) kgpu: u32,
    /// The config's key (`config::by_key`), or `None` for
    /// `EGL_NO_CONFIG_KHR`.
    pub(crate) config_id: Option<EGLint>,
    /// Lost: every later submission is refused. It still binds: a program
    /// learns of the reset from `glGetGraphicsResetStatus*` on the current
    /// context, and a bind makes no kgpu call, so binding can and must
    /// succeed (slice 7 J5, where wlroots binds its context at every render
    /// pass). `eglSwapBuffers` still fails with `EGL_CONTEXT_LOST`: a swap
    /// promises a posted frame, which a lost context cannot produce, and
    /// that error tells a client without robustness to rebuild (slice 5).
    /// A device reset is treated as EGL 1.5's power management event for
    /// swap and create (§3.7.3, §3.10.1).
    pub(crate) lost: bool,
    /// Marked by `eglDestroyContext` or `eglTerminate`.
    pub(crate) deleted: bool,
    /// The thread it is current to, by `thread::id`.
    pub(crate) thread: Option<u32>,
    /// Its draw and read surface while current (`EGL_NO_SURFACE` = 0).
    pub(crate) surface: usize,
    /// Made current at least once (EGL 1.5 §3.7.3's "first time").
    pub(crate) made_current: bool,
    /// The surface name the executor has bound in this context.
    pub(crate) bound_name: u32,
    /// Surfaces whose storage this context holds, windows it registered
    /// included.
    pub(crate) storage_count: usize,
    /// The current window surface's lease and frame state, while that
    /// window is its draw surface (`window`).
    pub(crate) window: Option<super::window::Window>,
    /// The records queued for the next submission.
    pub(crate) cmds: CommandBuffer,
    /// The names of its executor image table (stream version 19,
    /// `egl::image`).
    pub(crate) image_names: gles::state::ExecNames,
    /// The OpenGL ES state, errors included.
    pub(crate) gl: gles::State,
    /// The entry point that last queued or flushed work, which names the
    /// retiring-list poll its submission triggers (`gles::with_context`).
    pub(crate) call: &'static str,
}

impl Context {
    pub fn kgpu_context(&self) -> u32 {
        self.kgpu
    }

    /// Its draw (= read) surface handle while current, or 0.
    pub fn surface(&self) -> usize {
        self.surface
    }

    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// The context's OpenGL ES state.
    pub fn gl(&self) -> &gles::State {
        &self.gl
    }

    /// Queues `command`. A lost context queues nothing, and a failed
    /// submission on the way (a full stream) loses the context.
    pub(crate) fn push(&mut self, dev: &mut impl Device, call: &'static str, command: Command) {
        self.call = call;
        if self.lost {
            return;
        }
        if let Err(errno) = self.cmds.record(dev, command) {
            self.fail(dev, call, "submit", errno);
        }
    }

    /// Queues the record `command` builds from the buffer table index of a
    /// BO entry (`CommandBuffer::record_bo`); as `push` otherwise.
    pub(crate) fn push_bo(
        &mut self,
        dev: &mut impl Device,
        call: &'static str,
        command: impl FnOnce(u32) -> Command,
        bo: (i32, u32),
        access: u32,
    ) {
        self.call = call;
        if self.lost {
            return;
        }
        if let Err(errno) = self.cmds.record_bo(dev, command, bo, access) {
            self.fail(dev, call, "submit", errno);
        }
    }

    /// Queues the upload record `command` builds from its source's buffer
    /// index and byte offset there, with `staging` as its source
    /// (`CommandBuffer::record_upload`); as `push` otherwise.
    pub(crate) fn push_upload(
        &mut self,
        dev: &mut impl Device,
        call: &'static str,
        command: impl Fn(u32, u32) -> Command,
        staging: Vec<u8>,
    ) {
        self.call = call;
        if self.lost {
            return;
        }
        if let Err(errno) = self.cmds.record_upload(dev, command, staging) {
            self.fail(dev, call, "submit", errno);
        }
    }

    /// Queues a `ProgramCreate` from its three staging copies
    /// (`CommandBuffer::record_program`); as `push_upload` otherwise.
    pub(crate) fn push_program(
        &mut self,
        dev: &mut impl Device,
        call: &'static str,
        command: impl Fn([u32; 3]) -> Command,
        staging: [Vec<u8>; 3],
    ) {
        self.call = call;
        if self.lost {
            return;
        }
        if let Err(errno) = self.cmds.record_program(dev, command, staging) {
            self.fail(dev, call, "submit", errno);
        }
    }

    /// A staging copy `alloc` makes in the driver's heap. If it cannot be
    /// allocated, the held submissions that have retired are released
    /// (`CommandBuffer::reclaim_all`, zero-timeout polls) and it is tried
    /// once more; then `GL_OUT_OF_MEMORY` (GLES 2.0.25 §2.5).
    pub(crate) fn stage(
        &mut self,
        dev: &mut impl Device,
        mut alloc: impl FnMut() -> Option<Vec<u8>>,
    ) -> core::result::Result<Vec<u8>, gles::GLenum> {
        if let Some(bytes) = alloc() {
            return Ok(bytes);
        }
        self.cmds.reclaim_all(dev);
        alloc().ok_or(gles::GL_OUT_OF_MEMORY)
    }

    /// Queues what brings the executor's viewport and clear color to the GL
    /// state, if a surface is bound.
    pub(crate) fn sync_gl(&mut self, dev: &mut impl Device, call: &'static str) {
        for command in self.gl.sync().into_iter().flatten() {
            self.push(dev, call, command);
        }
    }

    /// Reports a kgpu failure once and marks the context lost. `-EIO` is the
    /// kernel's answer for a lost context: the one status call (ruling G6)
    /// then names the executor's errno, and its reset class becomes what
    /// `glGetGraphicsResetStatusEXT` reports. Anything else is a driver
    /// defect, never swallowed; no device reset caused it, so its reset
    /// is unknown.
    pub(crate) fn fail(&mut self, dev: &mut impl Device, call: &str, op: &str, errno: i32) {
        if !self.lost {
            let reset = if errno == -EIO {
                report_context_lost(dev, call, self.kgpu)
            } else {
                report_kgpu_failure(call, op, errno);
                crate::kgpu::KGPU_RESET_UNKNOWN
            };
            self.gl.note_reset(reset);
            // The executor faults a context when the platform refuses a
            // program the driver emitted, and the GPU worker's console
            // then holds the platform's reason under the kgpu name; the
            // kernel reports every loss as EIO, so a loss while a program
            // the GPU has not been seen to take is pending names it.
            if (errno == -EIO || errno == -EPROTO)
                && let Some((gl, kgpu)) = self.gl.programs().last_sent()
            {
                crate::diag(format_args!(
                    "{call}: if the GPU worker refused a program, it is GL program {gl} (kgpu program {kgpu}), \
                     the last sent; its console holds WebGL's info log"
                ));
            }
        }
        self.lost = true;
    }

    /// Submits the queued commands without waiting and returns the
    /// submission's sequence number, `None` if nothing was queued. `Err`
    /// means the context is lost (now or before); its queue is discarded.
    pub fn flush(&mut self, dev: &mut impl Device, call: &'static str) -> core::result::Result<Option<u64>, ()> {
        self.call = call;
        if self.lost {
            self.cmds.discard();
            return Err(());
        }
        self.cmds.flush(dev).map_err(|errno| self.fail(dev, call, "submit", errno))
    }

    /// A wait or poll on submission `seqno` succeeded: the streams of every
    /// submission up to it are released, and once the last one retired
    /// every program it sent is known to have been taken by the GPU.
    pub(crate) fn note_retired(&mut self, seqno: u64) {
        self.cmds.retire(seqno);
        if self.cmds.last_seqno() == Some(seqno) {
            let submissions = self.cmds.submissions();
            self.gl.programs().confirm_sent(submissions);
        }
    }

    pub(crate) fn bind_name(&mut self, dev: &mut impl Device, call: &'static str, name: u32) {
        if self.bound_name != name {
            self.push(dev, call, Command::SurfaceBind { surface: name });
            self.bound_name = name;
        }
    }
}

/// Destroys kgpu context `kgpu`. A lost context is already gone from the
/// executor; the kernel still holds its id until destroyed.
pub(crate) fn destroy_kgpu(dev: &mut impl Device, call: &str, kgpu: u32) {
    if let Err(errno) = dev.context_destroy(kgpu) {
        crate::diag(format_args!("{call}: kgpu context destroy failed: {}", crate::Errno(errno)));
    }
}

/// What the executor's errno means for a lost context, as the loss
/// diagnostic says it.
fn loss_meaning(errno: i32) -> &'static str {
    match -errno {
        EPROTO => "driver defect",
        ENOMEM => "out of GPU memory",
        ENOTSUP => "renderer below limits or missing a required WebGL 2 extension",
        EIO => "renderer lost or device reset",
        EACCES => "unlisted BO (driver defect)",
        _ => "unexpected executor error",
    }
}

/// The context's kgpu waits answered `-EIO`: ask the kernel once why
/// (`KGPU2_OP_CONTEXT_STATUS`), write the one diagnostic naming the
/// executor's errno, and return the reset class.
pub(crate) fn report_context_lost(dev: &mut impl Device, call: &str, kgpu: u32) -> u32 {
    match dev.status(kgpu) {
        Ok((errno, reset)) if errno < 0 => {
            crate::diag(format_args!("{call}: GPU context lost: {} ({})", crate::Errno(errno), loss_meaning(errno)));
            reset
        }
        // Lost to the driver, live to the kernel: it cannot say why.
        Ok(_) => {
            crate::diag(format_args!("{call}: GPU context lost"));
            crate::kgpu::KGPU_RESET_UNKNOWN
        }
        Err(e) => {
            crate::diag(format_args!("{call}: GPU context lost (status unavailable: {})", crate::Errno(e)));
            crate::kgpu::KGPU_RESET_UNKNOWN
        }
    }
}

/// Writes the one diagnostic line for a kgpu error on a context: `-EIO` is
/// the renderer's loss; anything else names the operation and the errno.
pub(crate) fn report_kgpu_failure(call: &str, op: &str, errno: i32) {
    if errno == -EIO {
        crate::diag(format_args!("{call}: GPU context lost"));
    } else {
        crate::diag(format_args!("{call}: kgpu {op} failed: {}", crate::Errno(errno)));
    }
}

/// What `eglCreateContext`'s robustness attributes asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Robustness {
    /// Robust buffer access (`EGL_CONTEXT_OPENGL_ROBUST_ACCESS[_EXT]`).
    pub robust_access: bool,
    /// `EGL_LOSE_CONTEXT_ON_RESET` rather than the default
    /// `EGL_NO_RESET_NOTIFICATION`.
    pub lose_context_on_reset: bool,
}

/// The `eglCreateContext` attributes, validated for an OpenGL ES context:
/// the API version asked for and the robustness choices.
fn parse_context_attribs(list: &[EGLint]) -> Result<(Api, Robustness)> {
    let (mut major, mut minor) = (1, 0);
    let mut robustness = Robustness { robust_access: false, lose_context_on_reset: false };
    for pair in attrib_pairs(list) {
        let (attribute, value) = pair?;
        match attribute {
            EGL_CONTEXT_MAJOR_VERSION => major = value,
            EGL_CONTEXT_MINOR_VERSION => minor = value,
            EGL_CONTEXT_OPENGL_DEBUG => {
                // §3.7.1.3: no extra debug functionality; not a failure.
                if value != EGL_TRUE && value != EGL_FALSE {
                    return Err(EGL_BAD_ATTRIBUTE);
                }
            }
            // EGL_KHR_create_context's flags, which EGL 1.5 split into the
            // attributes above. For an OpenGL ES context the extension
            // supports the debug bit, which asks for nothing this driver
            // lacks, and the robust access bit, with
            // EGL_EXT_create_context_robustness; forward compatibility is
            // OpenGL's only, and any other bit is undefined.
            EGL_CONTEXT_FLAGS_KHR => {
                let known = EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR | EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR;
                if value & !known != 0 {
                    return Err(EGL_BAD_ATTRIBUTE);
                }
                if value & EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR != 0 {
                    robustness.robust_access = true;
                }
            }
            // EGL 1.5 §3.7.1.5 and EGL_EXT_create_context_robustness:
            // robust access is always granted. WebGL 2 never reads out of
            // range, but it may refuse an out-of-range draw, which would
            // fault the context; so the driver keeps every such read from
            // reaching it. A draw past an array's buffer is skipped,
            // indices past the element buffer are GL_INVALID_OPERATION,
            // and glReadnPixelsEXT and glGetnUniform*vEXT bound their
            // writes by the caller's size (pinned by
            // `robust_access_out_of_range_draws_never_reach_webgl`,
            // `readn_pixels_bounds_buf_size` and
            // `getn_uniform_bounds_buf_size`).
            EGL_CONTEXT_OPENGL_ROBUST_ACCESS | EGL_CONTEXT_OPENGL_ROBUST_ACCESS_EXT => {
                if value != EGL_TRUE && value != EGL_FALSE {
                    return Err(EGL_BAD_ATTRIBUTE);
                }
                robustness.robust_access = value == EGL_TRUE;
            }
            EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY | EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT => {
                if value != EGL_NO_RESET_NOTIFICATION && value != EGL_LOSE_CONTEXT_ON_RESET {
                    return Err(EGL_BAD_ATTRIBUTE);
                }
                robustness.lose_context_on_reset = value == EGL_LOSE_CONTEXT_ON_RESET;
            }
            // OpenGL-only attributes (§3.7.1.2, §3.7.1.4), and anything
            // else, are not supported for an OpenGL ES context.
            _ => return Err(EGL_BAD_ATTRIBUTE),
        }
    }
    // ES 1.x is unsupported (and the default, 1.0); 2.0 and 3.0 are the
    // only defined 2.x and 3.x versions this driver implements (ES 3.1's
    // compute and later features have no WebGL 2 counterpart).
    let api = match (major, minor) {
        (2, 0) => Api::Es2,
        (3, 0) => Api::Es3,
        _ => return Err(EGL_BAD_MATCH),
    };
    Ok((api, robustness))
}

impl Driver {
    /// The live context `handle` names on display `dpy`
    /// (`EGL_BAD_CONTEXT` otherwise).
    pub(crate) fn live_context(&self, dpy: usize, handle: usize) -> Result<&Context> {
        self.contexts.get(&handle).filter(|c| !c.deleted && c.display == dpy).ok_or(EGL_BAD_CONTEXT)
    }

    /// `eglCreateContext`. Its one kgpu call creates the context's kgpu
    /// context.
    pub fn create_context(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        config: usize,
        share: usize,
        attribs: &[EGLint],
    ) -> usize {
        let result = self.initialized_display(dpy).and_then(|()| {
            if thread::api() != EGL_OPENGL_ES_API as EGLenum {
                return Err(EGL_BAD_MATCH);
            }
            // EGL_KHR_no_config_context: EGL_NO_CONFIG_KHR is a context
            // compatible with every surface.
            let config = match config {
                NO_HANDLE => None,
                handle => Some(self.config_on(dpy, handle)?),
            };
            if share != NO_HANDLE {
                self.live_context(dpy, share)?;
                // Plan scope S5: share groups arrive in slice 3.
                return Err(EGL_BAD_MATCH);
            }
            let (api, robustness) = parse_context_attribs(attribs)?;
            let needed = match api {
                Api::Es2 => EGL_OPENGL_ES2_BIT,
                Api::Es3 => EGL_OPENGL_ES3_BIT,
            };
            // A renderer below ES 3.0's limits makes ES 2.0 contexts only,
            // with a config or without one (EGL 1.5 §3.7.1.1).
            let apis = config.map_or(self.apis(), |c| c.get_for(EGL_RENDERABLE_TYPE, self.apis()).unwrap_or(0));
            if apis & needed == 0 {
                return Err(EGL_BAD_MATCH);
            }
            let handle = next_handle(&mut self.next_context, TAG_CONTEXT)?;
            let kgpu = dev.context_create().map_err(|errno| {
                // Every kgpu error is reported (plan ruling S8); the EGL
                // error says what the program can do about it.
                report_kgpu_failure("eglCreateContext", "context create", errno);
                match -errno {
                    // The kernel's context limit or memory: out of resources.
                    ENOSPC | ENOMEM => EGL_BAD_ALLOC,
                    // The renderer went away after initialization (a device
                    // reset): a power-management-like event (EGL 1.5 §2.7).
                    EIO | ENODEV => EGL_CONTEXT_LOST,
                    _ => EGL_BAD_ALLOC,
                }
            })?;
            self.contexts.insert(handle, Context {
                handle,
                display: dpy,
                kgpu,
                config_id: config.map(|c| c.key()),
                lost: false,
                deleted: false,
                thread: None,
                surface: NO_HANDLE,
                made_current: false,
                bound_name: 0,
                storage_count: 0,
                window: None,
                cmds: CommandBuffer::new(kgpu),
                image_names: gles::state::ExecNames::new(kgpu_stream::img::MAX_IMAGES),
                gl: gles::State::with_robustness(api, robustness.robust_access, robustness.lose_context_on_reset),
                call: "eglCreateContext",
            });
            Ok(handle)
        });
        thread::report(result, NO_HANDLE)
    }

    /// `eglDestroyContext`. A context current to some thread is only marked;
    /// its kgpu context is destroyed once it is released (§3.7.2).
    pub fn destroy_context(&mut self, dev: &mut impl Device, dpy: usize, context: usize) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.live_context(dpy, context)?;
            self.contexts.get_mut(&context).expect("live").deleted = true;
            self.reap(dev, "eglDestroyContext");
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglQueryContext`. It makes no kgpu call.
    pub fn query_context(&mut self, dpy: usize, context: usize, attribute: EGLint, value: Option<&mut EGLint>) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            let c = self.live_context(dpy, context)?;
            let v = match attribute {
                // EGL_KHR_no_config_context: such a context reports 0.
                EGL_CONFIG_ID => c.config_id.and_then(config::by_key).map_or(0, |c| c.id()),
                EGL_CONTEXT_CLIENT_TYPE => EGL_OPENGL_ES_API,
                EGL_CONTEXT_CLIENT_VERSION => match c.gl.api() {
                    Api::Es2 => 2,
                    Api::Es3 => 3,
                },
                // §3.7.4: EGL_BACK_BUFFER bound to a pbuffer, else EGL_NONE.
                EGL_RENDER_BUFFER if c.thread.is_some() && c.surface != NO_HANDLE => EGL_BACK_BUFFER,
                EGL_RENDER_BUFFER => EGL_NONE,
                _ => return Err(EGL_BAD_ATTRIBUTE),
            };
            *value.ok_or(EGL_BAD_PARAMETER)? = v;
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglMakeCurrent`.
    pub fn make_current(&mut self, dev: &mut impl Device, dpy: usize, draw: usize, read: usize, context: usize) -> EGLBoolean {
        let result = self.make_current_inner(dev, dpy, draw, read, context);
        self.poll_retiring(dev, "eglMakeCurrent");
        thread::report(result.map(|()| EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
    }

    fn make_current_inner(&mut self, dev: &mut impl Device, dpy: usize, draw: usize, read: usize, context: usize) -> Result<()> {
        let initialized = self.display_initialized(dpy).ok_or(EGL_BAD_DISPLAY)?;
        if context == NO_HANDLE {
            // §3.7.3: releasing is the one call an uninitialized display
            // accepts.
            if draw != NO_HANDLE || read != NO_HANDLE {
                return Err(EGL_BAD_MATCH);
            }
            self.release_current(dev, "eglMakeCurrent");
            return Ok(());
        }
        if !initialized {
            return Err(EGL_NOT_INITIALIZED);
        }
        let me = thread::id();
        let c = self.live_context(dpy, context)?;
        for s in [draw, read] {
            if s != NO_HANDLE {
                self.live_surface(dpy, s)?;
            }
        }
        if (draw == NO_HANDLE) != (read == NO_HANDLE) {
            return Err(EGL_BAD_MATCH);
        }
        // Skeleton limit: one surface for both drawing and reading.
        if draw != read {
            return Err(EGL_BAD_MATCH);
        }
        if c.thread.is_some_and(|t| t != me) {
            return Err(EGL_BAD_ACCESS);
        }
        // A lost context binds, so its reset can be queried (`lost`); it
        // makes no kgpu call and claims no surface storage it cannot hold.
        let lost = c.lost;
        let config_id = c.config_id;
        let previous = self.current();
        if previous.is_some_and(|p| p.context == context && p.surface == draw) {
            return Ok(());
        }
        let mut create = None;
        if draw != NO_HANDLE {
            let s = self.live_surface(dpy, draw)?;
            if s.thread.is_some_and(|t| t != me) {
                return Err(EGL_BAD_ACCESS);
            }
            if config_id.is_some_and(|id| id != s.config_id) {
                return Err(EGL_BAD_MATCH);
            }
            // A window may be current with any context; it registers in
            // each (`window::lend_window`), which needs room for it.
            let storage = if s.is_window {
                if self.contexts[&context].storage_count >= MAX_SURFACES_PER_CONTEXT
                    && !s.window.as_ref().is_some_and(|w| w.registered.contains(&context))
                {
                    return Err(EGL_BAD_ALLOC);
                }
                Storage::In(context)
            } else {
                s.storage
            };
            match storage {
                Storage::In(owner) if owner == context => {}
                Storage::In(_) => {
                    crate::diag(format_args!(
                        "eglMakeCurrent: surface {draw:#x} is bound to another context's GPU storage; \
                         sharing a surface between contexts is not implemented yet"
                    ));
                    return Err(EGL_BAD_MATCH);
                }
                Storage::Lost => {
                    crate::diag(format_args!(
                        "eglMakeCurrent: surface {draw:#x} lost its GPU storage with its destroyed context; \
                         moving a surface to another context is not implemented yet"
                    ));
                    return Err(EGL_BAD_MATCH);
                }
                Storage::None if lost => {}
                Storage::None => {
                    if self.contexts[&context].storage_count >= MAX_SURFACES_PER_CONTEXT {
                        return Err(EGL_BAD_ALLOC);
                    }
                    create = Some((s.name(), s.storage_size(), s.depth_stencil(), s.surface_format()));
                }
            }
        }

        // Every check passed; from here the call succeeds.
        if let Some(p) = previous {
            if p.context == context {
                // Same context, another surface: the old one is released,
                // and the context is flushed, as every eglMakeCurrent
                // flushes the calling thread's current context (EGL 1.5
                // §3.7.3). Without the flush, its draws into a window's
                // reserved frame would stay queued while another context
                // takes the window and swaps that frame to the display
                // (Task 9 review I1). A lost context's flush fails; the
                // switch still succeeds.
                self.unbind_surface(p.context, p.surface);
                if let Some(c) = self.contexts.get_mut(&p.context) {
                    let _ = c.flush(dev, "eglMakeCurrent");
                }
            } else {
                self.release_current(dev, "eglMakeCurrent");
            }
        }
        // A window registers in the context first: a Wayland window
        // resized since its last use takes its new size there.
        let is_window = draw != NO_HANDLE && self.surfaces[&draw].is_window;
        if is_window {
            self.lend_window(dev, context, draw);
        }
        let wayland = is_window
            && self.contexts[&context]
                .window
                .as_ref()
                .is_some_and(|w| matches!(w.kind, super::window::WindowKind::Wayland(_)));
        let info = (draw != NO_HANDLE).then(|| self.surfaces[&draw].info());
        let name = if draw == NO_HANDLE { 0 } else { self.surfaces[&draw].name() };
        let window = is_window.then(|| self.surfaces[&draw].height);
        let c = self.contexts.get_mut(&context).expect("live");
        if let Some((name, (width, height), (depth_bits, stencil_bits), format)) = create {
            let command = Command::SurfaceCreate { surface: name, width, height, depth_bits, stencil_bits, format };
            c.push(dev, "eglMakeCurrent", command);
            c.storage_count += 1;
        }
        c.bind_name(dev, "eglMakeCurrent", name);
        c.thread = Some(me);
        c.surface = draw;
        if !c.made_current {
            // §3.7.3: the first time, the viewport and scissor box become
            // the draw surface's size, or 0x0 surfaceless.
            c.made_current = true;
            let (width, height) = info.map_or((0, 0), |s| (s.width, s.height));
            c.gl.first_bind(width, height);
        }
        // The executor starts every context at viewport 0,0,0,0 (plan
        // ruling S6), so binding a surface encodes the GL viewport even
        // when it is the GL default.
        c.gl.bind_surface(info);
        // A window is drawn y-flipped (G9).
        c.gl.set_window(window);
        c.sync_gl(dev, "eglMakeCurrent");
        let kgpu = c.kgpu;
        if draw != NO_HANDLE {
            let s = self.surfaces.get_mut(&draw).expect("live");
            s.thread = Some(me);
            if !s.is_window && !(lost && s.storage == Storage::None) {
                s.storage = Storage::In(context);
            }
        }
        thread::set_current(Some(thread::Current { epoch: self.epoch, context, kgpu, surface: draw, wayland }));
        self.reap(dev, "eglMakeCurrent");
        Ok(())
    }

    /// Marks `surface` (if any) no longer current with `context`, which
    /// gives back the window it held.
    fn unbind_surface(&mut self, context: usize, surface: usize) {
        self.stow_window(context);
        if let Some(c) = self.contexts.get_mut(&context) {
            c.gl.set_window(None);
        }
        if let Some(s) = self.surfaces.get_mut(&surface) {
            s.thread = None;
        }
    }

    /// Releases the calling thread's current context, if any: it is flushed
    /// and marked no longer current, and anything marked for deletion that
    /// is now unused is destroyed (§3.7.3, §3.2).
    pub(crate) fn release_current(&mut self, dev: &mut impl Device, call: &'static str) {
        let Some(p) = self.current() else {
            thread::set_current(None);
            return;
        };
        thread::set_current(None);
        self.unbind_surface(p.context, p.surface);
        if let Some(c) = self.contexts.get_mut(&p.context) {
            c.thread = None;
            c.surface = NO_HANDLE;
        }
        self.reap(dev, call);
        if let Some(c) = self.contexts.get_mut(&p.context) {
            // A lost context's flush fails; releasing it still succeeds, so
            // the program can clean up.
            let _ = c.flush(dev, call);
        }
    }

    /// Destroys every object marked for deletion that no thread has
    /// current: a surface's storage is released into its context's stream
    /// (then the context is flushed if no thread has it current), and a
    /// context's kgpu context is destroyed with every surface it holds.
    pub(crate) fn reap(&mut self, dev: &mut impl Device, call: &'static str) {
        let dead_surfaces: Vec<usize> =
            self.surfaces.values().filter(|s| s.deleted && s.thread.is_none()).map(|s| s.handle).collect();
        for handle in dead_surfaces {
            let mut s = self.surfaces.remove(&handle).expect("listed");
            if let Some(w) = s.window.take() {
                self.retire_window(dev, call, s.name(), w);
                continue;
            }
            if let Storage::In(owner) = s.storage
                && let Some(c) = self.contexts.get_mut(&owner)
            {
                c.storage_count -= 1;
                if !(c.deleted && c.thread.is_none()) {
                    c.push(dev, call, Command::SurfaceDestroy { surface: s.name() });
                    // Destroying the bound surface leaves none bound.
                    if c.bound_name == s.name() {
                        c.bound_name = 0;
                    }
                    if c.thread.is_none() {
                        let _ = c.flush(dev, call);
                    }
                }
            }
        }
        let dead_contexts: Vec<usize> =
            self.contexts.values().filter(|c| c.deleted && c.thread.is_none()).map(|c| c.handle).collect();
        for handle in dead_contexts {
            let mut c = self.contexts.remove(&handle).expect("listed");
            // Its siblings' references go with it; the kernel keeps each BO
            // until its last submission retires (review focus 5).
            self.release_context_siblings(dev, &mut c.gl);
            // Its executor surfaces go with it, windows' registrations too.
            self.forget_context_in_windows(handle);
            for s in self.surfaces.values_mut() {
                if s.storage == Storage::In(handle) {
                    s.storage = Storage::Lost;
                }
            }
            // The GPU worker may still read the context's last streams
            // and uploads after a destroy, so the kgpu context is destroyed
            // only once they retire (Ruling S13, `gles::cmdbuf`).
            match c.cmds.poll_retired(dev) {
                Ok(true) => destroy_kgpu(dev, call, c.kgpu),
                Ok(false) => {
                    // Only submitted work can still be read by the GPU;
                    // what was never submitted is dropped now.
                    c.cmds.trim_for_retiring();
                    self.retiring.push(c.cmds);
                }
                Err(errno) => {
                    crate::diag(format_args!("{call}: kgpu wait failed: {}", crate::Errno(errno)));
                    destroy_kgpu(dev, call, c.kgpu);
                }
            }
        }
        self.release_unused_aliases(dev);
    }

    /// `eglGetCurrentContext`.
    pub fn get_current_context(&mut self) -> usize {
        thread::set_error(EGL_SUCCESS);
        self.current().map_or(NO_HANDLE, |c| c.context)
    }

    /// `eglGetCurrentSurface`.
    pub fn get_current_surface(&mut self, readdraw: EGLint) -> usize {
        let result = match readdraw {
            EGL_READ | EGL_DRAW => Ok(self.current().map_or(NO_HANDLE, |c| c.surface)),
            _ => Err(EGL_BAD_PARAMETER),
        };
        thread::report(result, NO_HANDLE)
    }

    /// `eglGetCurrentDisplay`.
    pub fn get_current_display(&mut self) -> usize {
        thread::set_error(EGL_SUCCESS);
        self.current().and_then(|c| self.contexts.get(&c.context)).map_or(NO_HANDLE, |c| c.display)
    }

    /// `eglSwapBuffers`, after the window throttle (`window::swap_buffers`).
    /// A pbuffer swap has no effect (§3.10.1) beyond the implicit flush
    /// (§3.10.3): queued work is submitted, never waited for. A window's
    /// hands its frame over (`window`).
    pub fn swap_buffers(&mut self, dev: &mut impl Device, dpy: usize, surface: usize) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.live_surface(dpy, surface)?;
            let current = self.current().filter(|c| c.surface == surface).ok_or(EGL_BAD_SURFACE)?;
            if self.contexts[&current.context].window.is_some() {
                return self.swap_window(dev, current.context);
            }
            let c = self.contexts.get_mut(&current.context).expect("current");
            let flushed = c.flush(dev, "eglSwapBuffers");
            self.poll_retiring(dev, "eglSwapBuffers");
            flushed.map_err(|()| EGL_CONTEXT_LOST)?;
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglSwapInterval`: stored on the draw surface, clamped to the
    /// config's `EGL_MIN_SWAP_INTERVAL`..=`EGL_MAX_SWAP_INTERVAL` (0..=1).
    pub fn swap_interval(&mut self, dpy: usize, interval: EGLint) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            let current = self.current().ok_or(EGL_BAD_CONTEXT)?;
            let s = self.surfaces.get_mut(&current.surface).ok_or(EGL_BAD_SURFACE)?;
            s.swap_interval = interval.clamp(0, 1);
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglWaitClient`. There is no native rendering on the surfaceless
    /// platform to order against, so a flush meets §3.8: later kgpu work
    /// runs after it. It does not wait.
    pub fn wait_client(&mut self, dev: &mut impl Device) -> EGLBoolean {
        let result = match self.current() {
            None => Ok(EGL_TRUE as EGLBoolean),
            Some(current) => {
                if self.surfaces.get(&current.surface).is_some_and(|s| s.deleted) {
                    Err(EGL_BAD_CURRENT_SURFACE)
                } else {
                    let c = self.contexts.get_mut(&current.context).expect("current");
                    let flushed = c.flush(dev, "eglWaitClient");
                    self.poll_retiring(dev, "eglWaitClient");
                    flushed.map(|_| EGL_TRUE as EGLBoolean).map_err(|()| EGL_CONTEXT_LOST)
                }
            }
        };
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglWaitGL` (§3.8): `eglWaitClient` with `EGL_OPENGL_ES_API` bound
    /// for the call. OpenGL ES is the only API a thread can bind, so it is
    /// `eglWaitClient`.
    pub fn wait_gl(&mut self, dev: &mut impl Device) -> EGLBoolean {
        self.wait_client(dev)
    }

    /// `eglWaitNative` (§3.8). The surfaceless platform has no native
    /// rendering, and a pbuffer supports none, so there is nothing to wait
    /// for and nothing is flushed. `EGL_CORE_NATIVE_ENGINE` is the only
    /// marking engine recognized.
    pub fn wait_native(&mut self, engine: EGLint) -> EGLBoolean {
        let result = if engine != EGL_CORE_NATIVE_ENGINE {
            Err(EGL_BAD_PARAMETER)
        } else if self.current().is_some_and(|c| self.surfaces.get(&c.surface).is_some_and(|s| s.deleted)) {
            Err(EGL_BAD_CURRENT_SURFACE)
        } else {
            Ok(EGL_TRUE as EGLBoolean)
        };
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglCopyBuffers` (§3.10.2, §3.10.4). The surface must be the calling
    /// thread's current draw surface, and the surfaceless platform has no
    /// native pixmaps to copy to: `EGL_BAD_NATIVE_PIXMAP`. It fails, so it
    /// performs no implicit flush.
    pub fn copy_buffers(&mut self, dpy: usize, surface: usize) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.live_surface(dpy, surface)?;
            self.current().filter(|c| c.surface == surface).ok_or(EGL_BAD_SURFACE)?;
            Err::<EGLBoolean, _>(EGL_BAD_NATIVE_PIXMAP)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglReleaseThread` (§3.12): releases the current context and resets
    /// the bound API. It cannot fail.
    pub fn release_thread(&mut self, dev: &mut impl Device) -> EGLBoolean {
        self.release_current(dev, "eglReleaseThread");
        self.poll_retiring(dev, "eglReleaseThread");
        thread::reset_api();
        thread::set_error(EGL_SUCCESS);
        EGL_TRUE as EGLBoolean
    }
}
