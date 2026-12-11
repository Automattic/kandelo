//! EGL sync objects (EGL 1.5 §3.8): `EGL_KHR_fence_sync`,
//! `EGL_KHR_wait_sync` and `EGL_ANDROID_native_fence_sync`, over kgpu
//! fences (Rust GPU slice 5 Task 5, ruling G8).
//!
//! Ownership: every sync lives in the process's `Driver`, behind the driver
//! lock, under a handle tagged like the other EGL objects. A sync is one of
//! two things:
//!
//! - **A kgpu point**, `(kgpu context, seqno)`: a fence sync, or a native
//!   fence sync made without an fd. Creating one flushes the current
//!   context (EGL 1.5 §3.8.1: the fence follows every command issued
//!   before it) and records the flush's sequence number, or the context's
//!   last one if nothing was queued. It is signaled once that submission
//!   retires, which the kernel reports only after the GPU completed it. A
//!   context that never submitted has nothing to wait for, and a lost
//!   context's work will never run, so either sync starts signaled.
//! - **A `sync_file`** the program handed in
//!   (`EGL_SYNC_NATIVE_FENCE_FD_ANDROID`). The sync owns the fd and closes
//!   it when destroyed; its waits `poll()` it.
//!
//! Waits never hold the driver lock. `eglClientWaitSync` takes the lock to
//! find what to wait for, releases it for the kgpu wait or poll, and takes
//! it again to record the answer, so a wait with a timeout blocks only its
//! own thread (`client_wait_sync`). A sync destroyed during a wait stays
//! alive until the wait returns, so its fd is never closed under a poll.
//!
//! `eglGetSyncAttrib(EGL_SYNC_STATUS)` asks the device with a zero timeout
//! (a real call that never blocks) and caches a signaled answer, so a sync
//! seen signaled answers every later status query from the model.
//!
//! `eglWaitSync` on a kgpu point returns at once: every kgpu context feeds
//! the one device FIFO, so whatever the caller submits next runs after the
//! sync's submission (ring order, G8). On a `sync_file` it waits on the CPU
//! until the fd is ready, which can only delay the caller's later work,
//! never reorder it.
//!
//! Errors: EGL has no failed-sync state. A wait that finds the context
//! lost (`-EIO`) writes the driver's loss diagnostic, marks the sync
//! signaled and answers `EGL_CONDITION_SATISFIED`, so no waiter hangs on
//! work that will never run; the loss itself reaches the program through
//! `EGL_CONTEXT_LOST` and `glGetGraphicsResetStatusEXT`. `-ENOENT` means
//! the kgpu context is destroyed, which the driver does only once all its
//! work retired or was lost (Ruling S13), so it too is signaled.
//!
//! Not exposed: `EGL_KHR_reusable_sync`, and `EGL_SYNC_CL_EVENT`, which
//! needs OpenCL; either type is `EGL_BAD_PARAMETER`.

use super::*;
use crate::gles::Gpu;
use crate::kgpu::Device;

const EIO: i32 = -5;
const ENOENT: i32 = -2;
const ETIME: i32 = -62;

/// `EGL_FOREVER`, an `EGLTime`.
pub const EGL_FOREVER: u64 = u64::MAX;

/// What a sync waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// Submission `seqno` of kgpu context `kgpu` retiring. `exported` is
    /// the `sync_file` a native fence sync made of it at creation, which
    /// the sync owns and `eglDupNativeFenceFDANDROID` duplicates.
    Kgpu { kgpu: u32, seqno: u64, exported: Option<i32> },
    /// A `sync_file` the program handed in; the sync owns it.
    Fd(i32),
}

pub struct Sync {
    /// The display it was created on.
    display: usize,
    /// `EGL_SYNC_FENCE` or `EGL_SYNC_NATIVE_FENCE_ANDROID`.
    kind: EGLenum,
    source: Source,
    /// Seen signaled: signaling is final, so every later query answers
    /// from here.
    signaled: bool,
    /// Client waits in progress, with the lock released.
    waiters: u32,
    /// `eglDestroySync` ran while a wait was in progress: the sync is gone
    /// to every EGL call, and is freed when the last wait returns.
    destroyed: bool,
}

/// What a wait outside the lock waits on.
#[derive(Clone, Copy)]
enum Target {
    Kgpu { kgpu: u32, seqno: u64 },
    Fd(i32),
}

