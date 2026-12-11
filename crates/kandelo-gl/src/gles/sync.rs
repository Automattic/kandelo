//! OpenGL ES 3.0 sync objects (ES 3.0.6 §5.2 and §6.1.8): `glFenceSync`,
//! `glIsSync`, `glDeleteSync`, `glClientWaitSync`, `glWaitSync` and
//! `glGetSynciv`.
//!
//! A sync object is a kgpu point, as an EGL fence sync is (`egl::sync`):
//! `glFenceSync` flushes its context, so the fence follows every command
//! issued before it (§5.2), and records the flush's sequence number, or
//! the context's last one if nothing was queued. It is signaled once that
//! submission retires, which the kernel reports only after the GPU
//! completed it. A context that never submitted has nothing to wait for,
//! and a lost context's work will never run, so either fence starts
//! signaled. Signaling is final, so a sync seen signaled answers every
//! later status query and wait from the model.
//!
//! Ownership: ES 3.0 shares sync objects across a share group. An EGL
//! share context is refused (`EGL_BAD_MATCH`), so a context is its own
//! share group and its syncs are its state (`State::syncs`), as its
//! sampler names are. Their handles, which `GLsync` carries as an opaque
//! pointer, come from the driver's counter for EGL syncs and EGLImages
//! (`Driver::gl_sync_handle`): a handle is never reused, and none names
//! both a GL sync and an EGL object, so a stale `GLsync`, or one passed to
//! another context or to EGL, is refused rather than naming another
//! object.
//!
//! Waits never hold the driver lock. `glClientWaitSync` decides under the
//! lock whether it must block, releases it for the kgpu wait, and takes
//! it again to record the answer, so a wait blocks only its own thread.
//! A sync that is unsignaled when the call begins is polled with a zero
//! timeout first (a real kgpu call that never parks), which tells
//! `GL_ALREADY_SIGNALED` from `GL_CONDITION_SATISFIED`. Only the thread
//! the context is current to can name its syncs, and while it waits it
//! makes no other GL call, so no `glDeleteSync` can run during a wait;
//! the waiter holds a copy of the point it waits on either way.
//!
//! `glWaitSync` only validates. Its sync is a point of the caller's own
//! context, whose later commands follow it in that context's submission
//! order, and every kgpu context feeds the one device FIFO besides, so
//! the server never needs to wait.
//!
//! A wait that finds the context lost (or any other kgpu failure, which
//! loses it with a diagnostic) signals the sync: its work will never run,
//! so no waiter may hang on it. On a context already lost, these calls
//! do nothing beyond `GL_CONTEXT_LOST_KHR` (`GL_KHR_robustness`
//! §2.3.1rob), except that a call that could block a polling program
//! answers completion: `glGetSynciv(GL_SYNC_STATUS)` writes
//! `GL_SIGNALED`, as the extension requires on ES 3.0, and
//! `glClientWaitSync` returns `GL_ALREADY_SIGNALED`.

use super::state::Api;
use super::*;
use super::es3::{
    GL_ALREADY_SIGNALED, GL_CONDITION_SATISFIED, GL_OBJECT_TYPE, GL_SIGNALED, GL_SYNC_CONDITION, GL_SYNC_FENCE,
    GL_SYNC_FLAGS, GL_SYNC_FLUSH_COMMANDS_BIT, GL_SYNC_GPU_COMMANDS_COMPLETE, GL_SYNC_STATUS, GL_TIMEOUT_EXPIRED,
    GL_TIMEOUT_IGNORED, GL_UNSIGNALED, GL_WAIT_FAILED,
};

const ETIME: i32 = -62;

/// `GL_MAX_SERVER_WAIT_TIMEOUT` (ES 3.0.6 Table 6.30), the specification's
/// minimum. ES 3.0's `glWaitSync` accepts no timeout but
/// `GL_TIMEOUT_IGNORED`, so no finite server wait exists to bound, and
/// this server never waits on a sync (module docs).
pub const MAX_SERVER_WAIT_TIMEOUT: GLint = 0;

/// One sync object: a fence on submission `seqno` of its context.
#[derive(Clone, Copy, Debug)]
pub struct SyncObject {
    seqno: u64,
    /// Seen signaled: signaling is final, so every later query answers
    /// from here.
    signaled: bool,
}

/// Whether sync `sync` of context `c` is signaled: from the model where
/// it knows (seen signaled, the submission seen retired, or the context
/// lost), and otherwise from a kgpu poll with a zero timeout, which never
/// parks and so may run under the lock. A signaled answer is recorded. A
/// poll that fails other than by timing out loses the context with its
/// diagnostic, which signals the sync (module docs).
fn poll(c: &mut Context, dev: &mut impl Device, sync: usize, call: &'static str) -> bool {
    let s = *c.gl.syncs.get(&sync).expect("a live sync");
    if s.signaled {
        return true;
    }
    let signaled = c.is_lost()
        || c.cmds.retired(s.seqno)
        || match dev.wait(c.kgpu, s.seqno, 0) {
            Ok(()) => {
                c.note_retired(s.seqno);
                true
            }
            Err(ETIME) => false,
            Err(errno) => {
                c.fail(dev, call, "wait", errno);
                true
            }
        };
    if signaled {
        c.gl.syncs.get_mut(&sync).expect("a live sync").signaled = true;
    }
    signaled
}

