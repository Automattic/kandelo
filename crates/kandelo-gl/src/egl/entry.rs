//! The exported EGL entry points, with the Khronos signatures of
//! `libc/musl-overlay/include/EGL/egl.h`.
//!
//! Ownership: each function only converts C arguments (nullable pointers,
//! `EGL_NONE`-terminated attribute lists, handles as pointers), takes the
//! driver lock and calls the `Driver` method of the same name over the
//! real `KgpuDevice`. All EGL behavior is in those methods, which the native
//! tests drive over `FakeDevice`. Functions that read only per-thread state
//! (`eglGetError`, `eglBindAPI`, `eglQueryAPI`) and `eglGetProcAddress` take
//! no lock.

use super::thread::{self, DriverLock};
use super::*;
use crate::gles::{
    glActiveTexture, glBindBuffer, glBindFramebuffer, glBindRenderbuffer, glBindTexture, glBlendColor,
    glBlendEquation, glBlendEquationSeparate, glBlendFunc, glBlendFuncSeparate, glClear, glClearColor,
    glClearDepthf, glClearStencil, glColorMask, glCullFace, glDepthFunc, glDepthMask, glDepthRangef, glDisable,
    glDisableVertexAttribArray, glEnable, glEnableVertexAttribArray, glFinish, glFlush, glFrontFace,
    glGetBooleanv, glGetError, glGetFloatv, glGetIntegerv, glGetString, glGetStringi, glGetVertexAttribPointerv,
    glGetVertexAttribfv, glGetVertexAttribiv, glHint, glIsEnabled, glLineWidth, glPixelStorei, glPolygonOffset,
    glReadPixels, glSampleCoverage, glScissor, glStencilFunc, glStencilFuncSeparate, glStencilMask,
    glStencilMaskSeparate, glStencilOp, glStencilOpSeparate, glUseProgram, glVertexAttrib1f, glVertexAttrib1fv,
    glVertexAttrib2f, glVertexAttrib2fv, glVertexAttrib3f, glVertexAttrib3fv, glVertexAttrib4f, glVertexAttrib4fv,
    glVertexAttribPointer, glViewport,
};
use crate::gles::{
    glCompressedTexImage2D, glCompressedTexSubImage2D, glCopyTexImage2D, glCopyTexSubImage2D, glDeleteTextures,
    glGenTextures, glGenerateMipmap, glGetTexParameterfv, glGetTexParameteriv, glIsTexture, glTexImage2D,
    glTexParameterf, glTexParameterfv, glTexParameteri, glTexParameteriv, glTexSubImage2D,
};
use crate::gles::{glCheckFramebufferStatus, glDeleteFramebuffers, glGenFramebuffers, glIsFramebuffer};
use crate::gles::{
    glAttachShader, glBindAttribLocation, glCompileShader, glCreateProgram, glCreateShader, glDeleteProgram,
    glDeleteShader, glDetachShader, glGetActiveAttrib, glGetActiveUniform, glGetAttachedShaders, glGetAttribLocation,
    glGetProgramInfoLog, glGetProgramiv, glGetShaderInfoLog, glGetShaderPrecisionFormat, glGetShaderSource,
    glGetFragDataLocation, glGetShaderiv, glGetUniformLocation, glIsProgram, glIsShader, glLinkProgram,
    glReleaseShaderCompiler, glShaderBinary, glShaderSource, glValidateProgram,
};
use crate::gles::{
    glDeleteRenderbuffers, glFramebufferRenderbuffer, glFramebufferTexture2D, glGenRenderbuffers,
    glGetFramebufferAttachmentParameteriv, glGetRenderbufferParameteriv, glIsRenderbuffer, glRenderbufferStorage,
};
use crate::gles::{glBufferData, glBufferSubData, glDeleteBuffers, glGenBuffers, glGetBufferParameteriv, glIsBuffer};
use crate::gles::{
    glGetUniformfv, glGetUniformiv, glUniform1f, glUniform1fv, glUniform1i, glUniform1iv, glUniform2f, glUniform2fv,
    glUniform2i, glUniform2iv, glUniform3f, glUniform3fv, glUniform3i, glUniform3iv, glUniform4f, glUniform4fv,
    glUniform4i, glUniform4iv, glUniformMatrix2fv, glUniformMatrix3fv, glUniformMatrix4fv, glDrawArrays,
    glDrawElements,
};
use crate::gles::{
    glGetUniformuiv, glUniform1ui, glUniform1uiv, glUniform2ui, glUniform2uiv, glUniform3ui, glUniform3uiv,
    glUniform4ui, glUniform4uiv, glUniformMatrix2x3fv, glUniformMatrix2x4fv, glUniformMatrix3x2fv,
    glUniformMatrix3x4fv, glUniformMatrix4x2fv, glUniformMatrix4x3fv,
};
use crate::gles::{glBindVertexArray, glDeleteVertexArrays, glGenVertexArrays, glIsVertexArray};
use crate::gles::{glGetTransformFeedbackVarying, glTransformFeedbackVaryings};
use crate::gles::{
    glGetActiveUniformBlockName, glGetActiveUniformBlockiv, glGetActiveUniformsiv, glGetUniformBlockIndex,
    glGetUniformIndices, glUniformBlockBinding,
};
use crate::gles::{
    glDrawArraysInstanced, glDrawElementsInstanced, glGetVertexAttribIiv, glGetVertexAttribIuiv, glVertexAttribDivisor,
    glVertexAttribI4i, glVertexAttribI4iv, glVertexAttribI4ui, glVertexAttribI4uiv, glVertexAttribIPointer,
};
use crate::gles::{glCopyBufferSubData, glDrawRangeElements, glGetInteger64v};
use crate::gles::{glBindBufferBase, glBindBufferRange, glBindSampler, glBindTransformFeedback, glDrawBuffers};
use crate::gles::{glGetInteger64i_v, glGetIntegeri_v, glGetQueryiv, glIsTransformFeedback, glReadBuffer};
use crate::gles::{glBeginQuery, glDeleteQueries, glEndQuery, glGenQueries, glGetQueryObjectuiv, glIsQuery};
use crate::gles::{glBeginTransformFeedback, glDeleteTransformFeedbacks, glEndTransformFeedback};
use crate::gles::{glGenTransformFeedbacks, glPauseTransformFeedback, glResumeTransformFeedback};
use crate::gles::{glClearBufferfi, glClearBufferfv, glClearBufferiv, glClearBufferuiv, glFramebufferTextureLayer};
use crate::gles::{glCopyTexSubImage3D, glTexImage3D, glTexStorage2D, glTexStorage3D, glTexSubImage3D};
use crate::gles::{glCompressedTexImage3D, glCompressedTexSubImage3D};
use crate::gles::{glBlitFramebuffer, glGetInternalformativ, glRenderbufferStorageMultisample};
use crate::gles::{glInvalidateFramebuffer, glInvalidateSubFramebuffer};
use crate::gles::{glDeleteSamplers, glGenSamplers, glGetSamplerParameterfv, glGetSamplerParameteriv, glIsSampler};
use crate::gles::{glSamplerParameterf, glSamplerParameterfv, glSamplerParameteri, glSamplerParameteriv};
use crate::gles::{glFlushMappedBufferRange, glGetBufferParameteri64v, glGetBufferPointerv, glMapBufferRange, glUnmapBuffer};
use crate::gles::{glClientWaitSync, glDeleteSync, glFenceSync, glGetSynciv, glIsSync, glWaitSync};
use crate::gles::{glGetProgramBinary, glProgramBinary, glProgramParameteri};
use crate::gles::{glGetGraphicsResetStatusEXT, glGetnUniformfvEXT, glGetnUniformivEXT, glReadnPixelsEXT};
use crate::gles::{glGetGraphicsResetStatusKHR, glGetnUniformfvKHR, glGetnUniformivKHR, glReadnPixelsKHR};
use crate::kgpu::KgpuDevice;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_void};