impl Sync {
    fn target(&self) -> Target {
        match self.source {
            Source::Kgpu { kgpu, seqno, .. } => Target::Kgpu { kgpu, seqno },
            Source::Fd(fd) => Target::Fd(fd),
        }
    }

    /// Closes the fds the sync owns.
    fn release(self, dev: &mut impl Device) {
        match self.source {
            Source::Kgpu { exported: Some(fd), .. } | Source::Fd(fd) => dev.fd_close(fd),
            Source::Kgpu { exported: None, .. } => {}
        }
    }
}

impl Driver {
    /// A handle for an OpenGL ES sync object (`gles::sync`). It comes from
    /// the counter EGL syncs and EGLImages take theirs from, so no handle
    /// names both a GL and an EGL object: a `GLsync` given to an EGL call
    /// is `EGL_BAD_PARAMETER`, and an EGL sync given to a GL call is no
    /// sync object. `None` once the counter is spent.
    pub(crate) fn gl_sync_handle(&mut self) -> Option<usize> {
        next_handle(&mut self.next_sync, TAG_SYNC).ok()
    }

    /// `dpy` is initialized and `sync` names one of its live syncs
    /// (`EGL_BAD_PARAMETER` otherwise, EGL 1.5 §3.8.1).
    fn live_sync(&mut self, dpy: usize, sync: usize) -> Result<&mut Sync> {
        self.initialized_display(dpy)?;
        match self.syncs.get_mut(&sync) {
            Some(s) if !s.destroyed && s.display == dpy => Ok(s),
            _ => Err(EGL_BAD_PARAMETER),
        }
    }

    /// The kgpu id of the calling thread's current context, which a
    /// sync's creation and `eglWaitSync` need (`EGL_BAD_MATCH` without
    /// one).
    fn current_context_handle(&self) -> Result<usize> {
        self.current().map(|c| c.context).ok_or(EGL_BAD_MATCH)
    }

    /// `eglCreateSync` (and `eglCreateSyncKHR`, whose attributes are
    /// `EGLint`s): a fence sync, or a native fence sync with or without
    /// an fd.
    pub fn create_sync(&mut self, dev: &mut impl Device, dpy: usize, kind: EGLenum, attribs: &[EGLAttrib]) -> usize {
        let result = self.create_sync_inner(dev, dpy, kind, attribs, EGL_BAD_PARAMETER);
        thread::report(result, NO_HANDLE)
    }

    /// `eglCreateSyncKHR`: as `eglCreateSync`, except that an unsupported
    /// `type` is `EGL_BAD_ATTRIBUTE`, as EGL_KHR_fence_sync says, where EGL
    /// 1.5 §3.8.1 says `EGL_BAD_PARAMETER`.
    pub fn create_sync_khr(&mut self, dev: &mut impl Device, dpy: usize, kind: EGLenum, attribs: &[EGLAttrib]) -> usize {
        let result = self.create_sync_inner(dev, dpy, kind, attribs, EGL_BAD_ATTRIBUTE);
        thread::report(result, NO_HANDLE)
    }

