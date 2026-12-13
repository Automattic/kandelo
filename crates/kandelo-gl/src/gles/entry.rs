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

#[unsafe(no_mangle)]
pub extern "C" fn glGetStringi(name: GLenum, index: GLuint) -> *const GLubyte {
    get_string_i(&mut Global, name, index).map_or(core::ptr::null(), |s| s.as_ptr().cast())
}

/// Writes a query's converted values through `data`, unless it is NULL.
///
/// # Safety
/// `data` is NULL or writable for as many values as the pname has.
unsafe fn store<T: Copy, const N: usize>(data: *mut T, values: ([T; N], usize)) {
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
pub unsafe extern "C" fn glGetInteger64v(pname: GLenum, data: *mut GLint64) {
    if let Some(v) = get_es3(&mut Global, pname) {
        unsafe { store(data, v.integers64()) }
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
    bind_buffer(&mut Global, target, buffer)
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
    vertex_attrib_pointer(&mut Global, index, size, type_, normalized != GL_FALSE, stride, pointer as usize)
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

/// # Safety
/// `data` is NULL, an offset into the bound pixel unpack buffer, or
/// readable for `image_size` bytes (`compressed_tex_image_2d`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glCompressedTexImage2D(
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

/// # Safety
/// As `glCompressedTexImage2D`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glCompressedTexSubImage2D(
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

/// # Safety
/// As `glCompressedTexImage2D` (`compressed_tex_image_3d`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glCompressedTexImage3D(
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    border: GLint,
    image_size: GLsizei,
    data: *const c_void,
) {
    unsafe {
        compressed_tex_image_3d(
            &mut Global, target, level, internalformat, width, height, depth, border, image_size, data.cast(),
        )
    }
}

/// # Safety
/// As `glCompressedTexImage2D` (`compressed_tex_sub_image_3d`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glCompressedTexSubImage3D(
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    zoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    format: GLenum,
    image_size: GLsizei,
    data: *const c_void,
) {
    unsafe {
        compressed_tex_sub_image_3d(
            &mut Global, target, level, xoffset, yoffset, zoffset, width, height, depth, format, image_size,
            data.cast(),
        )
    }
}

/// # Safety
/// `pixels` is NULL, an offset into the bound pixel unpack buffer, or
/// readable for the image under the unpack state (`tex_image_3d`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexImage3D(
    target: GLenum,
    level: GLint,
    internalformat: GLint,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    border: GLint,
    format: GLenum,
    type_: GLenum,
    pixels: *const c_void,
) {
    unsafe {
        tex_image_3d(
            &mut Global, target, level, internalformat, width, height, depth, border, format, type_, pixels.cast(),
        )
    }
}

