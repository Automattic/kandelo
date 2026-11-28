//! The GLES 2.0 entry points the model does not implement yet.
//!
//! Ownership: plan decision D3 defines every function `gl2.h` declares,
//! so a program such as dEQP that links all of GLES 2.0 links against
//! this library. Each function here is generated from the list below
//! with the header's exact signature (the tests compare the two). With a
//! live current context it writes `kandelo-gl: <function> not
//! implemented` and ends the process with `abort()`, after releasing the
//! driver lock (plan ruling S7). It never answers a made-up value. With
//! no current context, or a lost one, it does nothing and returns zero,
//! as every GL call does then.
//!
//! A later task implements a function by moving it from this list to
//! `entry.rs`; `every_gl2_header_function_is_exported` keeps the two
//! lists together equal to the header.

#![allow(clippy::too_many_arguments)]

use super::{GLboolean, GLchar, GLenum, GLfloat, GLint, GLintptr, GLsizei, GLsizeiptr, GLuint, Global, Gpu};
use crate::egl::Proc;
use core::ffi::c_void;

/// A GL call whose model is not implemented: it aborts if the calling
/// thread has a live current context, and otherwise returns.
pub fn unmodeled(g: &mut impl Gpu, function: &str) {
    // `with_context` takes and releases the lock; the abort comes after,
    // so nothing else in the process (an atexit handler, another thread's
    // report) spins on it.
    if super::with_context(g, |_, _| ()).is_some() {
        crate::not_implemented(function)
    }
}

macro_rules! stubs {
    ($(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn $name($($arg: $ty),*) $(-> $ret)? {
                let _ = ($($arg,)*);
                unmodeled(&mut Global, stringify!($name));
                Default::default()
            }
        )*

        /// Every stub's name.
        pub const STUB_NAMES: &[&str] = &[$(stringify!($name)),*];

        /// The address of the stub `name`, if it is one.
        pub(crate) fn lookup(name: &[u8]) -> Option<Proc> {
            $(
                if name == stringify!($name).as_bytes() {
                    // SAFETY: a function pointer, returned as the generic
                    // pointer type the caller casts back (EGL 1.5 §3.11).
                    return Some(unsafe { core::mem::transmute::<*const (), Proc>($name as *const ()) });
                }
            )*
            None
        }

        /// Each stub's parameter types and return type (empty for none),
        /// as written above, for the header comparison.
        #[cfg(test)]
        pub(crate) const STUB_SIGNATURES: &[(&str, &[&str], &str)] =
            &[$((stringify!($name), &[$(stringify!($ty)),*], stubs!(@ret $($ret)?))),*];
    };
    (@ret) => { "" };
    (@ret $ret:ty) => { stringify!($ret) };
}