    fn create_sync_inner(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        kind: EGLenum,
        attribs: &[EGLAttrib],
        bad_type: EGLint,
    ) -> Result<usize> {
        self.initialized_display(dpy)?;
        if kind != EGL_SYNC_FENCE as EGLenum && kind != EGL_SYNC_NATIVE_FENCE_ANDROID as EGLenum {
            return Err(bad_type);
        }
        let mut fd = EGL_NO_NATIVE_FENCE_FD_ANDROID;
        let mut i = 0;
        while i < attribs.len() {
            let name = attribs[i];
            if name == EGL_NONE as EGLAttrib {
                break;
            }
            let value = *attribs.get(i + 1).ok_or(EGL_BAD_ATTRIBUTE)?;
            match (kind as EGLint, name as EGLint) {
                (EGL_SYNC_NATIVE_FENCE_ANDROID, EGL_SYNC_NATIVE_FENCE_FD_ANDROID) => {
                    fd = EGLint::try_from(value).map_err(|_| EGL_BAD_ATTRIBUTE)?;
                    if fd < EGL_NO_NATIVE_FENCE_FD_ANDROID {
                        return Err(EGL_BAD_ATTRIBUTE);
                    }
                }
                _ => return Err(EGL_BAD_ATTRIBUTE),
            }
            i += 2;
        }
        // Both kinds need a current context, as Mesa requires (EGL 1.5
        // §3.8.1 for EGL_SYNC_FENCE).
        let context = self.current_context_handle()?;
        // An imported fd must be a sync_file (Task 5 review M3), as Mesa
        // checks with SYNC_IOC_FILE_INFO: a regular file would poll ready
        // at once, and a pipe could never signal.
        if fd != EGL_NO_NATIVE_FENCE_FD_ANDROID && !dev.fd_is_sync_file(fd) {
            return Err(EGL_BAD_PARAMETER);
        }
        let handle = next_handle(&mut self.next_sync, TAG_SYNC)?;
        let sync = if fd != EGL_NO_NATIVE_FENCE_FD_ANDROID {
            Sync { display: dpy, kind, source: Source::Fd(fd), signaled: false, waiters: 0, destroyed: false }
        } else {
            let c = self.contexts.get_mut(&context).expect("current");
            let call = "eglCreateSync";
            let (seqno, signaled) = match c.flush(dev, call) {
                Ok(Some(seqno)) => (seqno, false),
                // Nothing queued: the fence follows the last submission.
                Ok(None) => c.cmds.last_seqno().map_or((0, true), |seqno| (seqno, false)),
                // A lost context's work will never run.
                Err(()) => (c.cmds.last_seqno().unwrap_or(0), true),
            };
            let kgpu = c.kgpu;
            let exported = if kind == EGL_SYNC_NATIVE_FENCE_ANDROID as EGLenum {
                // Exported once, here, while the kgpu context certainly
                // exists; `eglDupNativeFenceFDANDROID` duplicates it.
                match dev.fence_export(kgpu, seqno) {
                    Ok(fd) => Some(fd),
                    Err(errno) => {
                        crate::diag(format_args!("{call}: kgpu fence export failed: {}", crate::Errno(errno)));
                        return Err(EGL_BAD_ALLOC);
                    }
                }
            } else {
                None
            };
            Sync {
                display: dpy,
                kind,
                source: Source::Kgpu { kgpu, seqno, exported },
                signaled,
                waiters: 0,
                destroyed: false,
            }
        };
        self.syncs.insert(handle, sync);
        Ok(handle)
    }