/// Whether the calling thread's current context is a lost ES 3.0 context,
/// which the robustness answers apply to (module docs). An ES 2.0 context
/// has no sync calls to answer.
fn lost_es3(g: &mut impl Gpu) -> bool {
    let Some((_, r)) = egl::current() else { return false };
    g.locked(|drv, _| drv.context_mut(r).is_some_and(|c| c.is_lost() && c.gl.api() == Api::Es3))
}

/// `glFenceSync` (§5.2): a new fence on every command issued before it, or
/// 0 after an error. A condition other than `GL_SYNC_GPU_COMMANDS_COMPLETE`
/// is `GL_INVALID_ENUM`, nonzero flags `GL_INVALID_VALUE`.
pub fn fence_sync(g: &mut impl Gpu, condition: GLenum, flags: GLbitfield) -> usize {
    const CALL: &str = "glFenceSync";
    with_driver_context(g, true, |drv, r, dev| {
        let c = drv.context_mut(r).expect("current");
        if !require_es3(c) {
            return 0;
        }
        if condition != GL_SYNC_GPU_COMMANDS_COMPLETE {
            c.gl.set_error(GL_INVALID_ENUM);
            return 0;
        }
        if flags != 0 {
            c.gl.set_error(GL_INVALID_VALUE);
            return 0;
        }
        let handle = drv.gl_sync_handle();
        let c = drv.context_mut(r).expect("current");
        let Some(handle) = handle else {
            c.gl.set_error(GL_OUT_OF_MEMORY);
            return 0;
        };
        let (seqno, signaled) = match c.flush(dev, CALL) {
            Ok(Some(seqno)) => (seqno, false),
            // Nothing queued: the fence follows the last submission, which
            // may already be known to have retired.
            Ok(None) => c.cmds.last_seqno().map_or((0, true), |seqno| (seqno, c.cmds.retired(seqno))),
            // The flush lost the context, whose work will never run.
            Err(()) => (0, true),
        };
        c.gl.syncs.insert(handle, SyncObject { seqno, signaled });
        handle
    })
    .unwrap_or(0)
}

/// `glIsSync` (§6.1.8): whether `sync` names a sync object of the current
/// context that `glDeleteSync` has not deleted.
pub fn is_sync(g: &mut impl Gpu, sync: usize) -> GLboolean {
    let found = with_context(g, |c, _| require_es3(c) && c.gl.syncs.contains_key(&sync));
    if found == Some(true) { GL_TRUE } else { GL_FALSE }
}

/// `glDeleteSync` (§5.2): 0 is ignored, any other name that is no sync
/// object is `GL_INVALID_VALUE`. The name is invalid at once; nothing
/// else holds the object (module docs).
pub fn delete_sync(g: &mut impl Gpu, sync: usize) {
    with_context(g, |c, _| {
        if require_es3(c) && sync != 0 && c.gl.syncs.remove(&sync).is_none() {
            c.gl.set_error(GL_INVALID_VALUE);
        }
    });
}

