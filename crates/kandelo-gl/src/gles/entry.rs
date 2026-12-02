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
    if let Some(v) = get(&mut Global, pname) {
        unsafe { store(data, v.booleans()) }
    }
}

/// # Safety
/// `data` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetIntegerv(pname: GLenum, data: *mut GLint) {
    if let Some(v) = get(&mut Global, pname) {
        unsafe { store(data, v.integers()) }
    }
}

/// # Safety
/// `data` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetFloatv(pname: GLenum, data: *mut GLfloat) {
    if let Some(v) = get(&mut Global, pname) {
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

/// # Safety
/// `data` is NULL or writable for `buf_size` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn glReadnPixelsEXT(
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    buf_size: GLsizei,
    data: *mut c_void,
) {
    unsafe { readn_pixels(&mut Global, x, y, width, height, format, type_, buf_size, data.cast()) }
}

/// `glGetGraphicsResetStatusEXT`: answered from the model (no kgpu call).
#[unsafe(no_mangle)]
pub extern "C" fn glGetGraphicsResetStatusEXT() -> GLenum {
    graphics_reset_status(&mut Global)
}

// GL_KHR_robustness on ES 2.0 (slice 7 Open decision 2): the KHR-suffixed
// forms of EXT_robustness's four, with the same behavior. Its fifth,
// glGetnUniformuivKHR, is not defined: the extension's "Dependencies on
// OpenGL ES" removes every reference to it without ES 3.0, and ES 2.0 has
// no unsigned uniforms for it to read.

/// `glGetGraphicsResetStatusKHR`: answered from the model (no kgpu call).
#[unsafe(no_mangle)]
pub extern "C" fn glGetGraphicsResetStatusKHR() -> GLenum {
    graphics_reset_status(&mut Global)
}

/// # Safety
/// `data` is NULL or writable for `buf_size` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn glReadnPixelsKHR(
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    buf_size: GLsizei,
    data: *mut c_void,
) {
    unsafe { readn_pixels(&mut Global, x, y, width, height, format, type_, buf_size, data.cast()) }
}

/// # Safety
/// `params` is NULL or writable for `buf_size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetnUniformfvKHR(program: GLuint, location: GLint, buf_size: GLsizei, params: *mut GLfloat) {
    unsafe { uniform::getn_uniform_fv(&mut Global, program, location, buf_size, params) }
}

/// # Safety
/// `params` is NULL or writable for `buf_size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetnUniformivKHR(program: GLuint, location: GLint, buf_size: GLsizei, params: *mut GLint) {
    unsafe { uniform::getn_uniform_iv(&mut Global, program, location, buf_size, params) }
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
    use_program(&mut Global, program)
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

// Textures (GLES 2.0.25 §3.7): each GL call goes to `gles::texture`.

/// # Safety
/// `textures` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenTextures(n: GLsizei, textures: *mut GLuint) {
    unsafe { gen_textures(&mut Global, n, textures) }
}

/// # Safety
/// `textures` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteTextures(n: GLsizei, textures: *const GLuint) {
    unsafe { delete_textures(&mut Global, n, textures) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsTexture(texture: GLuint) -> GLboolean {
    is_texture(&mut Global, texture)
}

/// # Safety
/// `pixels` is NULL or readable for the image GLES 2.0 §3.6.2 describes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexImage2D(
    target: GLenum,
    level: GLint,
    internalformat: GLint,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
    format: GLenum,
    type_: GLenum,
    pixels: *const c_void,
) {
    unsafe {
        tex_image_2d(&mut Global, target, level, internalformat, width, height, border, format, type_, pixels.cast())
    }
}