static DRIVER: DriverLock<Driver> = DriverLock::new(Driver::new());

/// The `pthread_atfork` child handler: a fork child did not inherit the
/// parent's kgpu contexts, so it forgets the driver state without
/// destroying or freeing any of it (`Driver::reset_after_fork`), and
/// releases the lock another parent thread may have held.
extern "C" fn fork_child() {
    reset_in_fork_child(&DRIVER);
}

fn reset_in_fork_child(lock: &DriverLock<Driver>) {
    // SAFETY: a child handler runs on the child's only thread.
    let mut driver = unsafe { lock.reset_after_fork() };
    driver.reset_after_fork();
}

/// Keeps the shared driver loaded for the rest of the process, by a
/// reference to itself that nothing drops. After the last `dlclose`, GPU
/// contexts that are still open would lose their owner. In a program linked
/// before the C library forgot an unloaded library's `pthread_atfork`
/// handlers, a fork would also call into unloaded code. Mesa links its
/// libraries `-z nodelete` for such reasons.
///
/// WHY only in the `shared` build: a driver inside a program never unloads,
/// and `dlopen` would add the loader to every such program.
#[cfg(all(target_arch = "wasm32", feature = "shared"))]
fn stay_loaded() {
    use core::ffi::c_int;
    const RTLD_NOW: c_int = 2;
    unsafe extern "C" {
        fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }
    // The soname. The loader knows an open library by its file, so this
    // finds the running copy wherever the search finds the same file.
    if unsafe { dlopen(c"libkandelo-gl.so.1".as_ptr(), RTLD_NOW) }.is_null() {
        let reason = unsafe { dlerror() };
        let reason = if reason.is_null() { c"" } else { unsafe { CStr::from_ptr(reason) } };
        crate::diag(format_args!(
            "eglInitialize: the driver cannot keep itself loaded, so a fork after dlclose will fail: {}",
            reason.to_str().unwrap_or("")
        ));
    }
}