/// # Safety
/// As `glTexImage3D`, for the region (`tex_sub_image_3d`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexSubImage3D(
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    zoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: *const c_void,
) {
    // SAFETY: as this function's.
    unsafe {
        tex_sub_image_3d(
            &mut Global, target, level, xoffset, yoffset, zoffset, width, height, depth, format, type_,
            pixels.cast(),
        )
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn glCopyTexSubImage3D(
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    zoffset: GLint,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
) {
    copy_tex_sub_image_3d(&mut Global, target, level, xoffset, yoffset, zoffset, x, y, width, height)
}

#[unsafe(no_mangle)]
pub extern "C" fn glTexStorage2D(
    target: GLenum,
    levels: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    tex_storage_2d(&mut Global, target, levels, internalformat, width, height)
}

#[unsafe(no_mangle)]
pub extern "C" fn glTexStorage3D(
    target: GLenum,
    levels: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
) {
    tex_storage_3d(&mut Global, target, levels, internalformat, width, height, depth)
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

// OpenGL ES 3.0's buffer calls (ES 3.0.6 §2.10): an ES 2.0 context
// refuses each with `GL_INVALID_OPERATION`.

#[unsafe(no_mangle)]
pub extern "C" fn glCopyBufferSubData(
    read_target: GLenum,
    write_target: GLenum,
    read_offset: GLintptr,
    write_offset: GLintptr,
    size: GLsizeiptr,
) {
    copy_buffer_sub_data(&mut Global, read_target, write_target, read_offset, write_offset, size)
}

#[unsafe(no_mangle)]
pub extern "C" fn glMapBufferRange(
    target: GLenum,
    offset: GLintptr,
    length: GLsizeiptr,
    access: GLbitfield,
) -> *mut c_void {
    map_buffer_range(&mut Global, target, offset, length, access)
}

#[unsafe(no_mangle)]
pub extern "C" fn glFlushMappedBufferRange(target: GLenum, offset: GLintptr, length: GLsizeiptr) {
    flush_mapped_buffer_range(&mut Global, target, offset, length)
}

#[unsafe(no_mangle)]
pub extern "C" fn glUnmapBuffer(target: GLenum) -> GLboolean {
    unmap_buffer(&mut Global, target)
}

/// # Safety
/// `params` is NULL or writable for one pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetBufferPointerv(target: GLenum, pname: GLenum, params: *mut *mut c_void) {
    if let Some(pointer) = get_buffer_pointer(&mut Global, target, pname) {
        unsafe { store(params, ([pointer; 4], 1)) }
    }
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetBufferParameteri64v(target: GLenum, pname: GLenum, params: *mut GLint64) {
    if let Some(v) = get_buffer_parameter64(&mut Global, target, pname) {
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

#[unsafe(no_mangle)]
pub extern "C" fn glFramebufferTextureLayer(
    target: GLenum,
    attachment: GLenum,
    texture: GLuint,
    level: GLint,
    layer: GLint,
) {
    framebuffer_texture_layer(&mut Global, target, attachment, texture, level, layer)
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

/// Writes nothing: there are no program binaries.
#[unsafe(no_mangle)]
pub extern "C" fn glGetProgramBinary(
    program: GLuint,
    _buf_size: GLsizei,
    _length: *mut GLsizei,
    _binary_format: *mut GLenum,
    _binary: *mut c_void,
) {
    super::program::get_program_binary(&mut Global, program)
}

/// Never reads its binary: no binary format is supported.
#[unsafe(no_mangle)]
pub extern "C" fn glProgramBinary(program: GLuint, _binary_format: GLenum, _binary: *const c_void, _length: GLsizei) {
    super::program::program_binary(&mut Global, program)
}

#[unsafe(no_mangle)]
pub extern "C" fn glProgramParameteri(program: GLuint, pname: GLenum, value: GLint) {
    super::program::program_parameteri(&mut Global, program, pname, value)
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

/// # Safety
/// `name` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetFragDataLocation(program: GLuint, name: *const GLchar) -> GLint {
    unsafe { get_frag_data_location(&mut Global, program, name) }
}

// OpenGL ES 3.0's transform feedback varyings (ES 3.0.6 §2.15.2): program
// state the next link reads (`gles::program`). Capturing them (transform
// feedback objects, buffers and Begin/End) is not modeled yet.

/// # Safety
/// `varyings` is NULL or readable for `count` pointers, each NULL or a
/// NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTransformFeedbackVaryings(
    program: GLuint,
    count: GLsizei,
    varyings: *const *const GLchar,
    buffer_mode: GLenum,
) {
    unsafe { transform_feedback_varyings(&mut Global, program, count, varyings, buffer_mode) }
}

/// # Safety
/// As `glGetActiveAttrib`'s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetTransformFeedbackVarying(
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    size: *mut GLsizei,
    type_: *mut GLenum,
    name: *mut GLchar,
) {
    unsafe { get_transform_feedback_varying(&mut Global, program, index, buf_size, length, size, type_, name) }
}

// Uniform blocks (OpenGL ES 3.0.6 §2.12.6, §6.1.12).

/// # Safety
/// `uniform_names` is NULL or readable for `uniform_count` pointers, each
/// NULL or a NUL-terminated string; `uniform_indices` is NULL or writable
/// for `uniform_count` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetUniformIndices(
    program: GLuint,
    uniform_count: GLsizei,
    uniform_names: *const *const GLchar,
    uniform_indices: *mut GLuint,
) {
    unsafe { get_uniform_indices(&mut Global, program, uniform_count, uniform_names, uniform_indices) }
}

/// # Safety
/// `uniform_indices` is NULL or readable for `uniform_count` values;
/// `params` is NULL or writable for `uniform_count` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetActiveUniformsiv(
    program: GLuint,
    uniform_count: GLsizei,
    uniform_indices: *const GLuint,
    pname: GLenum,
    params: *mut GLint,
) {
    unsafe { get_active_uniformsiv(&mut Global, program, uniform_count, uniform_indices, pname, params) }
}

/// # Safety
/// `uniform_block_name` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetUniformBlockIndex(program: GLuint, uniform_block_name: *const GLchar) -> GLuint {
    unsafe { get_uniform_block_index(&mut Global, program, uniform_block_name) }
}

/// # Safety
/// `params` is NULL or writable for the values `pname` answers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetActiveUniformBlockiv(
    program: GLuint,
    uniform_block_index: GLuint,
    pname: GLenum,
    params: *mut GLint,
) {
    unsafe { get_active_uniform_blockiv(&mut Global, program, uniform_block_index, pname, params) }
}