// The functions of `gl2.h` (GL_ES_VERSION_2_0) not implemented in
// `entry.rs`, in header order.
stubs! {
    fn glActiveTexture(texture: GLenum);
    fn glAttachShader(program: GLuint, shader: GLuint);
    fn glBindAttribLocation(program: GLuint, index: GLuint, name: *const GLchar);
    fn glBindBuffer(target: GLenum, buffer: GLuint);
    fn glBindFramebuffer(target: GLenum, framebuffer: GLuint);
    fn glBindRenderbuffer(target: GLenum, renderbuffer: GLuint);
    fn glBindTexture(target: GLenum, texture: GLuint);
    fn glBlendColor(red: GLfloat, green: GLfloat, blue: GLfloat, alpha: GLfloat);
    fn glBlendEquation(mode: GLenum);
    fn glBlendEquationSeparate(mode_rgb: GLenum, mode_alpha: GLenum);
    fn glBlendFunc(sfactor: GLenum, dfactor: GLenum);
    fn glBlendFuncSeparate(sfactor_rgb: GLenum, dfactor_rgb: GLenum, sfactor_alpha: GLenum, dfactor_alpha: GLenum);
    fn glBufferData(target: GLenum, size: GLsizeiptr, data: *const c_void, usage: GLenum);
    fn glBufferSubData(target: GLenum, offset: GLintptr, size: GLsizeiptr, data: *const c_void);
    fn glCheckFramebufferStatus(target: GLenum) -> GLenum;
    fn glClearDepthf(d: GLfloat);
    fn glClearStencil(s: GLint);
    fn glColorMask(red: GLboolean, green: GLboolean, blue: GLboolean, alpha: GLboolean);
    fn glCompileShader(shader: GLuint);
    fn glCompressedTexImage2D(target: GLenum, level: GLint, internalformat: GLenum, width: GLsizei, height: GLsizei, border: GLint, image_size: GLsizei, data: *const c_void);
    fn glCompressedTexSubImage2D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, width: GLsizei, height: GLsizei, format: GLenum, image_size: GLsizei, data: *const c_void);
    fn glCopyTexImage2D(target: GLenum, level: GLint, internalformat: GLenum, x: GLint, y: GLint, width: GLsizei, height: GLsizei, border: GLint);
    fn glCopyTexSubImage2D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, x: GLint, y: GLint, width: GLsizei, height: GLsizei);
    fn glCreateProgram() -> GLuint;
    fn glCreateShader(type_: GLenum) -> GLuint;
    fn glCullFace(mode: GLenum);
    fn glDeleteBuffers(n: GLsizei, buffers: *const GLuint);
    fn glDeleteFramebuffers(n: GLsizei, framebuffers: *const GLuint);
    fn glDeleteProgram(program: GLuint);
    fn glDeleteRenderbuffers(n: GLsizei, renderbuffers: *const GLuint);
    fn glDeleteShader(shader: GLuint);
    fn glDeleteTextures(n: GLsizei, textures: *const GLuint);
    fn glDepthFunc(func: GLenum);
    fn glDepthMask(flag: GLboolean);
    fn glDepthRangef(n: GLfloat, f: GLfloat);
    fn glDetachShader(program: GLuint, shader: GLuint);
    fn glDisable(cap: GLenum);
    fn glDisableVertexAttribArray(index: GLuint);
    fn glDrawArrays(mode: GLenum, first: GLint, count: GLsizei);
    fn glDrawElements(mode: GLenum, count: GLsizei, type_: GLenum, indices: *const c_void);
    fn glEnable(cap: GLenum);
    fn glEnableVertexAttribArray(index: GLuint);
    fn glFramebufferRenderbuffer(target: GLenum, attachment: GLenum, renderbuffertarget: GLenum, renderbuffer: GLuint);
    fn glFramebufferTexture2D(target: GLenum, attachment: GLenum, textarget: GLenum, texture: GLuint, level: GLint);
    fn glFrontFace(mode: GLenum);
    fn glGenBuffers(n: GLsizei, buffers: *mut GLuint);
    fn glGenerateMipmap(target: GLenum);
    fn glGenFramebuffers(n: GLsizei, framebuffers: *mut GLuint);
    fn glGenRenderbuffers(n: GLsizei, renderbuffers: *mut GLuint);
    fn glGenTextures(n: GLsizei, textures: *mut GLuint);
    fn glGetActiveAttrib(program: GLuint, index: GLuint, buf_size: GLsizei, length: *mut GLsizei, size: *mut GLint, type_: *mut GLenum, name: *mut GLchar);
    fn glGetActiveUniform(program: GLuint, index: GLuint, buf_size: GLsizei, length: *mut GLsizei, size: *mut GLint, type_: *mut GLenum, name: *mut GLchar);
    fn glGetAttachedShaders(program: GLuint, max_count: GLsizei, count: *mut GLsizei, shaders: *mut GLuint);
    fn glGetAttribLocation(program: GLuint, name: *const GLchar) -> GLint;
    fn glGetBufferParameteriv(target: GLenum, pname: GLenum, params: *mut GLint);
    fn glGetFramebufferAttachmentParameteriv(target: GLenum, attachment: GLenum, pname: GLenum, params: *mut GLint);
    fn glGetProgramiv(program: GLuint, pname: GLenum, params: *mut GLint);
    fn glGetProgramInfoLog(program: GLuint, buf_size: GLsizei, length: *mut GLsizei, info_log: *mut GLchar);
    fn glGetRenderbufferParameteriv(target: GLenum, pname: GLenum, params: *mut GLint);
    fn glGetShaderiv(shader: GLuint, pname: GLenum, params: *mut GLint);
    fn glGetShaderInfoLog(shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, info_log: *mut GLchar);
    fn glGetShaderPrecisionFormat(shadertype: GLenum, precisiontype: GLenum, range: *mut GLint, precision: *mut GLint);
    fn glGetShaderSource(shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, source: *mut GLchar);
    fn glGetTexParameterfv(target: GLenum, pname: GLenum, params: *mut GLfloat);
    fn glGetTexParameteriv(target: GLenum, pname: GLenum, params: *mut GLint);
    fn glGetUniformfv(program: GLuint, location: GLint, params: *mut GLfloat);
    fn glGetUniformiv(program: GLuint, location: GLint, params: *mut GLint);
    fn glGetUniformLocation(program: GLuint, name: *const GLchar) -> GLint;
    fn glGetVertexAttribfv(index: GLuint, pname: GLenum, params: *mut GLfloat);
    fn glGetVertexAttribiv(index: GLuint, pname: GLenum, params: *mut GLint);
    fn glGetVertexAttribPointerv(index: GLuint, pname: GLenum, pointer: *mut *mut c_void);
    fn glHint(target: GLenum, mode: GLenum);
    fn glIsBuffer(buffer: GLuint) -> GLboolean;
    fn glIsEnabled(cap: GLenum) -> GLboolean;
    fn glIsFramebuffer(framebuffer: GLuint) -> GLboolean;
    fn glIsProgram(program: GLuint) -> GLboolean;
    fn glIsRenderbuffer(renderbuffer: GLuint) -> GLboolean;
    fn glIsShader(shader: GLuint) -> GLboolean;
    fn glIsTexture(texture: GLuint) -> GLboolean;
    fn glLineWidth(width: GLfloat);
    fn glLinkProgram(program: GLuint);
    fn glPixelStorei(pname: GLenum, param: GLint);
    fn glPolygonOffset(factor: GLfloat, units: GLfloat);
    fn glReleaseShaderCompiler();
    fn glRenderbufferStorage(target: GLenum, internalformat: GLenum, width: GLsizei, height: GLsizei);
    fn glSampleCoverage(value: GLfloat, invert: GLboolean);
    fn glScissor(x: GLint, y: GLint, width: GLsizei, height: GLsizei);
    fn glShaderBinary(count: GLsizei, shaders: *const GLuint, binary_format: GLenum, binary: *const c_void, length: GLsizei);
    fn glShaderSource(shader: GLuint, count: GLsizei, string: *const *const GLchar, length: *const GLint);
    fn glStencilFunc(func: GLenum, ref_: GLint, mask: GLuint);
    fn glStencilFuncSeparate(face: GLenum, func: GLenum, ref_: GLint, mask: GLuint);
    fn glStencilMask(mask: GLuint);
    fn glStencilMaskSeparate(face: GLenum, mask: GLuint);
    fn glStencilOp(fail: GLenum, zfail: GLenum, zpass: GLenum);
    fn glStencilOpSeparate(face: GLenum, sfail: GLenum, dpfail: GLenum, dppass: GLenum);
    fn glTexImage2D(target: GLenum, level: GLint, internalformat: GLint, width: GLsizei, height: GLsizei, border: GLint, format: GLenum, type_: GLenum, pixels: *const c_void);
    fn glTexParameterf(target: GLenum, pname: GLenum, param: GLfloat);
    fn glTexParameterfv(target: GLenum, pname: GLenum, params: *const GLfloat);
    fn glTexParameteri(target: GLenum, pname: GLenum, param: GLint);
    fn glTexParameteriv(target: GLenum, pname: GLenum, params: *const GLint);
    fn glTexSubImage2D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, width: GLsizei, height: GLsizei, format: GLenum, type_: GLenum, pixels: *const c_void);
    fn glUniform1f(location: GLint, v0: GLfloat);
    fn glUniform1fv(location: GLint, count: GLsizei, value: *const GLfloat);
    fn glUniform1i(location: GLint, v0: GLint);
    fn glUniform1iv(location: GLint, count: GLsizei, value: *const GLint);
    fn glUniform2f(location: GLint, v0: GLfloat, v1: GLfloat);
    fn glUniform2fv(location: GLint, count: GLsizei, value: *const GLfloat);
    fn glUniform2i(location: GLint, v0: GLint, v1: GLint);
    fn glUniform2iv(location: GLint, count: GLsizei, value: *const GLint);
    fn glUniform3f(location: GLint, v0: GLfloat, v1: GLfloat, v2: GLfloat);
    fn glUniform3fv(location: GLint, count: GLsizei, value: *const GLfloat);
    fn glUniform3i(location: GLint, v0: GLint, v1: GLint, v2: GLint);
    fn glUniform3iv(location: GLint, count: GLsizei, value: *const GLint);
    fn glUniform4f(location: GLint, v0: GLfloat, v1: GLfloat, v2: GLfloat, v3: GLfloat);
    fn glUniform4fv(location: GLint, count: GLsizei, value: *const GLfloat);
    fn glUniform4i(location: GLint, v0: GLint, v1: GLint, v2: GLint, v3: GLint);
    fn glUniform4iv(location: GLint, count: GLsizei, value: *const GLint);
    fn glUniformMatrix2fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    fn glUniformMatrix3fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    fn glUniformMatrix4fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    fn glUseProgram(program: GLuint);
    fn glValidateProgram(program: GLuint);
    fn glVertexAttrib1f(index: GLuint, x: GLfloat);
    fn glVertexAttrib1fv(index: GLuint, v: *const GLfloat);
    fn glVertexAttrib2f(index: GLuint, x: GLfloat, y: GLfloat);
    fn glVertexAttrib2fv(index: GLuint, v: *const GLfloat);
    fn glVertexAttrib3f(index: GLuint, x: GLfloat, y: GLfloat, z: GLfloat);
    fn glVertexAttrib3fv(index: GLuint, v: *const GLfloat);
    fn glVertexAttrib4f(index: GLuint, x: GLfloat, y: GLfloat, z: GLfloat, w: GLfloat);
    fn glVertexAttrib4fv(index: GLuint, v: *const GLfloat);
    fn glVertexAttribPointer(index: GLuint, size: GLint, type_: GLenum, normalized: GLboolean, stride: GLsizei, pointer: *const c_void);
}