/// Registers `fork_child` once, at the first `eglInitialize`: before it no
/// state exists to reset. A failed registration leaves it unregistered, so
/// the next `eglInitialize` tries again.
fn register_fork_handler() {
    use core::sync::atomic::{AtomicU8, Ordering};
    const UNREGISTERED: u8 = 0;
    const REGISTERING: u8 = 1;
    const REGISTERED: u8 = 2;
    static STATE: AtomicU8 = AtomicU8::new(UNREGISTERED);
    // A thread that finds another thread registering returns at once
    // rather than wait; a failed registration is retried by the next call.
    if STATE.compare_exchange(UNREGISTERED, REGISTERING, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    #[cfg(all(target_arch = "wasm32", feature = "shared"))]
    stay_loaded();
    #[cfg(not(test))]
    let registered = {
        type Handler = Option<extern "C" fn()>;
        unsafe extern "C" {
            fn pthread_atfork(prepare: Handler, parent: Handler, child: Handler) -> core::ffi::c_int;
        }
        let ok = unsafe { pthread_atfork(None, None, Some(fork_child)) } == 0;
        if !ok {
            // Only ENOMEM is possible; a fork child would then reuse the
            // parent's context ids, which the kernel refuses loudly.
            crate::diag(format_args!("eglInitialize: pthread_atfork failed; fork children inherit EGL state"));
        }
        ok
    };
    #[cfg(test)]
    let registered = {
        let _ = fork_child;
        true
    };
    STATE.store(if registered { REGISTERED } else { UNREGISTERED }, Ordering::Release);
}

/// Test hook: the fork child handler, over a test's own lock.
#[cfg(test)]
pub(crate) fn fork_child_reset_for_test(lock: &DriverLock<Driver>) {
    reset_in_fork_child(lock);
}

/// Runs one EGL call on the process's driver state with the real device:
/// under the driver lock, then any submission throttle it armed without it
/// (`gles::call`, ruling F15). The GL entry points take the same path
/// through `gles::Global`.
pub fn with_driver<R>(f: impl FnOnce(&mut Driver, &mut KgpuDevice) -> R) -> R {
    crate::gles::call_egl(&mut crate::gles::Global, f)
}

/// Runs `f` on the process's driver state, under the driver lock, with the
/// real device, and nothing else: `gles::Global::locked`. Crate-private
/// (Task 2 review M3): a flush inside `f` arms a throttle that only
/// `gles::call` waits on, so every outside caller goes through
/// `with_driver`.
pub(crate) fn with_driver_locked<R>(f: impl FnOnce(&mut Driver, &mut KgpuDevice) -> R) -> R {
    let mut driver = DRIVER.lock();
    // A fork child's first entry marks the window leases it inherited for
    // release (`native`); the entry's sweep releases them once the lock
    // is released (`gles::call`), before it answers as uninitialized.
    super::native::adopt_inherited();
    f(&mut driver, &mut KgpuDevice)
}

type Handle = *mut c_void;

fn h(handle: usize) -> Handle {
    handle as Handle
}

/// The pairs of an `EGL_NONE`-terminated attribute list, without the
/// terminator. A NULL list is empty.
///
/// # Safety
/// `list` is NULL or points to such a list.
unsafe fn attrib_list<'a, T: Copy + PartialEq>(list: *const T, none: T) -> &'a [T] {
    if list.is_null() {
        return &[];
    }
    let mut len = 0;
    while unsafe { *list.add(len) } != none {
        len += 2;
    }
    unsafe { core::slice::from_raw_parts(list, len) }
}

/// # Safety
/// `configs` is NULL or points to `size` writable `EGLConfig`s.
unsafe fn config_out<'a>(configs: *mut Handle, size: EGLint) -> Option<&'a mut [usize]> {
    if configs.is_null() {
        return None;
    }
    // EGLConfig is a pointer; usize has its size and alignment.
    Some(unsafe { core::slice::from_raw_parts_mut(configs as *mut usize, size.max(0) as usize) })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetError() -> EGLint {
    thread::get_error()
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetDisplay(display_id: Handle) -> Handle {
    h(with_driver(|d, dev| d.get_display(dev, display_id as usize)))
}

/// # Safety
/// `attrib_list` is NULL or an `EGL_NONE`-terminated list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetPlatformDisplay(
    platform: EGLenum,
    native_display: *mut c_void,
    attrib_list: *const EGLAttrib,
) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE as EGLAttrib) };
    h(with_driver(|d, dev| d.get_platform_display(dev, platform, native_display as usize, attribs)))
}

/// # Safety
/// `major` and `minor` are NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglInitialize(dpy: Handle, major: *mut EGLint, minor: *mut EGLint) -> EGLBoolean {
    let (major, minor) = unsafe { (major.as_mut(), minor.as_mut()) };
    register_fork_handler();
    with_driver(|d, dev| d.initialize(dev, dpy as usize, major, minor))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglTerminate(dpy: Handle) -> EGLBoolean {
    with_driver(|d, dev| d.terminate(dev, dpy as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglQueryString(dpy: Handle, name: EGLint) -> *const c_char {
    with_driver(|d, _| d.query_string(dpy as usize, name)).map_or(core::ptr::null(), CStr::as_ptr)
}

/// # Safety
/// `configs` is NULL or holds `config_size` entries; `num_config` is NULL
/// or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetConfigs(
    dpy: Handle,
    configs: *mut Handle,
    config_size: EGLint,
    num_config: *mut EGLint,
) -> EGLBoolean {
    let (configs, num) = unsafe { (config_out(configs, config_size), num_config.as_mut()) };
    with_driver(|d, _| d.get_configs(dpy as usize, configs, num))
}

/// # Safety
/// As `eglGetConfigs`, and `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglChooseConfig(
    dpy: Handle,
    attrib_list: *const EGLint,
    configs: *mut Handle,
    config_size: EGLint,
    num_config: *mut EGLint,
) -> EGLBoolean {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE) };
    let (configs, num) = unsafe { (config_out(configs, config_size), num_config.as_mut()) };
    with_driver(|d, _| d.choose_config(dpy as usize, attribs, configs, num))
}