/// # Safety
/// `uniform_block_name` is NULL or writable for `buf_size` bytes; `length`
/// is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetActiveUniformBlockName(
    program: GLuint,
    uniform_block_index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    uniform_block_name: *mut GLchar,
) {
    let (index, name) = (uniform_block_index, uniform_block_name);
    unsafe { get_active_uniform_block_name(&mut Global, program, index, buf_size, length, name) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniformBlockBinding(program: GLuint, uniform_block_index: GLuint, uniform_block_binding: GLuint) {
    super::uniform_block_binding(&mut Global, program, uniform_block_index, uniform_block_binding)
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

// OpenGL ES 3.0's uniform commands (§2.12.6, §6.1.12): an ES 2.0 context
// refuses each with `GL_INVALID_OPERATION`.

/// # Safety
/// `params` is NULL or writable for as many unsigned integers as the
/// uniform has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetUniformuiv(program: GLuint, location: GLint, params: *mut GLuint) {
    unsafe { get_uniform_uiv(&mut Global, program, location, params) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform1ui(location: GLint, v0: GLuint) {
    uniform_ui(&mut Global, location, 1, [v0, 0, 0, 0])
}

/// # Safety
/// `value` is NULL or readable for `count * 1` unsigned integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform1uiv(location: GLint, count: GLsizei, value: *const GLuint) {
    unsafe { uniform_uiv(&mut Global, location, 1, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform2ui(location: GLint, v0: GLuint, v1: GLuint) {
    uniform_ui(&mut Global, location, 2, [v0, v1, 0, 0])
}

/// # Safety
/// `value` is NULL or readable for `count * 2` unsigned integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform2uiv(location: GLint, count: GLsizei, value: *const GLuint) {
    unsafe { uniform_uiv(&mut Global, location, 2, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform3ui(location: GLint, v0: GLuint, v1: GLuint, v2: GLuint) {
    uniform_ui(&mut Global, location, 3, [v0, v1, v2, 0])
}

/// # Safety
/// `value` is NULL or readable for `count * 3` unsigned integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform3uiv(location: GLint, count: GLsizei, value: *const GLuint) {
    unsafe { uniform_uiv(&mut Global, location, 3, count, value) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glUniform4ui(location: GLint, v0: GLuint, v1: GLuint, v2: GLuint, v3: GLuint) {
    uniform_ui(&mut Global, location, 4, [v0, v1, v2, v3])
}

/// # Safety
/// `value` is NULL or readable for `count * 4` unsigned integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniform4uiv(location: GLint, count: GLsizei, value: *const GLuint) {
    unsafe { uniform_uiv(&mut Global, location, 4, count, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 6` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix2x3fv(
    location: GLint,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform_matrix_nm_fv(&mut Global, location, 2, 3, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 6` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix3x2fv(
    location: GLint,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform_matrix_nm_fv(&mut Global, location, 3, 2, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 8` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix2x4fv(
    location: GLint,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform_matrix_nm_fv(&mut Global, location, 2, 4, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 8` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix4x2fv(
    location: GLint,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform_matrix_nm_fv(&mut Global, location, 4, 2, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 12` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix3x4fv(
    location: GLint,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform_matrix_nm_fv(&mut Global, location, 3, 4, count, transpose, value) }
}

/// # Safety
/// `value` is NULL or readable for `count * 12` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glUniformMatrix4x3fv(
    location: GLint,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform_matrix_nm_fv(&mut Global, location, 4, 3, count, transpose, value) }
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

// OpenGL ES 3.0's vertex array objects (§2.10): each GL call goes to
// `gles::vertex_array`, and an ES 2.0 context refuses it with
// `GL_INVALID_OPERATION`.

/// # Safety
/// `arrays` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenVertexArrays(n: GLsizei, arrays: *mut GLuint) {
    unsafe { gen_vertex_arrays(&mut Global, n, arrays) }
}

/// # Safety
/// `arrays` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteVertexArrays(n: GLsizei, arrays: *const GLuint) {
    unsafe { delete_vertex_arrays(&mut Global, n, arrays) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindVertexArray(array: GLuint) {
    bind_vertex_array(&mut Global, array)
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsVertexArray(array: GLuint) -> GLboolean {
    is_vertex_array(&mut Global, array)
}

// OpenGL ES 3.0's integer attributes, divisors and instanced draws (ES
// 3.0.6 §2.8, §2.9, §2.9.3): each GL call goes to `gles::vertex_array` or
// `gles::draw`, and an ES 2.0 context refuses it with
// `GL_INVALID_OPERATION`.

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttribIPointer(
    index: GLuint,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: *const c_void,
) {
    vertex_attrib_i_pointer(&mut Global, index, size, type_, stride, pointer as usize)
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttribI4i(index: GLuint, x: GLint, y: GLint, z: GLint, w: GLint) {
    vertex_attrib_i(&mut Global, index, state::ValueKind::Int, [x as u32, y as u32, z as u32, w as u32])
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttribI4ui(index: GLuint, x: GLuint, y: GLuint, z: GLuint, w: GLuint) {
    vertex_attrib_i(&mut Global, index, state::ValueKind::Uint, [x, y, z, w])
}

/// # Safety
/// `v` is NULL or readable for 4 integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glVertexAttribI4iv(index: GLuint, v: *const GLint) {
    unsafe { vertex_attrib_i_v(&mut Global, index, state::ValueKind::Int, v.cast()) }
}

/// # Safety
/// `v` is NULL or readable for 4 integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glVertexAttribI4uiv(index: GLuint, v: *const GLuint) {
    unsafe { vertex_attrib_i_v(&mut Global, index, state::ValueKind::Uint, v) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glVertexAttribDivisor(index: GLuint, divisor: GLuint) {
    vertex_attrib_divisor(&mut Global, index, divisor)
}

/// # Safety
/// `params` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetVertexAttribIiv(index: GLuint, pname: GLenum, params: *mut GLint) {
    if let Some((v, n)) = get_vertex_attrib_i(&mut Global, index, pname) {
        unsafe { store(params, (v.map(|b| b as GLint), n)) }
    }
}

/// # Safety
/// `params` is NULL or writable for as many values as `pname` has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetVertexAttribIuiv(index: GLuint, pname: GLenum, params: *mut GLuint) {
    if let Some(v) = get_vertex_attrib_i(&mut Global, index, pname) {
        unsafe { store(params, v) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn glDrawArraysInstanced(mode: GLenum, first: GLint, count: GLsizei, instancecount: GLsizei) {
    super::draw::draw_arrays_instanced(&mut Global, mode, first, count, instancecount)
}

/// # Safety
/// With no element buffer bound, `indices` is readable for `count`
/// indices of `type_` (`gles::draw::draw_elements`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDrawElementsInstanced(
    mode: GLenum,
    count: GLsizei,
    type_: GLenum,
    indices: *const c_void,
    instancecount: GLsizei,
) {
    // SAFETY: as the contract says.
    unsafe { super::draw::draw_elements_instanced(&mut Global, mode, count, type_, indices, instancecount) }
}

/// # Safety
/// With no element buffer bound, `indices` is readable for `count`
/// indices of `type_` (`gles::draw::draw_elements`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDrawRangeElements(
    mode: GLenum,
    start: GLuint,
    end: GLuint,
    count: GLsizei,
    type_: GLenum,
    indices: *const c_void,
) {
    // SAFETY: as the contract says.
    unsafe { super::draw::draw_range_elements(&mut Global, mode, start, end, count, type_, indices) }
}

// OpenGL ES 3.0's transform feedback objects and sessions (ES 3.0.6
// §2.15): each GL call goes to `gles::feedback`, and an ES 2.0 context
// refuses it with `GL_INVALID_OPERATION`.

/// # Safety
/// `ids` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenTransformFeedbacks(n: GLsizei, ids: *mut GLuint) {
    unsafe { super::feedback::gen_transform_feedbacks(&mut Global, n, ids) }
}

/// # Safety
/// `ids` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteTransformFeedbacks(n: GLsizei, ids: *const GLuint) {
    unsafe { super::feedback::delete_transform_feedbacks(&mut Global, n, ids) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindTransformFeedback(target: GLenum, id: GLuint) {
    super::feedback::bind_transform_feedback(&mut Global, target, id)
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsTransformFeedback(id: GLuint) -> GLboolean {
    super::feedback::is_transform_feedback(&mut Global, id)
}

#[unsafe(no_mangle)]
pub extern "C" fn glBeginTransformFeedback(primitive_mode: GLenum) {
    super::feedback::begin_transform_feedback(&mut Global, primitive_mode)
}

#[unsafe(no_mangle)]
pub extern "C" fn glEndTransformFeedback() {
    super::feedback::end_transform_feedback(&mut Global)
}

#[unsafe(no_mangle)]
pub extern "C" fn glPauseTransformFeedback() {
    super::feedback::pause_transform_feedback(&mut Global, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn glResumeTransformFeedback() {
    super::feedback::pause_transform_feedback(&mut Global, false)
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindBufferBase(target: GLenum, index: GLuint, buffer: GLuint) {
    super::es3_state::bind_buffer_base(&mut Global, target, index, buffer)
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindBufferRange(target: GLenum, index: GLuint, buffer: GLuint, offset: GLintptr, size: GLsizeiptr) {
    super::es3_state::bind_buffer_range(&mut Global, target, index, buffer, offset, size)
}

/// # Safety
/// `data` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetIntegeri_v(target: GLenum, index: GLuint, data: *mut GLint) {
    if let Some(v) = super::es3_state::get_integer_i(&mut Global, target, index)
        && !data.is_null()
    {
        // §6.1.2: a value past `int` gives the nearest one it holds.
        unsafe { data.write(v.clamp(i64::from(GLint::MIN), i64::from(GLint::MAX)) as GLint) }
    }
}

/// # Safety
/// `data` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetInteger64i_v(target: GLenum, index: GLuint, data: *mut GLint64) {
    if let Some(v) = super::es3_state::get_integer_i(&mut Global, target, index)
        && !data.is_null()
    {
        unsafe { data.write(v) }
    }
}

/// # Safety
/// `bufs` is readable for `n` values (`gles::es3_state::draw_buffers`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDrawBuffers(n: GLsizei, bufs: *const GLenum) {
    // SAFETY: as the contract says.
    unsafe { super::es3_state::draw_buffers(&mut Global, n, bufs) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glReadBuffer(src: GLenum) {
    super::es3_state::read_buffer(&mut Global, src)
}

/// The `n` values at `value` (ES 3.0.6 §4.2.3: four for a color buffer,
/// one for depth or stencil), each converted by `f`; 0s where `value` is
/// NULL.
///
/// # Safety
/// `value` is NULL or readable for `n` values.
unsafe fn clear_values<T: Copy, U: Copy + Default>(value: *const T, n: usize, f: impl Fn(T) -> U) -> [U; 4] {
    let mut out = [U::default(); 4];
    if !value.is_null() {
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            // SAFETY: as the contract says.
            *slot = f(unsafe { value.add(i).read_unaligned() });
        }
    }
    out
}

/// # Safety
/// `value` is NULL or readable for four values for `GL_COLOR`, one for
/// `GL_STENCIL`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glClearBufferiv(buffer: GLenum, drawbuffer: GLint, value: *const GLint) {
    use super::ClearValue;
    let v = match buffer {
        super::es3::GL_COLOR => Some(ClearValue::Int(unsafe { clear_values(value, 4, |x| x) })),
        super::es3::GL_STENCIL => Some(ClearValue::Stencil(unsafe { clear_values(value, 1, |x| x) }[0])),
        _ => None,
    };
    super::clear_buffer(&mut Global, "glClearBufferiv", drawbuffer, v)
}

/// # Safety
/// `value` is NULL or readable for four values for `GL_COLOR`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glClearBufferuiv(buffer: GLenum, drawbuffer: GLint, value: *const GLuint) {
    use super::ClearValue;
    let v = match buffer {
        super::es3::GL_COLOR => Some(ClearValue::Uint(unsafe { clear_values(value, 4, |x| x) })),
        _ => None,
    };
    super::clear_buffer(&mut Global, "glClearBufferuiv", drawbuffer, v)
}

/// # Safety
/// `value` is NULL or readable for four values for `GL_COLOR`, one for
/// `GL_DEPTH`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glClearBufferfv(buffer: GLenum, drawbuffer: GLint, value: *const GLfloat) {
    use super::ClearValue;
    let v = match buffer {
        super::es3::GL_COLOR => Some(ClearValue::Float(unsafe { clear_values(value, 4, |x| x) })),
        super::es3::GL_DEPTH => Some(ClearValue::Depth(unsafe { clear_values(value, 1, |x| x) }[0])),
        _ => None,
    };
    super::clear_buffer(&mut Global, "glClearBufferfv", drawbuffer, v)
}

#[unsafe(no_mangle)]
pub extern "C" fn glClearBufferfi(buffer: GLenum, drawbuffer: GLint, depth: GLfloat, stencil: GLint) {
    let v = (buffer == super::es3::GL_DEPTH_STENCIL).then_some(super::ClearValue::DepthStencil(depth, stencil));
    super::clear_buffer(&mut Global, "glClearBufferfi", drawbuffer, v)
}

// Blits, invalidation and multisampled storage (ES 3.0.6 §4.3.3, §4.5,
// §4.4.2.1, §6.1.15).

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn glBlitFramebuffer(
    src_x0: GLint,
    src_y0: GLint,
    src_x1: GLint,
    src_y1: GLint,
    dst_x0: GLint,
    dst_y0: GLint,
    dst_x1: GLint,
    dst_y1: GLint,
    mask: GLbitfield,
    filter: GLenum,
) {
    super::blit_framebuffer(&mut Global, [src_x0, src_y0, src_x1, src_y1], [dst_x0, dst_y0, dst_x1, dst_y1], mask, filter)
}

#[unsafe(no_mangle)]
pub extern "C" fn glRenderbufferStorageMultisample(
    target: GLenum,
    samples: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    renderbuffer_storage_multisample(&mut Global, target, samples, internalformat, width, height)
}

/// # Safety
/// `attachments` is readable for `n` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glInvalidateFramebuffer(target: GLenum, n: GLsizei, attachments: *const GLenum) {
    // SAFETY: as the contract says.
    unsafe { super::invalidate_framebuffer(&mut Global, target, n, attachments, None) }
}

/// # Safety
/// `attachments` is readable for `n` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glInvalidateSubFramebuffer(
    target: GLenum,
    n: GLsizei,
    attachments: *const GLenum,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
) {
    let rect = Some([x, y, width, height]);
    // SAFETY: as the contract says.
    unsafe { super::invalidate_framebuffer(&mut Global, target, n, attachments, rect) }
}

/// # Safety
/// `params` is writable for `count` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetInternalformativ(
    target: GLenum,
    internalformat: GLenum,
    pname: GLenum,
    count: GLsizei,
    params: *mut GLint,
) {
    // SAFETY: as the contract says.
    unsafe { get_internalformativ(&mut Global, target, internalformat, pname, count, params) }
}

// Sampler objects (ES 3.0.6 §3.8.2): each GL call goes to `gles::sampler`.

/// # Safety
/// `samplers` is NULL or writable for `count` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenSamplers(count: GLsizei, samplers: *mut GLuint) {
    unsafe { super::sampler::gen_samplers(&mut Global, count, samplers) }
}

/// # Safety
/// `samplers` is NULL or readable for `count` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteSamplers(count: GLsizei, samplers: *const GLuint) {
    unsafe { super::sampler::delete_samplers(&mut Global, count, samplers) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsSampler(sampler: GLuint) -> GLboolean {
    super::sampler::is_sampler(&mut Global, sampler)
}

#[unsafe(no_mangle)]
pub extern "C" fn glBindSampler(unit: GLuint, sampler: GLuint) {
    super::sampler::bind_sampler(&mut Global, unit, sampler)
}

#[unsafe(no_mangle)]
pub extern "C" fn glSamplerParameteri(sampler: GLuint, pname: GLenum, param: GLint) {
    super::sampler::sampler_parameter_i(&mut Global, sampler, pname, Some(param))
}

/// # Safety
/// `param` is NULL or readable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glSamplerParameteriv(sampler: GLuint, pname: GLenum, param: *const GLint) {
    // SAFETY: as the contract says; a NULL array is refused in the call.
    let value = (!param.is_null()).then(|| unsafe { param.read_unaligned() });
    super::sampler::sampler_parameter_i(&mut Global, sampler, pname, value)
}

#[unsafe(no_mangle)]
pub extern "C" fn glSamplerParameterf(sampler: GLuint, pname: GLenum, param: GLfloat) {
    super::sampler::sampler_parameter_f(&mut Global, sampler, pname, Some(param))
}

/// # Safety
/// `param` is NULL or readable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glSamplerParameterfv(sampler: GLuint, pname: GLenum, param: *const GLfloat) {
    // SAFETY: as the contract says; a NULL array is refused in the call.
    let value = (!param.is_null()).then(|| unsafe { param.read_unaligned() });
    super::sampler::sampler_parameter_f(&mut Global, sampler, pname, value)
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetSamplerParameteriv(sampler: GLuint, pname: GLenum, params: *mut GLint) {
    if let Some(v) = super::sampler::get_sampler_parameter(&mut Global, sampler, pname) {
        unsafe { store(params, v.integers()) }
    }
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetSamplerParameterfv(sampler: GLuint, pname: GLenum, params: *mut GLfloat) {
    if let Some(v) = super::sampler::get_sampler_parameter(&mut Global, sampler, pname) {
        unsafe { store(params, v.floats()) }
    }
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetQueryiv(target: GLenum, pname: GLenum, params: *mut GLint) {
    if let Some(v) = super::es3_state::get_query(&mut Global, target, pname)
        && !params.is_null()
    {
        unsafe { params.write(v) }
    }
}

// Sync objects (ES 3.0.6 §5.2): each GL call goes to `gles::sync`. A
// `GLsync` carries the driver's handle as an opaque pointer.

#[unsafe(no_mangle)]
pub extern "C" fn glFenceSync(condition: GLenum, flags: GLbitfield) -> GLsync {
    super::sync::fence_sync(&mut Global, condition, flags) as GLsync
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsSync(sync: GLsync) -> GLboolean {
    super::sync::is_sync(&mut Global, sync as usize)
}

#[unsafe(no_mangle)]
pub extern "C" fn glDeleteSync(sync: GLsync) {
    super::sync::delete_sync(&mut Global, sync as usize)
}

#[unsafe(no_mangle)]
pub extern "C" fn glClientWaitSync(sync: GLsync, flags: GLbitfield, timeout: GLuint64) -> GLenum {
    super::sync::client_wait_sync(&mut Global, sync as usize, flags, timeout)
}

#[unsafe(no_mangle)]
pub extern "C" fn glWaitSync(sync: GLsync, flags: GLbitfield, timeout: GLuint64) {
    super::sync::wait_sync(&mut Global, sync as usize, flags, timeout)
}

/// # Safety
/// `length` is NULL or writable for one value, and `values` is NULL or
/// writable for `count` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetSynciv(
    sync: GLsync,
    pname: GLenum,
    count: GLsizei,
    length: *mut GLsizei,
    values: *mut GLint,
) {
    // SAFETY: as the contract says.
    unsafe { super::sync::get_synciv(&mut Global, sync as usize, pname, count, length, values) }
}

/// # Safety
/// `ids` is NULL or writable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGenQueries(n: GLsizei, ids: *mut GLuint) {
    unsafe { super::query::gen_queries(&mut Global, n, ids) }
}

/// # Safety
/// `ids` is NULL or readable for `n` names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteQueries(n: GLsizei, ids: *const GLuint) {
    unsafe { super::query::delete_queries(&mut Global, n, ids) }
}

#[unsafe(no_mangle)]
pub extern "C" fn glIsQuery(id: GLuint) -> GLboolean {
    super::query::is_query(&mut Global, id)
}

#[unsafe(no_mangle)]
pub extern "C" fn glBeginQuery(target: GLenum, id: GLuint) {
    super::query::begin_query(&mut Global, target, id)
}

#[unsafe(no_mangle)]
pub extern "C" fn glEndQuery(target: GLenum) {
    super::query::end_query(&mut Global, target)
}

/// # Safety
/// `params` is NULL or writable for one value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glGetQueryObjectuiv(id: GLuint, pname: GLenum, params: *mut GLuint) {
    unsafe { super::query::get_query_objectuiv(&mut Global, id, pname, params) }
}