/// `glClientWaitSync` (§5.2.1): `GL_ALREADY_SIGNALED` if the sync was
/// signaled when the call began, `GL_CONDITION_SATISFIED` if it was
/// signaled within `timeout` nanoseconds, `GL_TIMEOUT_EXPIRED` if not,
/// and `GL_WAIT_FAILED` after an error: a name that is no sync object, or
/// a flag other than `GL_SYNC_FLUSH_COMMANDS_BIT`, is `GL_INVALID_VALUE`.
/// That flag flushes the context before a sync that is not yet signaled
/// is waited for. The wait runs with the driver lock released; a zero
/// timeout never blocks, not even for the submission throttle that flush
/// may arm (`call_at`).
pub fn client_wait_sync(g: &mut impl Gpu, sync: usize, flags: GLbitfield, timeout: GLuint64) -> GLenum {
    const CALL: &str = "glClientWaitSync";
    enum Begun {
        Answer(GLenum),
        Wait { r: egl::ContextRef, kgpu: u32, seqno: u64 },
    }
    let begun = with_driver_context(g, timeout != 0, |drv, r, dev| {
        let c = drv.context_mut(r).expect("current");
        if !require_es3(c) {
            return Begun::Answer(GL_WAIT_FAILED);
        }
        if !c.gl.syncs.contains_key(&sync) || flags & !GL_SYNC_FLUSH_COMMANDS_BIT != 0 {
            c.gl.set_error(GL_INVALID_VALUE);
            return Begun::Answer(GL_WAIT_FAILED);
        }
        if poll(c, dev, sync, CALL) {
            return Begun::Answer(GL_ALREADY_SIGNALED);
        }
        if flags & GL_SYNC_FLUSH_COMMANDS_BIT != 0 && c.flush(dev, CALL).is_err() {
            // The flush lost the context, whose work will never run.
            c.gl.syncs.get_mut(&sync).expect("a live sync").signaled = true;
            return Begun::Answer(GL_CONDITION_SATISFIED);
        }
        if timeout == 0 {
            return Begun::Answer(GL_TIMEOUT_EXPIRED);
        }
        let seqno = c.gl.syncs[&sync].seqno;
        Begun::Wait { r, kgpu: c.kgpu, seqno }
    });
    let (r, kgpu, seqno) = match begun {
        Some(Begun::Answer(answer)) => return answer,
        Some(Begun::Wait { r, kgpu, seqno }) => (r, kgpu, seqno),
        None if lost_es3(g) => return GL_ALREADY_SIGNALED,
        None => return 0,
    };
    // The kernel's timeouts are signed, negative meaning forever; GL's
    // largest timeout, about 584 years, waits for about 292.
    let answer = g.wait_timeout(kgpu, seqno, i64::try_from(timeout).unwrap_or(i64::MAX));
    let satisfied = answer != Err(ETIME);
    g.locked(|drv, dev| {
        // The context stays current to this thread, which is waiting, so
        // it is still alive here.
        let Some(c) = drv.context_mut(r) else { return };
        match answer {
            Ok(()) => c.note_retired(seqno),
            Err(ETIME) => {}
            Err(errno) => c.fail(dev, CALL, "wait", errno),
        }
        if satisfied && let Some(s) = c.gl.syncs.get_mut(&sync) {
            s.signaled = true;
        }
    });
    if satisfied { GL_CONDITION_SATISFIED } else { GL_TIMEOUT_EXPIRED }
}

/// `glWaitSync` (§5.2.1): a name that is no sync object, nonzero flags, or
/// a timeout other than `GL_TIMEOUT_IGNORED` is `GL_INVALID_VALUE`.
/// Otherwise it returns at once: the commands issued after it already
/// follow the sync (module docs).
pub fn wait_sync(g: &mut impl Gpu, sync: usize, flags: GLbitfield, timeout: GLuint64) {
    with_context(g, |c, _| {
        if !require_es3(c) {
            return;
        }
        if !c.gl.syncs.contains_key(&sync) || flags != 0 || timeout != GL_TIMEOUT_IGNORED {
            c.gl.set_error(GL_INVALID_VALUE);
        }
    });
}

/// `glGetSynciv` (§6.1.8): one property of the sync into `values`, if
/// `count` is positive, and the number of values written into `length`.
/// A name that is no sync object and a negative `count` are
/// `GL_INVALID_VALUE`, an unknown `pname` is `GL_INVALID_ENUM`, and an
/// error writes nothing. `GL_SYNC_STATUS` polls (`poll`).
///
/// # Safety
/// `length` is NULL or writable for one value, and `values` is NULL or
/// writable for `count` values.
pub unsafe fn get_synciv(
    g: &mut impl Gpu,
    sync: usize,
    pname: GLenum,
    count: GLsizei,
    length: *mut GLsizei,
    values: *mut GLint,
) {
    const CALL: &str = "glGetSynciv";
    let value = with_context(g, |c, dev| {
        if !require_es3(c) {
            return None;
        }
        let error = if !c.gl.syncs.contains_key(&sync) {
            GL_INVALID_VALUE
        } else if !matches!(pname, GL_OBJECT_TYPE | GL_SYNC_STATUS | GL_SYNC_CONDITION | GL_SYNC_FLAGS) {
            GL_INVALID_ENUM
        } else if count < 0 {
            GL_INVALID_VALUE
        } else {
            GL_NO_ERROR
        };
        if error != GL_NO_ERROR {
            c.gl.set_error(error);
            return None;
        }
        Some(match pname {
            GL_OBJECT_TYPE => GL_SYNC_FENCE,
            GL_SYNC_STATUS => {
                if poll(c, dev, sync, CALL) { GL_SIGNALED } else { GL_UNSIGNALED }
            }
            GL_SYNC_CONDITION => GL_SYNC_GPU_COMMANDS_COMPLETE,
            _ => 0,
        } as GLint)
    });
    let written = match value {
        Some(Some(value)) => {
            let n = GLsizei::from(count > 0);
            if n == 1 && !values.is_null() {
                // SAFETY: the caller's array holds `count` values.
                unsafe { values.write(value) };
            }
            n
        }
        None if pname == GL_SYNC_STATUS && lost_es3(g) => {
            // GL_KHR_robustness: the other parameters are ignored.
            if !values.is_null() {
                // SAFETY: as above.
                unsafe { values.write(GL_SIGNALED as GLint) };
            }
            return;
        }
        _ => return,
    };
    if !length.is_null() {
        // SAFETY: the caller's `length` is writable.
        unsafe { length.write(written) };
    }
}
