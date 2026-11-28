//! The exported GLES2 entry points, with the Khronos signatures of
//! `libc/musl-overlay/include/GLES2/gl2.h`.
//!
//! Ownership: each function only converts C arguments and calls the
//! function of the same name in `gles` over `Global`, the process's driver
//! state and the real device. All GL behavior is there, where the native
//! tests drive it over `FakeDevice`.

use super::*;
use core::ffi::c_void;

#[unsafe(no_mangle)]
pub extern "C" fn glGetError() -> GLenum {
    get_error(&mut Global)
}

#[unsafe(no_mangle)]
pub extern "C" fn glGetString(name: GLenum) -> *const GLubyte {
    get_string(&mut Global, name).map_or(core::ptr::null(), |s| s.as_ptr().cast())
}

/// Writes a query's converted values through `data`, unless it is NULL.
///
/// # Safety
/// `data` is NULL or writable for as many values as the pname has.
unsafe fn store<T: Copy>(data: *mut T, values: ([T; 4], usize)) {
    if data.is_null() {
        return;
    }
    let (values, n) = values;
    for (i, &v) in values[..n].iter().enumerate() {
        unsafe { data.add(i).write(v) };
    }
}

/// # Safety
/// `data` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetBooleanv(pname: GLenum, data: *mut GLboolean) {
    if let Some(v) = get(&mut Global, "glGetBooleanv", pname) {
        unsafe { store(data, v.booleans()) }
    }
}

/// # Safety
/// `data` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetIntegerv(pname: GLenum, data: *mut GLint) {
    if let Some(v) = get(&mut Global, "glGetIntegerv", pname) {
        unsafe { store(data, v.integers()) }
    }
}