/// # Safety
/// `value` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetConfigAttrib(
    dpy: Handle,
    config: Handle,
    attribute: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    let value = unsafe { value.as_mut() };
    with_driver(|d, _| d.get_config_attrib(dpy as usize, config as usize, attribute, value))
}

/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreatePbufferSurface(dpy: Handle, config: Handle, attrib_list: *const EGLint) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE) };
    h(with_driver(|d, _| d.create_pbuffer_surface(dpy as usize, config as usize, attribs)))
}

/// A window surface on a GBM display, whose native window is a
/// `gbm_surface` (`Driver::create_window_surface`); the surfaceless
/// platform has none.
///
/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateWindowSurface(
    dpy: Handle,
    config: Handle,
    win: *mut c_void,
    attrib_list: *const EGLint,
) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE) };
    h(with_driver(|d, dev| d.create_window_surface(dev, dpy as usize, config as usize, win as usize, attribs)))
}

/// `eglCreatePlatformWindowSurface` (EGL 1.5 §3.5.1): as
/// `eglCreateWindowSurface`, with `EGLAttrib` attributes; on GBM
/// `native_window` is the `gbm_surface` pointer (EGL_KHR_platform_gbm).
///
/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreatePlatformWindowSurface(
    dpy: Handle,
    config: Handle,
    native_window: *mut c_void,
    attrib_list: *const EGLAttrib,
) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE as EGLAttrib) };
    // Every window attribute value fits an EGLint; a wider one is invalid.
    let narrowed: Option<Vec<EGLint>> = attribs.iter().map(|&a| EGLint::try_from(a).ok()).collect();
    let Some(narrowed) = narrowed else {
        thread::set_error(EGL_BAD_ATTRIBUTE);
        return core::ptr::null_mut();
    };
    h(with_driver(|d, dev| d.create_window_surface(dev, dpy as usize, config as usize, native_window as usize, &narrowed)))
}

/// Always `EGL_NO_SURFACE`: the surfaceless platform has no native pixmaps
/// (`Driver::create_pixmap_surface`).
#[unsafe(no_mangle)]
pub extern "C" fn eglCreatePixmapSurface(
    dpy: Handle,
    _config: Handle,
    _pixmap: *mut c_void,
    _attrib_list: *const EGLint,
) -> Handle {
    h(with_driver(|d, _| d.create_pixmap_surface(dpy as usize)))
}

/// An `EGLint` attribute list of `EGL_EXT_platform_base`'s entry points as
/// the `EGLAttrib` list the core EGL 1.5 forms take: each name and value
/// sign-extended, as `EGLAttrib` (`intptr_t`) holds every `EGLint`.
pub(crate) fn widen_attribs(attribs: &[EGLint]) -> Vec<EGLAttrib> {
    attribs.iter().map(|&a| a as EGLAttrib).collect()
}

/// `eglGetPlatformDisplayEXT` (EGL_EXT_platform_base): the extension form
/// of EGL 1.5's `eglGetPlatformDisplay`, which defines it (§3.2) with
/// `EGLint` attributes. wlroots requires the extension and loads this
/// name through `eglGetProcAddress` (slice 7 ruling J3).
///
/// # Safety
/// `attrib_list` is NULL or an `EGL_NONE`-terminated list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetPlatformDisplayEXT(
    platform: EGLenum,
    native_display: *mut c_void,
    attrib_list: *const EGLint,
) -> Handle {
    let attribs = widen_attribs(unsafe { self::attrib_list(attrib_list, EGL_NONE) });
    h(with_driver(|d, dev| d.get_platform_display(dev, platform, native_display as usize, &attribs)))
}

/// `eglCreatePlatformWindowSurfaceEXT` (EGL_EXT_platform_base): as
/// `eglCreatePlatformWindowSurface`, whose `EGLint` attributes the window
/// surface takes as they are.
///
/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreatePlatformWindowSurfaceEXT(
    dpy: Handle,
    config: Handle,
    native_window: *mut c_void,
    attrib_list: *const EGLint,
) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE) };
    h(with_driver(|d, dev| d.create_window_surface(dev, dpy as usize, config as usize, native_window as usize, attribs)))
}

/// `eglCreatePlatformPixmapSurfaceEXT` (EGL_EXT_platform_base): as
/// `eglCreatePixmapSurface`, no platform has native pixmaps, so it is
/// always `EGL_NO_SURFACE` with the core form's error
/// (`Driver::create_pixmap_surface`).
#[unsafe(no_mangle)]
pub extern "C" fn eglCreatePlatformPixmapSurfaceEXT(
    dpy: Handle,
    _config: Handle,
    _native_pixmap: *mut c_void,
    _attrib_list: *const EGLint,
) -> Handle {
    h(with_driver(|d, _| d.create_pixmap_surface(dpy as usize)))
}