    /// `eglDestroySync`. A sync with a wait in progress is freed when that
    /// wait returns.
    pub fn destroy_sync(&mut self, dev: &mut impl Device, dpy: usize, sync: usize) -> EGLBoolean {
        let result = self.live_sync(dpy, sync).map(|s| {
            s.destroyed = true;
        });
        if result.is_ok() {
            self.free_sync_if_idle(dev, sync);
        }
        thread::report(result.map(|()| EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
    }

    fn free_sync_if_idle(&mut self, dev: &mut impl Device, sync: usize) {
        if self.syncs.get(&sync).is_some_and(|s| s.destroyed && s.waiters == 0) {
            self.syncs.remove(&sync).expect("listed").release(dev);
        }
    }

    /// `eglTerminate`: every sync of the display is destroyed.
    pub(crate) fn terminate_syncs(&mut self, dev: &mut impl Device, dpy: usize) {
        let handles: Vec<usize> = self.syncs.iter().filter(|(_, s)| s.display == dpy).map(|(h, _)| *h).collect();
        for handle in handles {
            if let Some(s) = self.syncs.get_mut(&handle) {
                s.destroyed = true;
            }
            self.free_sync_if_idle(dev, handle);
        }
    }

    /// `eglGetSyncAttrib` (and the KHR form): the sync's type, condition
    /// and status. Status asks the device with a zero timeout until the
    /// sync is seen signaled, and from then on answers from the model.
    pub fn get_sync_attrib(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        sync: usize,
        attribute: EGLint,
        value: Option<&mut EGLAttrib>,
    ) -> EGLBoolean {
        let result = self.get_sync_attrib_inner(dev, dpy, sync, attribute).and_then(|v| {
            *value.ok_or(EGL_BAD_PARAMETER)? = v;
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    fn get_sync_attrib_inner(&mut self, dev: &mut impl Device, dpy: usize, sync: usize, attribute: EGLint) -> Result<EGLAttrib> {
        let s = self.live_sync(dpy, sync)?;
        match attribute {
            EGL_SYNC_TYPE => Ok(s.kind as EGLAttrib),
            EGL_SYNC_CONDITION => Ok(match s.source {
                Source::Fd(_) => EGL_SYNC_NATIVE_FENCE_SIGNALED_ANDROID,
                Source::Kgpu { .. } => EGL_SYNC_PRIOR_COMMANDS_COMPLETE,
            } as EGLAttrib),
            EGL_SYNC_STATUS => {
                if !s.signaled {
                    let target = s.target();
                    let answer = match target {
                        Target::Kgpu { kgpu, seqno } => dev.wait(kgpu, seqno, 0),
                        Target::Fd(fd) => dev.fd_wait(fd, 0),
                    };
                    self.apply_answer(dev, sync, target, "eglGetSyncAttrib", answer)?;
                }
                let s = self.syncs.get(&sync).expect("live");
                Ok(if s.signaled { EGL_SIGNALED } else { EGL_UNSIGNALED } as EGLAttrib)
            }
            _ => Err(EGL_BAD_ATTRIBUTE),
        }
    }

    /// Records what a wait or poll of `sync` answered: `Ok(true)` once it
    /// is signaled, `Ok(false)` while it is not. A kgpu wait that found the
    /// context lost or destroyed signals the sync (module docs); any other
    /// errno is a defect, reported, and `EGL_BAD_ACCESS`.
    fn apply_answer(&mut self, dev: &mut impl Device, sync: usize, target: Target, call: &'static str,
        answer: core::result::Result<(), i32>) -> Result<bool> {
        let signaled = match (answer, target) {
            (Ok(()), _) => true,
            (Err(ETIME), _) => false,
            (Err(EIO), Target::Kgpu { kgpu, .. }) => {
                match self.contexts.values_mut().find(|c| c.kgpu == kgpu) {
                    Some(c) => c.fail(dev, call, "wait", EIO),
                    None => context::report_kgpu_failure(call, "wait", EIO),
                }
                true
            }
            (Err(ENOENT), Target::Kgpu { .. }) => true,
            (Err(errno), _) => {
                let op = if matches!(target, Target::Fd(_)) { "sync_file poll" } else { "wait" };
                context::report_kgpu_failure(call, op, errno);
                return Err(EGL_BAD_ACCESS);
            }
        };
        if signaled {
            if let Some(s) = self.syncs.get_mut(&sync) {
                s.signaled = true;
            }
            // The work at or before the point has retired: release what
            // the context holds for it.
            if let (Ok(()), Target::Kgpu { kgpu, seqno }) = (answer, target) {
                self.retire_throttled(kgpu, seqno);
            }
        }
        Ok(signaled)
    }

    /// `eglDupNativeFenceFDANDROID`: a new close-on-exec fd of the native
    /// fence sync's `sync_file`, or `EGL_NO_NATIVE_FENCE_FD_ANDROID`.
    pub fn dup_native_fence_fd(&mut self, dev: &mut impl Device, dpy: usize, sync: usize) -> EGLint {
        let result = self.live_sync(dpy, sync).and_then(|s| {
            if s.kind != EGL_SYNC_NATIVE_FENCE_ANDROID as EGLenum {
                return Err(EGL_BAD_PARAMETER);
            }
            let fd = match s.source {
                Source::Fd(fd) | Source::Kgpu { exported: Some(fd), .. } => fd,
                Source::Kgpu { exported: None, .. } => unreachable!("a native fence sync exports at creation"),
            };
            dev.fd_dup(fd).map_err(|errno| {
                crate::diag(format_args!("eglDupNativeFenceFDANDROID: dup failed: {}", crate::Errno(errno)));
                EGL_BAD_ALLOC
            })
        });
        thread::report(result, EGL_NO_NATIVE_FENCE_FD_ANDROID)
    }
}

/// `eglClientWaitSync`: `EGL_CONDITION_SATISFIED`, `EGL_TIMEOUT_EXPIRED`,
/// or `EGL_FALSE` on an error. The wait itself runs with the driver lock
/// released (module docs), so only the calling thread blocks.
pub fn client_wait_sync(g: &mut impl Gpu, dpy: usize, sync: usize, flags: EGLint, timeout: u64) -> EGLint {
    // Under the lock: what to wait for, after the flush the flag asks for.
    let begin = |drv: &mut Driver, dev: &mut _| -> Result<Option<Target>> {
        let s = drv.live_sync(dpy, sync)?;
        if s.signaled {
            return Ok(None);
        }
        s.waiters += 1;
        let target = s.target();
        if flags & EGL_SYNC_FLUSH_COMMANDS_BIT != 0
            && let Some(current) = drv.current()
            && let Some(c) = drv.contexts.get_mut(&current.context)
        {
            let _ = c.flush(dev, "eglClientWaitSync");
        }
        Ok(Some(target))
    };
    // A zero timeout never blocks (Task 5 review M4): the submission
    // throttle a flush here arms stays on the current context, and that
    // context's next call on this thread waits for it (slice review M1:
    // `take_throttles` takes only the calling thread's current context's,
    // so no other thread's call waits on it), as Mesa's flush on a
    // zero-timeout client wait does not wait either.
    let begun = if timeout == 0 { g.locked(begin) } else { crate::gles::call_egl(g, begin) };
    let target = match begun {
        Ok(None) => {
            thread::set_error(EGL_SUCCESS);
            return EGL_CONDITION_SATISFIED;
        }
        Ok(Some(target)) => target,
        Err(error) => {
            thread::set_error(error);
            return EGL_FALSE;
        }
    };
    // EGLTime is unsigned; the kernel's timeouts are signed, negative
    // meaning forever.
    let timeout_ns = if timeout == EGL_FOREVER { -1 } else { i64::try_from(timeout).unwrap_or(i64::MAX) };
    let answer = match target {
        Target::Kgpu { kgpu, seqno } => g.wait_timeout(kgpu, seqno, timeout_ns),
        Target::Fd(fd) => g.fd_wait(fd, timeout_ns),
    };
    let result = g.locked(|drv, dev| {
        let applied = drv.apply_answer(dev, sync, target, "eglClientWaitSync", answer);
        if let Some(s) = drv.syncs.get_mut(&sync) {
            s.waiters -= 1;
        }
        drv.free_sync_if_idle(dev, sync);
        applied
    });
    match result {
        Ok(true) => {
            thread::set_error(EGL_SUCCESS);
            EGL_CONDITION_SATISFIED
        }
        Ok(false) => {
            thread::set_error(EGL_SUCCESS);
            EGL_TIMEOUT_EXPIRED
        }
        Err(error) => {
            thread::set_error(error);
            EGL_FALSE
        }
    }
}

/// `eglWaitSync`: `EGL_TRUE` once later work of the current context will
/// follow the sync. A kgpu point is already ordered by the device FIFO,
/// so it returns at once with no device call; a `sync_file` is waited for
/// on the CPU, with the driver lock released.
pub fn wait_sync(g: &mut impl Gpu, dpy: usize, sync: usize, flags: EGLint) -> EGLBoolean {
    let begun = crate::gles::call_egl(g, |drv, _| -> Result<Option<Target>> {
        let s = drv.live_sync(dpy, sync)?;
        if flags != 0 {
            return Err(EGL_BAD_PARAMETER);
        }
        let target = s.target();
        drv.current_context_handle()?;
        let s = drv.syncs.get_mut(&sync).expect("live");
        if s.signaled || matches!(target, Target::Kgpu { .. }) {
            return Ok(None);
        }
        s.waiters += 1;
        Ok(Some(target))
    });
    let target = match begun {
        Ok(None) => {
            thread::set_error(EGL_SUCCESS);
            return EGL_TRUE as EGLBoolean;
        }
        Ok(Some(target)) => target,
        Err(error) => {
            thread::set_error(error);
            return EGL_FALSE as EGLBoolean;
        }
    };
    let Target::Fd(fd) = target else { unreachable!("only a sync_file is waited for") };
    let answer = g.fd_wait(fd, -1);
    let result = g.locked(|drv, dev| {
        let applied = drv.apply_answer(dev, sync, target, "eglWaitSync", answer);
        if let Some(s) = drv.syncs.get_mut(&sync) {
            s.waiters -= 1;
        }
        drv.free_sync_if_idle(dev, sync);
        applied
    });
    thread::report(result.map(|_| EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
}