/// # Safety
/// `pixels` is NULL or readable for the image GLES 2.0 §3.6.2 describes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexSubImage2D(
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: *const c_void,
) {
    unsafe {
        tex_sub_image_2d(&mut Global, target, level, xoffset, yoffset, width, height, format, type_, pixels.cast())
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glCopyTexImage2D(
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
) {
    copy_tex_image_2d(&mut Global, target, level, internalformat, x, y, width, height, border)
}

#[unsafe(no_mangle)]
pub extern "C" fn glCopyTexSubImage2D(
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
) {
    copy_tex_sub_image_2d(&mut Global, target, level, xoffset, yoffset, x, y, width, height)
}

/// Never reads `data`: no compressed format is supported.
#[unsafe(no_mangle)]
pub extern "C" fn glCompressedTexImage2D(
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
    image_size: GLsizei,
    data: *const c_void,
) {
    unsafe {
        compressed_tex_image_2d(&mut Global, target, level, internalformat, width, height, border, image_size, data.cast())
    }
}

/// Never reads `data`: no compressed format is supported.
#[unsafe(no_mangle)]
pub extern "C" fn glCompressedTexSubImage2D(
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    image_size: GLsizei,
    data: *const c_void,
) {
    unsafe {
        compressed_tex_sub_image_2d(
            &mut Global, target, level, xoffset, yoffset, width, height, format, image_size, data.cast(),
        )
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glTexParameteri(target: GLenum, pname: GLenum, param: GLint) {
    tex_parameter_i(&mut Global, target, pname, param)
}

#[unsafe(no_mangle)]
pub extern "C" fn glTexParameterf(target: GLenum, pname: GLenum, param: GLfloat) {
    tex_parameter_f(&mut Global, target, pname, param)
}

/// # Safety
/// `params` is NULL or readable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexParameteriv(target: GLenum, pname: GLenum, params: *const GLint) {
    // A NULL array is undefined in GLES; the driver never reads through
    // one (a Kandelo choice, as glReadPixels').
    if params.is_null() {
        return null_array(&mut Global);
    }
    tex_parameter_i(&mut Global, target, pname, unsafe { params.read_unaligned() })
}

/// # Safety
/// `params` is NULL or readable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexParameterfv(target: GLenum, pname: GLenum, params: *const GLfloat) {
    if params.is_null() {
        return null_array(&mut Global);
    }
    tex_parameter_f(&mut Global, target, pname, unsafe { params.read_unaligned() })
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetTexParameteriv(target: GLenum, pname: GLenum, params: *mut GLint) {
    if let Some(v) = get_tex_parameter(&mut Global, target, pname) {
        unsafe { store(params, v.integers()) }
    }
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetTexParameterfv(target: GLenum, pname: GLenum, params: *mut GLfloat) {
    if let Some(v) = get_tex_parameter(&mut Global, target, pname) {
        unsafe { store(params, v.floats()) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glGenerateMipmap(target: GLenum) {
    generate_mipmap_target(&mut Global, target)
}

/// Records `GL_INVALID_VALUE` for a NULL array argument.
fn null_array(g: &mut impl Gpu) {
    state(g, |s| s.set_error(GL_INVALID_VALUE));
}

// Buffer objects (GLES 2.0.25 §2.9): each GL call goes to `gles::buffer`.

/// # Safety
/// `buffers` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenBuffers(n: GLsizei, buffers: *mut GLuint) {
    unsafe { gen_buffers(&mut Global, n, buffers) }
}

/// # Safety
/// `buffers` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteBuffers(n: GLsizei, buffers: *const GLuint) {
    unsafe { delete_buffers(&mut Global, n, buffers) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsBuffer(buffer: GLuint) -> GLboolean {
    is_buffer(&mut Global, buffer)
}

/// # Safety
/// `data` is NULL or readable for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glBufferData(target: GLenum, size: GLsizeiptr, data: *const c_void, usage: GLenum) {
    unsafe { buffer_data(&mut Global, target, size, data, usage) }
}

/// # Safety
/// `data` is NULL or readable for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glBufferSubData(target: GLenum, offset: GLintptr, size: GLsizeiptr, data: *const c_void) {
    unsafe { buffer_sub_data(&mut Global, target, offset, size, data) }
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetBufferParameteriv(target: GLenum, pname: GLenum, params: *mut GLint) {
    if let Some(v) = get_buffer_parameter(&mut Global, target, pname) {
        unsafe { store(params, ([v, 0, 0, 0], 1)) }
    }
}

// Renderbuffers and framebuffer objects (`gles::framebuffer`).

/// # Safety
/// `framebuffers` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenFramebuffers(n: GLsizei, framebuffers: *mut GLuint) {
    unsafe { gen_framebuffers(&mut Global, n, framebuffers) }
}

/// # Safety
/// `framebuffers` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteFramebuffers(n: GLsizei, framebuffers: *const GLuint) {
    unsafe { delete_framebuffers(&mut Global, n, framebuffers) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsFramebuffer(framebuffer: GLuint) -> GLboolean {
    is_framebuffer(&mut Global, framebuffer)
}

#[unsafe(no_mangle)]
pub extern "C" fn glCheckFramebufferStatus(target: GLenum) -> GLenum {
    check_framebuffer_status(&mut Global, target)
}

/// # Safety
/// `renderbuffers` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenRenderbuffers(n: GLsizei, renderbuffers: *mut GLuint) {
    unsafe { gen_renderbuffers(&mut Global, n, renderbuffers) }
}

/// # Safety
/// `renderbuffers` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteRenderbuffers(n: GLsizei, renderbuffers: *const GLuint) {
    unsafe { delete_renderbuffers(&mut Global, n, renderbuffers) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsRenderbuffer(renderbuffer: GLuint) -> GLboolean {
    is_renderbuffer(&mut Global, renderbuffer)
}

#[unsafe(no_mangle)]
pub extern "C" fn glRenderbufferStorage(target: GLenum, internalformat: GLenum, width: GLsizei, height: GLsizei) {
    renderbuffer_storage(&mut Global, target, internalformat, width, height)
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetRenderbufferParameteriv(target: GLenum, pname: GLenum, params: *mut GLint) {
    if let Some(v) = get_renderbuffer_parameter(&mut Global, target, pname) {
        unsafe { store(params, ([v, 0, 0, 0], 1)) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glFramebufferRenderbuffer(target: GLenum, attachment: GLenum, renderbuffertarget: GLenum, renderbuffer: GLuint) {
    framebuffer_renderbuffer(&mut Global, target, attachment, renderbuffertarget, renderbuffer)
}

#[unsafe(no_mangle)]
pub extern "C" fn glFramebufferTexture2D(target: GLenum, attachment: GLenum, textarget: GLenum, texture: GLuint, level: GLint) {
    framebuffer_texture_2d(&mut Global, target, attachment, textarget, texture, level)
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetFramebufferAttachmentParameteriv(target: GLenum, attachment: GLenum, pname: GLenum, params: *mut GLint) {
    if let Some(v) = get_framebuffer_attachment_parameter(&mut Global, target, attachment, pname) {
        unsafe { store(params, ([v, 0, 0, 0], 1)) }
    }
}

// Shaders and programs (GLES 2.0.25 §2.10, §6.1.8): each GL call goes to
// `gles::program`.

#[unsafe(no_mangle)]
pub extern "C" fn glCreateShader(type_: GLenum) -> GLuint {
    create_shader(&mut Global, type_)
}

#[unsafe(no_mangle)]
pub extern "C" fn glDeleteShader(shader: GLuint) {
    delete_shader(&mut Global, shader)
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsShader(shader: GLuint) -> GLboolean {
    is_shader(&mut Global, shader)
}

/// # Safety
/// `string` is NULL or readable for `count` strings, each NUL-terminated
/// or as long as its `length` entry; `length` is NULL or readable for
/// `count` integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glShaderSource(shader: GLuint, count: GLsizei, string: *const *const GLchar, length: *const GLint) {
    unsafe { shader_source(&mut Global, shader, count, string, length) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glCompileShader(shader: GLuint) {
    compile_shader(&mut Global, shader)
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetShaderiv(shader: GLuint, pname: GLenum, params: *mut GLint) {
    if let Some(v) = get_shader(&mut Global, shader, pname) {
        unsafe { store(params, ([v, 0, 0, 0], 1)) }
    }
}

/// # Safety
/// `info_log` is NULL or writable for `buf_size` bytes; `length` is NULL
/// or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetShaderInfoLog(shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, info_log: *mut GLchar) {
    unsafe { get_shader_info_log(&mut Global, shader, buf_size, length, info_log) }
}

/// # Safety
/// `source` is NULL or writable for `buf_size` bytes; `length` is NULL or
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetShaderSource(shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, source: *mut GLchar) {
    unsafe { get_shader_source(&mut Global, shader, buf_size, length, source) }
}

/// # Safety
/// `range` is NULL or writable for two values, `precision` NULL or
/// writable for one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetShaderPrecisionFormat(
    shadertype: GLenum,
    precisiontype: GLenum,
    range: *mut GLint,
    precision: *mut GLint,
) {
    if let Some(([low, high], bits)) = shader_precision_format(&mut Global, shadertype, precisiontype) {
        unsafe {
            store(range, ([low, high, 0, 0], 2));
            store(precision, ([bits, 0, 0, 0], 1));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glReleaseShaderCompiler() {
    release_shader_compiler(&mut Global)
}

/// Never reads its arrays: no binary format is supported.
#[unsafe(no_mangle)]
pub extern "C" fn glShaderBinary(
    count: GLsizei,
    shaders: *const GLuint,
    binary_format: GLenum,
    binary: *const c_void,
    length: GLsizei,
) {
    shader_binary(&mut Global, count, shaders, binary_format, binary, length)
}

#[unsafe(no_mangle)]
pub extern "C" fn glCreateProgram() -> GLuint {
    create_program(&mut Global)
}

#[unsafe(no_mangle)]
pub extern "C" fn glDeleteProgram(program: GLuint) {
    delete_program(&mut Global, program)
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsProgram(program: GLuint) -> GLboolean {
    is_program(&mut Global, program)
}

#[unsafe(no_mangle)]
pub extern "C" fn glAttachShader(program: GLuint, shader: GLuint) {
    attach_shader(&mut Global, program, shader)
}

#[unsafe(no_mangle)]
pub extern "C" fn glDetachShader(program: GLuint, shader: GLuint) {
    detach_shader(&mut Global, program, shader)
}

/// # Safety
/// `shaders` is NULL or writable for `max_count` names; `count` is NULL or
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetAttachedShaders(program: GLuint, max_count: GLsizei, count: *mut GLsizei, shaders: *mut GLuint) {
    unsafe { get_attached_shaders(&mut Global, program, max_count, count, shaders) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glLinkProgram(program: GLuint) {
    link_program(&mut Global, program)
}

#[unsafe(no_mangle)]
pub extern "C" fn glValidateProgram(program: GLuint) {
    validate_program(&mut Global, program)
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetProgramiv(program: GLuint, pname: GLenum, params: *mut GLint) {
    if let Some(v) = get_program(&mut Global, program, pname) {
        unsafe { store(params, ([v, 0, 0, 0], 1)) }
    }
}

/// # Safety
/// `info_log` is NULL or writable for `buf_size` bytes; `length` is NULL
/// or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetProgramInfoLog(program: GLuint, buf_size: GLsizei, length: *mut GLsizei, info_log: *mut GLchar) {
    unsafe { get_program_info_log(&mut Global, program, buf_size, length, info_log) }
}

/// # Safety
/// `name` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glBindAttribLocation(program: GLuint, index: GLuint, name: *const GLchar) {
    unsafe { bind_attrib_location(&mut Global, program, index, name) }
}

/// # Safety
/// `name` is NULL or writable for `buf_size` bytes; `length`, `size` and
/// `type_` are each NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetActiveAttrib(
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    size: *mut GLint,
    type_: *mut GLenum,
    name: *mut GLchar,
) {
    unsafe { get_active_attrib(&mut Global, program, index, buf_size, length, size, type_, name) }
}

/// # Safety
/// As `glGetActiveAttrib`'s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetActiveUniform(
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    size: *mut GLint,
    type_: *mut GLenum,
    name: *mut GLchar,
) {
    unsafe { get_active_uniform(&mut Global, program, index, buf_size, length, size, type_, name) }
}

/// # Safety
/// `name` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetAttribLocation(program: GLuint, name: *const GLchar) -> GLint {
    unsafe { get_attrib_location(&mut Global, program, name) }
}

/// # Safety
/// `name` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetUniformLocation(program: GLuint, name: *const GLchar) -> GLint {
    unsafe { get_uniform_location(&mut Global, program, name) }
}

// Uniforms (§2.10.4, §6.1.8): each sets or queries the executable's values
// in the model (`uniform`), with no kgpu call.

/// # Safety
/// `params` is NULL or writable for as many floats as the uniform has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetUniformfv(program: GLuint, location: GLint, params: *mut GLfloat) {
    unsafe { get_uniform_fv(&mut Global, program, location, params) }
}

/// # Safety
/// `params` is NULL or writable for as many integers as the uniform has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetUniformiv(program: GLuint, location: GLint, params: *mut GLint) {
    unsafe { get_uniform_iv(&mut Global, program, location, params) }
}

/// # Safety
/// `params` is NULL or writable for `buf_size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetnUniformfvEXT(program: GLuint, location: GLint, buf_size: GLsizei, params: *mut GLfloat) {
    unsafe { uniform::getn_uniform_fv(&mut Global, program, location, buf_size, params) }
}

/// # Safety
/// `params` is NULL or writable for `buf_size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetnUniformivEXT(program: GLuint, location: GLint, buf_size: GLsizei, params: *mut GLint) {
    unsafe { uniform::getn_uniform_iv(&mut Global, program, location, buf_size, params) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform1f(location: GLint, v0: GLfloat) {
    uniform_f(&mut Global, location, 1, [v0, 0.0, 0.0, 0.0])
}

/// # Safety
/// `value` is NULL or readable for `count * 1` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform1fv(location: GLint, count: GLsizei, value: *const GLfloat) {
    unsafe { uniform_fv(&mut Global, location, 1, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform1i(location: GLint, v0: GLint) {
    uniform_i(&mut Global, location, 1, [v0, 0, 0, 0])
}

/// # Safety
/// `value` is NULL or readable for `count * 1` integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform1iv(location: GLint, count: GLsizei, value: *const GLint) {
    unsafe { uniform_iv(&mut Global, location, 1, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform2f(location: GLint, v0: GLfloat, v1: GLfloat) {
    uniform_f(&mut Global, location, 2, [v0, v1, 0.0, 0.0])
}

/// # Safety
/// `value` is NULL or readable for `count * 2` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform2fv(location: GLint, count: GLsizei, value: *const GLfloat) {
    unsafe { uniform_fv(&mut Global, location, 2, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform2i(location: GLint, v0: GLint, v1: GLint) {
    uniform_i(&mut Global, location, 2, [v0, v1, 0, 0])
}

/// # Safety
/// `value` is NULL or readable for `count * 2` integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform2iv(location: GLint, count: GLsizei, value: *const GLint) {
    unsafe { uniform_iv(&mut Global, location, 2, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform3f(location: GLint, v0: GLfloat, v1: GLfloat, v2: GLfloat) {
    uniform_f(&mut Global, location, 3, [v0, v1, v2, 0.0])
}

/// # Safety
/// `value` is NULL or readable for `count * 3` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform3fv(location: GLint, count: GLsizei, value: *const GLfloat) {
    unsafe { uniform_fv(&mut Global, location, 3, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform3i(location: GLint, v0: GLint, v1: GLint, v2: GLint) {
    uniform_i(&mut Global, location, 3, [v0, v1, v2, 0])
}

/// # Safety
/// `value` is NULL or readable for `count * 3` integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform3iv(location: GLint, count: GLsizei, value: *const GLint) {
    unsafe { uniform_iv(&mut Global, location, 3, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform4f(location: GLint, v0: GLfloat, v1: GLfloat, v2: GLfloat, v3: GLfloat) {
    uniform_f(&mut Global, location, 4, [v0, v1, v2, v3])
}

/// # Safety
/// `value` is NULL or readable for `count * 4` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform4fv(location: GLint, count: GLsizei, value: *const GLfloat) {
    unsafe { uniform_fv(&mut Global, location, 4, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform4i(location: GLint, v0: GLint, v1: GLint, v2: GLint, v3: GLint) {
    uniform_i(&mut Global, location, 4, [v0, v1, v2, v3])
}

/// # Safety
/// `value` is NULL or readable for `count * 4` integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform4iv(location: GLint, count: GLsizei, value: *const GLint) {
    unsafe { uniform_iv(&mut Global, location, 4, count, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 4` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix2fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat) {
    unsafe { uniform_matrix_fv(&mut Global, location, 2, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 9` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix3fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat) {
    unsafe { uniform_matrix_fv(&mut Global, location, 3, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 16` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix4fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat) {
    unsafe { uniform_matrix_fv(&mut Global, location, 4, count, transpose, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glDrawArrays(mode: GLenum, first: GLint, count: GLsizei) {
    super::draw::draw_arrays(&mut Global, mode, first, count)
}

/// # Safety
/// With no element buffer bound, `indices` is readable for `count`
/// indices of `type_` (`gles::draw::draw_elements`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDrawElements(mode: GLenum, count: GLsizei, type_: GLenum, indices: *const c_void) {
    // SAFETY: as the contract says.
    unsafe { super::draw::draw_elements(&mut Global, mode, count, type_, indices) }
}