/// Always `EGL_NO_SURFACE`: no client buffer type is supported
/// (`Driver::create_pbuffer_from_client_buffer`).
#[unsafe(no_mangle)]
pub extern "C" fn eglCreatePbufferFromClientBuffer(
    dpy: Handle,
    buftype: EGLenum,
    _buffer: *mut c_void,
    config: Handle,
    _attrib_list: *const EGLint,
) -> Handle {
    h(with_driver(|d, _| d.create_pbuffer_from_client_buffer(dpy as usize, buftype, config as usize)))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglBindTexImage(dpy: Handle, surface: Handle, buffer: EGLint) -> EGLBoolean {
    with_driver(|d, _| d.bind_tex_image(dpy as usize, surface as usize, buffer))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglReleaseTexImage(dpy: Handle, surface: Handle, buffer: EGLint) -> EGLBoolean {
    with_driver(|d, _| d.release_tex_image(dpy as usize, surface as usize, buffer))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglSurfaceAttrib(dpy: Handle, surface: Handle, attribute: EGLint, value: EGLint) -> EGLBoolean {
    with_driver(|d, _| d.surface_attrib(dpy as usize, surface as usize, attribute, value))
}

/// Always `EGL_FALSE`: the surfaceless platform has no native pixmaps
/// (`Driver::copy_buffers`).
#[unsafe(no_mangle)]
pub extern "C" fn eglCopyBuffers(dpy: Handle, surface: Handle, _target: *mut c_void) -> EGLBoolean {
    with_driver(|d, _| d.copy_buffers(dpy as usize, surface as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroySurface(dpy: Handle, surface: Handle) -> EGLBoolean {
    with_driver(|d, dev| d.destroy_surface(dev, dpy as usize, surface as usize))
}

/// # Safety
/// `value` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglQuerySurface(dpy: Handle, surface: Handle, attribute: EGLint, value: *mut EGLint) -> EGLBoolean {
    let value = unsafe { value.as_mut() };
    with_driver(|d, _| d.query_surface(dpy as usize, surface as usize, attribute, value))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglBindAPI(api: EGLenum) -> EGLBoolean {
    thread::bind_api(api)
}

#[unsafe(no_mangle)]
pub extern "C" fn eglQueryAPI() -> EGLenum {
    thread::query_api()
}

/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateContext(
    dpy: Handle,
    config: Handle,
    share_context: Handle,
    attrib_list: *const EGLint,
) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE) };
    h(with_driver(|d, dev| d.create_context(dev, dpy as usize, config as usize, share_context as usize, attribs)))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroyContext(dpy: Handle, ctx: Handle) -> EGLBoolean {
    with_driver(|d, dev| d.destroy_context(dev, dpy as usize, ctx as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglMakeCurrent(dpy: Handle, draw: Handle, read: Handle, ctx: Handle) -> EGLBoolean {
    with_driver(|d, dev| d.make_current(dev, dpy as usize, draw as usize, read as usize, ctx as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetCurrentContext() -> Handle {
    h(with_driver(|d, _| d.get_current_context()))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetCurrentSurface(readdraw: EGLint) -> Handle {
    h(with_driver(|d, _| d.get_current_surface(readdraw)))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetCurrentDisplay() -> Handle {
    h(with_driver(|d, _| d.get_current_display()))
}

/// # Safety
/// `value` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglQueryContext(dpy: Handle, ctx: Handle, attribute: EGLint, value: *mut EGLint) -> EGLBoolean {
    let value = unsafe { value.as_mut() };
    with_driver(|d, _| d.query_context(dpy as usize, ctx as usize, attribute, value))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglSwapBuffers(dpy: Handle, surface: Handle) -> EGLBoolean {
    super::window::swap_buffers(&mut crate::gles::Global, dpy as usize, surface as usize)
}

#[unsafe(no_mangle)]
pub extern "C" fn eglSwapInterval(dpy: Handle, interval: EGLint) -> EGLBoolean {
    with_driver(|d, _| d.swap_interval(dpy as usize, interval))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglWaitClient() -> EGLBoolean {
    with_driver(|d, dev| d.wait_client(dev))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglWaitGL() -> EGLBoolean {
    with_driver(|d, dev| d.wait_gl(dev))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglWaitNative(engine: EGLint) -> EGLBoolean {
    with_driver(|d, _| d.wait_native(engine))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglReleaseThread() -> EGLBoolean {
    with_driver(|d, dev| d.release_thread(dev))
}

// --- Sync objects (EGL 1.5 §3.8; `super::sync`) ---------------------------

/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateSync(dpy: Handle, type_: EGLenum, attrib_list: *const EGLAttrib) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE as EGLAttrib) };
    h(with_driver(|d, dev| d.create_sync(dev, dpy as usize, type_, attribs)))
}

/// EGL_KHR_fence_sync's form, with `EGLint` attributes.
///
/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateSyncKHR(dpy: Handle, type_: EGLenum, attrib_list: *const EGLint) -> Handle {
    let attribs: Vec<EGLAttrib> =
        unsafe { self::attrib_list(attrib_list, EGL_NONE) }.iter().map(|&v| v as EGLAttrib).collect();
    h(with_driver(|d, dev| d.create_sync_khr(dev, dpy as usize, type_, &attribs)))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroySync(dpy: Handle, sync: Handle) -> EGLBoolean {
    with_driver(|d, dev| d.destroy_sync(dev, dpy as usize, sync as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroySyncKHR(dpy: Handle, sync: Handle) -> EGLBoolean {
    eglDestroySync(dpy, sync)
}

#[unsafe(no_mangle)]
pub extern "C" fn eglClientWaitSync(dpy: Handle, sync: Handle, flags: EGLint, timeout: u64) -> EGLint {
    super::sync::client_wait_sync(&mut crate::gles::Global, dpy as usize, sync as usize, flags, timeout)
}

#[unsafe(no_mangle)]
pub extern "C" fn eglClientWaitSyncKHR(dpy: Handle, sync: Handle, flags: EGLint, timeout: u64) -> EGLint {
    eglClientWaitSync(dpy, sync, flags, timeout)
}

/// # Safety
/// `value` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetSyncAttrib(dpy: Handle, sync: Handle, attribute: EGLint, value: *mut EGLAttrib) -> EGLBoolean {
    let value = unsafe { value.as_mut() };
    with_driver(|d, dev| d.get_sync_attrib(dev, dpy as usize, sync as usize, attribute, value))
}

/// EGL_KHR_fence_sync's form, answering an `EGLint`.
///
/// # Safety
/// `value` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetSyncAttribKHR(dpy: Handle, sync: Handle, attribute: EGLint, value: *mut EGLint) -> EGLBoolean {
    let value = unsafe { value.as_mut() };
    with_driver(|d, dev| {
        let mut wide: EGLAttrib = 0;
        let ok = d.get_sync_attrib(dev, dpy as usize, sync as usize, attribute, value.is_some().then_some(&mut wide));
        if ok == EGL_TRUE as EGLBoolean
            && let Some(value) = value
        {
            *value = wide as EGLint;
        }
        ok
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglWaitSync(dpy: Handle, sync: Handle, flags: EGLint) -> EGLBoolean {
    super::sync::wait_sync(&mut crate::gles::Global, dpy as usize, sync as usize, flags)
}

/// EGL_KHR_wait_sync's form, which answers an `EGLint`.
#[unsafe(no_mangle)]
pub extern "C" fn eglWaitSyncKHR(dpy: Handle, sync: Handle, flags: EGLint) -> EGLint {
    eglWaitSync(dpy, sync, flags) as EGLint
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDupNativeFenceFDANDROID(dpy: Handle, sync: Handle) -> EGLint {
    with_driver(|d, dev| d.dup_native_fence_fd(dev, dpy as usize, sync as usize))
}

// --- Images (EGL 1.5 §3.9, EGL_EXT_image_dma_buf_import; `super::image`) --

/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateImage(
    dpy: Handle,
    ctx: Handle,
    target: EGLenum,
    buffer: Handle,
    attrib_list: *const EGLAttrib,
) -> Handle {
    let attribs = unsafe { self::attrib_list(attrib_list, EGL_NONE as EGLAttrib) };
    h(with_driver(|d, dev| d.create_image(dev, dpy as usize, ctx as usize, target, buffer as usize, attribs)))
}

/// EGL_KHR_image_base's form, with `EGLint` attributes.
///
/// # Safety
/// `attrib_list` is NULL or `EGL_NONE`-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateImageKHR(
    dpy: Handle,
    ctx: Handle,
    target: EGLenum,
    buffer: Handle,
    attrib_list: *const EGLint,
) -> Handle {
    let attribs: Vec<EGLAttrib> =
        unsafe { self::attrib_list(attrib_list, EGL_NONE) }.iter().map(|&v| v as EGLAttrib).collect();
    h(with_driver(|d, dev| d.create_image(dev, dpy as usize, ctx as usize, target, buffer as usize, &attribs)))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroyImage(dpy: Handle, image: Handle) -> EGLBoolean {
    with_driver(|d, dev| d.destroy_image(dev, dpy as usize, image as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroyImageKHR(dpy: Handle, image: Handle) -> EGLBoolean {
    eglDestroyImage(dpy, image)
}

/// # Safety
/// `formats` is NULL or writable for `max` values; `num` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglQueryDmaBufFormatsEXT(dpy: Handle, max: EGLint, formats: *mut EGLint, num: *mut EGLint) -> EGLBoolean {
    let out = (!formats.is_null() && max > 0).then(|| unsafe { core::slice::from_raw_parts_mut(formats, max as usize) });
    let result = with_driver(|d, _| d.query_dmabuf_formats(dpy as usize, max, out));
    unsafe { report_count(result, num) }
}

/// # Safety
/// `modifiers` and `external_only` are NULL or writable for `max` values;
/// `num` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglQueryDmaBufModifiersEXT(
    dpy: Handle,
    format: EGLint,
    max: EGLint,
    modifiers: *mut u64,
    external_only: *mut EGLBoolean,
    num: *mut EGLint,
) -> EGLBoolean {
    let m = (!modifiers.is_null() && max > 0).then(|| unsafe { core::slice::from_raw_parts_mut(modifiers, max as usize) });
    let e = (!external_only.is_null() && max > 0)
        .then(|| unsafe { core::slice::from_raw_parts_mut(external_only, max as usize) });
    let result = with_driver(|d, _| d.query_dmabuf_modifiers(dpy as usize, format, max, m, e));
    unsafe { report_count(result, num) }
}

/// Reports a count query's answer through `num`.
///
/// # Safety
/// `num` is NULL or writable.
unsafe fn report_count(result: Result<EGLint>, num: *mut EGLint) -> EGLBoolean {
    match result {
        Ok(n) if !num.is_null() => {
            unsafe { num.write(n) };
            thread::report(Ok(EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
        }
        Ok(_) => thread::report(Err(EGL_BAD_PARAMETER), EGL_FALSE as EGLBoolean),
        Err(e) => thread::report(Err(e), EGL_FALSE as EGLBoolean),
    }
}

/// `glEGLImageTargetTexture2DOES` (GL_OES_EGL_image).
#[unsafe(no_mangle)]
pub extern "C" fn glEGLImageTargetTexture2DOES(target: crate::gles::GLenum, image: Handle) {
    crate::gles::texture::egl_image_target(&mut crate::gles::Global, target, image as usize, false)
}

/// `glEGLImageTargetRenderbufferStorageOES` (GL_OES_EGL_image).
#[unsafe(no_mangle)]
pub extern "C" fn glEGLImageTargetRenderbufferStorageOES(target: crate::gles::GLenum, image: Handle) {
    crate::gles::texture::egl_image_target(&mut crate::gles::Global, target, image as usize, true)
}

/// `void (*)(void)`, as `eglGetProcAddress` returns it.
pub type Proc = unsafe extern "C" fn();

macro_rules! procs {
    ($($name:ident),* $(,)?) => {
        /// Every function this library exports, by name: the functions
        /// listed below, then the GL stubs (`gles::stubs`).
        fn lookup(name: &[u8]) -> Option<Proc> {
            $(
                if name == stringify!($name).as_bytes() {
                    // SAFETY: a function pointer, returned as the generic
                    // pointer type the caller casts back (EGL 1.5 §3.11).
                    return Some(unsafe { core::mem::transmute::<*const (), Proc>($name as *const ()) });
                }
            )*
            crate::gles::stubs::lookup(name)
        }

        /// Every name in the table, for the header tests.
        #[cfg(test)]
        pub(crate) fn exported_names() -> &'static [&'static str] {
            &[$(stringify!($name)),*]
        }
    };
}

procs! {
    eglGetError, eglGetDisplay, eglGetPlatformDisplay, eglGetPlatformDisplayEXT,
    eglCreatePlatformWindowSurfaceEXT, eglCreatePlatformPixmapSurfaceEXT, eglInitialize, eglTerminate, eglQueryString,
    eglGetConfigs, eglChooseConfig, eglGetConfigAttrib, eglCreatePbufferSurface, eglDestroySurface,
    eglQuerySurface, eglBindAPI, eglQueryAPI, eglCreateContext, eglDestroyContext, eglMakeCurrent,
    eglGetCurrentContext, eglGetCurrentSurface, eglGetCurrentDisplay, eglQueryContext, eglSwapBuffers,
    eglSwapInterval, eglWaitClient, eglReleaseThread, eglGetProcAddress, eglCreateWindowSurface,
    eglCreatePlatformWindowSurface,
    eglCreatePixmapSurface, eglCreatePbufferFromClientBuffer, eglBindTexImage, eglReleaseTexImage,
    eglSurfaceAttrib, eglCopyBuffers, eglWaitGL, eglWaitNative,
    eglCreateSync, eglDestroySync, eglClientWaitSync, eglGetSyncAttrib, eglWaitSync,
    eglCreateSyncKHR, eglDestroySyncKHR, eglClientWaitSyncKHR, eglGetSyncAttribKHR, eglWaitSyncKHR,
    eglDupNativeFenceFDANDROID, eglCreateImage, eglCreateImageKHR, eglDestroyImage, eglDestroyImageKHR,
    eglQueryDmaBufFormatsEXT, eglQueryDmaBufModifiersEXT, glEGLImageTargetTexture2DOES,
    glEGLImageTargetRenderbufferStorageOES,
    glGetError, glGetString, glGetStringi, glGetBooleanv, glGetIntegerv, glGetFloatv, glViewport, glClearColor,
    glClear, glReadPixels, glFlush, glFinish, glActiveTexture, glBindBuffer, glBindFramebuffer,
    glBindRenderbuffer, glBindTexture, glBlendColor, glBlendEquation, glBlendEquationSeparate, glBlendFunc,
    glBlendFuncSeparate, glClearDepthf, glClearStencil, glColorMask, glCullFace, glDepthFunc, glDepthMask,
    glDepthRangef, glDisable, glDisableVertexAttribArray, glEnable, glEnableVertexAttribArray, glFrontFace,
    glGetVertexAttribfv, glGetVertexAttribiv, glGetVertexAttribPointerv, glHint, glIsEnabled, glLineWidth,
    glPixelStorei, glPolygonOffset, glSampleCoverage, glScissor, glStencilFunc, glStencilFuncSeparate,
    glStencilMask, glStencilMaskSeparate, glStencilOp, glStencilOpSeparate, glUseProgram, glVertexAttrib1f,
    glVertexAttrib1fv, glVertexAttrib2f, glVertexAttrib2fv, glVertexAttrib3f, glVertexAttrib3fv,
    glVertexAttrib4f, glVertexAttrib4fv, glVertexAttribPointer, glGenTextures, glDeleteTextures, glIsTexture,
    glTexImage2D, glTexSubImage2D, glCopyTexImage2D, glCopyTexSubImage2D, glCompressedTexImage2D,
    glCompressedTexSubImage2D, glTexParameteri, glTexParameterf, glTexParameteriv, glTexParameterfv,
    glGetTexParameteriv, glGetTexParameterfv, glGenerateMipmap, glGenFramebuffers, glDeleteFramebuffers,
    glIsFramebuffer, glCheckFramebufferStatus, glGenBuffers, glDeleteBuffers, glIsBuffer, glBufferData,
    glBufferSubData, glGetBufferParameteriv, glGenRenderbuffers, glDeleteRenderbuffers, glIsRenderbuffer,
    glRenderbufferStorage, glGetRenderbufferParameteriv, glFramebufferRenderbuffer, glFramebufferTexture2D,
    glGetFramebufferAttachmentParameteriv, glCreateShader, glDeleteShader, glIsShader, glShaderSource,
    glCompileShader, glGetShaderiv, glGetShaderInfoLog, glGetShaderSource, glGetShaderPrecisionFormat,
    glReleaseShaderCompiler, glShaderBinary, glCreateProgram, glDeleteProgram, glIsProgram, glAttachShader,
    glDetachShader, glGetAttachedShaders, glLinkProgram, glValidateProgram, glGetProgramiv,
    glGetProgramInfoLog, glBindAttribLocation, glGetActiveAttrib, glGetActiveUniform, glGetAttribLocation,
    glGetUniformLocation, glGetFragDataLocation, glGetUniformfv, glGetUniformiv, glUniform1f, glUniform1fv, glUniform1i,
    glUniform1iv, glUniform2f, glUniform2fv, glUniform2i, glUniform2iv, glUniform3f, glUniform3fv,
    glUniform3i, glUniform3iv, glUniform4f, glUniform4fv, glUniform4i, glUniform4iv, glUniformMatrix2fv,
    glUniformMatrix3fv, glUniformMatrix4fv, glDrawArrays, glDrawElements,
    glGetUniformuiv, glUniform1ui, glUniform2ui, glUniform3ui, glUniform4ui, glUniform1uiv, glUniform2uiv,
    glUniform3uiv, glUniform4uiv, glUniformMatrix2x3fv, glUniformMatrix3x2fv, glUniformMatrix2x4fv,
    glUniformMatrix4x2fv, glUniformMatrix3x4fv, glUniformMatrix4x3fv,
    glGenVertexArrays, glDeleteVertexArrays, glBindVertexArray, glIsVertexArray,
    glVertexAttribIPointer, glVertexAttribI4i, glVertexAttribI4ui, glVertexAttribI4iv, glVertexAttribI4uiv,
    glGetVertexAttribIiv, glGetVertexAttribIuiv, glVertexAttribDivisor, glDrawArraysInstanced, glDrawElementsInstanced,
    glTransformFeedbackVaryings, glGetTransformFeedbackVarying,
    glGetUniformIndices, glGetActiveUniformsiv, glGetUniformBlockIndex, glGetActiveUniformBlockiv,
    glGetActiveUniformBlockName, glUniformBlockBinding,
    glDrawRangeElements, glGetInteger64v, glCopyBufferSubData, glMapBufferRange, glFlushMappedBufferRange,
    glUnmapBuffer, glGetBufferPointerv, glGetBufferParameteri64v,
    glBindTransformFeedback, glIsTransformFeedback, glBindBufferBase, glBindBufferRange, glGetIntegeri_v,
    glGenTransformFeedbacks, glDeleteTransformFeedbacks, glBeginTransformFeedback, glEndTransformFeedback,
    glPauseTransformFeedback, glResumeTransformFeedback,
    glGetInteger64i_v, glDrawBuffers, glReadBuffer, glBindSampler, glGetQueryiv,
    glGenQueries, glDeleteQueries, glIsQuery, glBeginQuery, glEndQuery, glGetQueryObjectuiv,
    glFramebufferTextureLayer, glClearBufferiv, glClearBufferuiv, glClearBufferfv, glClearBufferfi,
    glTexImage3D, glTexSubImage3D, glCopyTexSubImage3D, glCompressedTexImage3D, glCompressedTexSubImage3D,
    glTexStorage2D, glTexStorage3D,
    glBlitFramebuffer, glRenderbufferStorageMultisample, glInvalidateFramebuffer, glInvalidateSubFramebuffer,
    glGetInternalformativ,
    glGenSamplers, glDeleteSamplers, glIsSampler, glSamplerParameteri, glSamplerParameteriv, glSamplerParameterf,
    glSamplerParameterfv, glGetSamplerParameteriv, glGetSamplerParameterfv,
    glFenceSync, glIsSync, glDeleteSync, glClientWaitSync, glWaitSync, glGetSynciv,
    glGetProgramBinary, glProgramBinary, glProgramParameteri,
    glGetGraphicsResetStatusEXT, glReadnPixelsEXT, glGetnUniformfvEXT, glGetnUniformivEXT,
    glGetGraphicsResetStatusKHR, glReadnPixelsKHR, glGetnUniformfvKHR, glGetnUniformivKHR,
}

/// `eglGetProcAddress` over a name without its terminator: the address of
/// any EGL or GL function this library defines, stubs included, and `None`
/// otherwise.
pub fn get_proc_address(name: &[u8]) -> Option<Proc> {
    thread::set_error(EGL_SUCCESS);
    lookup(name)
}

/// # Safety
/// `procname` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetProcAddress(procname: *const c_char) -> Option<Proc> {
    if procname.is_null() {
        thread::set_error(EGL_SUCCESS);
        return None;
    }
    get_proc_address(unsafe { CStr::from_ptr(procname) }.to_bytes())
}