/// # Safety
/// `data` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetFloatv(pname: GLenum, data: *mut GLfloat) {
    if let Some(v) = get(&mut Global, "glGetFloatv", pname) {
        unsafe { store(data, v.floats()) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glViewport(x: GLint, y: GLint, width: GLsizei, height: GLsizei) {
    viewport(&mut Global, x, y, width, height)
}

#[unsafe(no_mangle)]
pub extern "C" fn glClearColor(red: GLfloat, green: GLfloat, blue: GLfloat, alpha: GLfloat) {
    clear_color(&mut Global, red, green, blue, alpha)
}

#[unsafe(no_mangle)]
pub extern "C" fn glClear(mask: GLbitfield) {
    clear(&mut Global, mask)
}

/// # Safety
/// `pixels` is NULL or writable for `width * height * 4` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glReadPixels(
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: *mut c_void,
) {
    unsafe { read_pixels(&mut Global, x, y, width, height, format, type_, pixels.cast()) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glFlush() {
    flush(&mut Global)
}

#[unsafe(no_mangle)]
pub extern "C" fn glFinish() {
    finish(&mut Global)
}

// The state calls (GLES 2.0.25 §2-§5): each sets or queries the current
// context's `State`, with no kgpu call.

/// Runs a state setter on the current context; without one it does
/// nothing.
fn set(f: impl FnOnce(&mut State)) {
    state(&mut Global, f);
}

#[unsafe(no_mangle)]
pub extern "C" fn glEnable(cap: GLenum) {
    set(|s| s.enable(cap, true))
}

#[unsafe(no_mangle)]
pub extern "C" fn glDisable(cap: GLenum) {
    set(|s| s.enable(cap, false))
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsEnabled(cap: GLenum) -> GLboolean {
    state(&mut Global, |s| s.is_enabled(cap)).unwrap_or(GL_FALSE)
}

#[unsafe(no_mangle)]
pub extern "C" fn glActiveTexture(texture: GLenum) {
    set(|s| s.active_texture(texture))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindBuffer(target: GLenum, buffer: GLuint) {
    set(|s| s.bind_buffer(target, buffer))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindFramebuffer(target: GLenum, framebuffer: GLuint) {
    set(|s| s.bind_framebuffer(target, framebuffer))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindRenderbuffer(target: GLenum, renderbuffer: GLuint) {
    set(|s| s.bind_renderbuffer(target, renderbuffer))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindTexture(target: GLenum, texture: GLuint) {
    set(|s| s.bind_texture(target, texture))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBlendColor(red: GLfloat, green: GLfloat, blue: GLfloat, alpha: GLfloat) {
    set(|s| s.blend_color(red, green, blue, alpha))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBlendEquation(mode: GLenum) {
    set(|s| s.blend_equation_separate(mode, mode))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBlendEquationSeparate(mode_rgb: GLenum, mode_alpha: GLenum) {
    set(|s| s.blend_equation_separate(mode_rgb, mode_alpha))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBlendFunc(sfactor: GLenum, dfactor: GLenum) {
    set(|s| s.blend_func_separate(sfactor, dfactor, sfactor, dfactor))
}

#[unsafe(no_mangle)]
pub extern "C" fn glBlendFuncSeparate(sfactor_rgb: GLenum, dfactor_rgb: GLenum, sfactor_alpha: GLenum, dfactor_alpha: GLenum) {
    set(|s| s.blend_func_separate(sfactor_rgb, dfactor_rgb, sfactor_alpha, dfactor_alpha))
}

#[unsafe(no_mangle)]
pub extern "C" fn glClearDepthf(d: GLfloat) {
    set(|s| s.clear_depth(d))
}

#[unsafe(no_mangle)]
pub extern "C" fn glClearStencil(s_: GLint) {
    set(|s| s.clear_stencil(s_))
}

#[unsafe(no_mangle)]
pub extern "C" fn glColorMask(red: GLboolean, green: GLboolean, blue: GLboolean, alpha: GLboolean) {
    set(|s| s.color_mask(red, green, blue, alpha))
}

#[unsafe(no_mangle)]
pub extern "C" fn glCullFace(mode: GLenum) {
    set(|s| s.cull_face(mode))
}

#[unsafe(no_mangle)]
pub extern "C" fn glDepthFunc(func: GLenum) {
    set(|s| s.depth_func(func))
}

#[unsafe(no_mangle)]
pub extern "C" fn glDepthMask(flag: GLboolean) {
    set(|s| s.depth_mask(flag))
}

#[unsafe(no_mangle)]
pub extern "C" fn glDepthRangef(n: GLfloat, f: GLfloat) {
    set(|s| s.depth_range(n, f))
}

#[unsafe(no_mangle)]
pub extern "C" fn glFrontFace(mode: GLenum) {
    set(|s| s.front_face(mode))
}

#[unsafe(no_mangle)]
pub extern "C" fn glHint(target: GLenum, mode: GLenum) {
    set(|s| s.hint(target, mode))
}

#[unsafe(no_mangle)]
pub extern "C" fn glLineWidth(width: GLfloat) {
    set(|s| s.line_width(width))
}

#[unsafe(no_mangle)]
pub extern "C" fn glPixelStorei(pname: GLenum, param: GLint) {
    set(|s| s.pixel_store(pname, param))
}

#[unsafe(no_mangle)]
pub extern "C" fn glPolygonOffset(factor: GLfloat, units: GLfloat) {
    set(|s| s.polygon_offset(factor, units))
}

#[unsafe(no_mangle)]
pub extern "C" fn glSampleCoverage(value: GLfloat, invert: GLboolean) {
    set(|s| s.sample_coverage(value, invert != GL_FALSE))
}

#[unsafe(no_mangle)]
pub extern "C" fn glScissor(x: GLint, y: GLint, width: GLsizei, height: GLsizei) {
    set(|s| s.scissor(x, y, width, height))
}

#[unsafe(no_mangle)]
pub extern "C" fn glStencilFunc(func: GLenum, ref_: GLint, mask: GLuint) {
    set(|s| s.stencil_func_separate(GL_FRONT_AND_BACK, func, ref_, mask))
}

#[unsafe(no_mangle)]
pub extern "C" fn glStencilFuncSeparate(face: GLenum, func: GLenum, ref_: GLint, mask: GLuint) {
    set(|s| s.stencil_func_separate(face, func, ref_, mask))
}

#[unsafe(no_mangle)]
pub extern "C" fn glStencilMask(mask: GLuint) {
    set(|s| s.stencil_mask_separate(GL_FRONT_AND_BACK, mask))
}

#[unsafe(no_mangle)]
pub extern "C" fn glStencilMaskSeparate(face: GLenum, mask: GLuint) {
    set(|s| s.stencil_mask_separate(face, mask))
}

#[unsafe(no_mangle)]
pub extern "C" fn glStencilOp(fail: GLenum, zfail: GLenum, zpass: GLenum) {
    set(|s| s.stencil_op_separate(GL_FRONT_AND_BACK, fail, zfail, zpass))
}

#[unsafe(no_mangle)]
pub extern "C" fn glStencilOpSeparate(face: GLenum, sfail: GLenum, dpfail: GLenum, dppass: GLenum) {
    set(|s| s.stencil_op_separate(face, sfail, dpfail, dppass))
}

#[unsafe(no_mangle)]
pub extern "C" fn glUseProgram(program: GLuint) {
    set(|s| s.use_program(program))
}

#[unsafe(no_mangle)]
pub extern "C" fn glEnableVertexAttribArray(index: GLuint) {
    set(|s| s.enable_vertex_attrib_array(index, true))
}

#[unsafe(no_mangle)]
pub extern "C" fn glDisableVertexAttribArray(index: GLuint) {
    set(|s| s.enable_vertex_attrib_array(index, false))
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttribPointer(
    index: GLuint,
    size: GLint,
    type_: GLenum,
    normalized: GLboolean,
    stride: GLsizei,
    pointer: *const c_void,
) {
    set(|s| s.vertex_attrib_pointer(index, size, type_, normalized != GL_FALSE, stride, pointer as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttrib1f(index: GLuint, x: GLfloat) {
    set(|s| s.vertex_attrib(index, [x, 0.0, 0.0, 1.0]))
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttrib2f(index: GLuint, x: GLfloat, y: GLfloat) {
    set(|s| s.vertex_attrib(index, [x, y, 0.0, 1.0]))
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttrib3f(index: GLuint, x: GLfloat, y: GLfloat, z: GLfloat) {
    set(|s| s.vertex_attrib(index, [x, y, z, 1.0]))
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttrib4f(index: GLuint, x: GLfloat, y: GLfloat, z: GLfloat, w: GLfloat) {
    set(|s| s.vertex_attrib(index, [x, y, z, w]))
}

/// # Safety
/// `v` is NULL or readable for 1 float.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glVertexAttrib1fv(index: GLuint, v: *const GLfloat) {
    unsafe { vertex_attrib_v(&mut Global, index, 1, v) }
}

/// # Safety
/// `v` is NULL or readable for 2 floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glVertexAttrib2fv(index: GLuint, v: *const GLfloat) {
    unsafe { vertex_attrib_v(&mut Global, index, 2, v) }
}

/// # Safety
/// `v` is NULL or readable for 3 floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glVertexAttrib3fv(index: GLuint, v: *const GLfloat) {
    unsafe { vertex_attrib_v(&mut Global, index, 3, v) }
}

/// # Safety
/// `v` is NULL or readable for 4 floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glVertexAttrib4fv(index: GLuint, v: *const GLfloat) {
    unsafe { vertex_attrib_v(&mut Global, index, 4, v) }
}

/// # Safety
/// `params` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetVertexAttribfv(index: GLuint, pname: GLenum, params: *mut GLfloat) {
    if let Some(v) = state(&mut Global, |s| s.vertex_attrib_query(index, pname)).flatten() {
        unsafe { store(params, v.floats()) }
    }
}

/// # Safety
/// `params` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetVertexAttribiv(index: GLuint, pname: GLenum, params: *mut GLint) {
    if let Some(v) = state(&mut Global, |s| s.vertex_attrib_query(index, pname)).flatten() {
        unsafe { store(params, v.integers()) }
    }
}

/// # Safety
/// `pointer` is NULL or writable for one pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetVertexAttribPointerv(index: GLuint, pname: GLenum, pointer: *mut *mut c_void) {
    if let Some(p) = state(&mut Global, |s| s.vertex_attrib_pointer_query(index, pname)).flatten()
        && !pointer.is_null()
    {
        unsafe { pointer.write(p as *mut c_void) }
    }
}
