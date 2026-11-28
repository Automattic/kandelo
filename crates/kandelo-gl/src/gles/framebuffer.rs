//! Framebuffer object names and completeness, as far as the texture copies
//! need them (GLES 2.0.25 §4.4.1, §4.4.5, §6.1.4).
//!
//! Ownership: the names `glGenFramebuffers` reserves, `glDeleteFramebuffers`
//! and `glIsFramebuffer`, and `glCheckFramebufferStatus` over the model:
//! framebuffer objects have no attachments until the framebuffer task
//! models them, so a bound one is incomplete. None makes a kgpu call. The
//! attachment calls stay unimplemented (`stubs`).

use super::*;

/// `GL_FRAMEBUFFER_COMPLETE`.
pub const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
/// `GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT`.
pub const GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: GLenum = 0x8CD7;
/// `GL_FRAMEBUFFER_UNDEFINED_OES` (GL_OES_surfaceless_context): a
/// surfaceless context's default framebuffer does not exist.
pub const GL_FRAMEBUFFER_UNDEFINED_OES: GLenum = 0x8219;

/// `glGenFramebuffers` (§4.4.1).
///
/// # Safety
/// `framebuffers` is NULL or writable for `n` names.
pub unsafe fn gen_framebuffers(g: &mut impl Gpu, n: GLsizei, framebuffers: *mut GLuint) {
    state(g, |s| {
        // A NULL array is undefined in GLES; the driver never writes
        // through one (a Kandelo choice, as glReadPixels').
        if n < 0 || (framebuffers.is_null() && n > 0) {
            return s.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = s.reserve_framebuffer_name();
            // SAFETY: the caller's array holds n names.
            unsafe { framebuffers.add(i).write(name) };
        }
    });
}

/// `glDeleteFramebuffers` (§4.4.1): 0 and unused names are ignored, and
/// deleting the bound one binds 0.
///
/// # Safety
/// `framebuffers` is NULL or readable for `n` names.
pub unsafe fn delete_framebuffers(g: &mut impl Gpu, n: GLsizei, framebuffers: *const GLuint) {
    state(g, |s| {
        if n < 0 || (framebuffers.is_null() && n > 0) {
            return s.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            s.delete_framebuffer(unsafe { framebuffers.add(i).read_unaligned() });
        }
    });
}

/// `glIsFramebuffer` (§6.1.4): bound at least once and not deleted.
pub fn is_framebuffer(g: &mut impl Gpu, framebuffer: GLuint) -> GLboolean {
    state(g, |s| s.framebuffer_exists(framebuffer)).map_or(GL_FALSE, |e| if e { GL_TRUE } else { GL_FALSE })
}

/// `glCheckFramebufferStatus` (§4.4.5): the default framebuffer is
/// complete with a surface and undefined without one; a framebuffer
/// object has no attachments yet. A bad target is `GL_INVALID_ENUM` and
/// answers 0.
pub fn check_framebuffer_status(g: &mut impl Gpu, target: GLenum) -> GLenum {
    state(g, |s| {
        if target != GL_FRAMEBUFFER {
            s.set_error(GL_INVALID_ENUM);
            return 0;
        }
        match (s.framebuffer_binding(), s.surface()) {
            (0, Some(_)) => GL_FRAMEBUFFER_COMPLETE,
            (0, None) => GL_FRAMEBUFFER_UNDEFINED_OES,
            _ => GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT,
        }
    })
    .unwrap_or(0)
}
