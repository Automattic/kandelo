//! wlroots 0.20.2's GLES2 renderer start-up on a GBM display over
//! `FakeDevice` (Rust GPU slice 7 Task 1, ruling J3): the EGL and GL calls
//! it makes, in its order, and its four shaders linked as it links them.
//!
//! WHY: wlroots treats a missing extension as fatal, and `abort()`s when
//! an extension it finds advertised has no entry point
//! (`render/egl.c` `load_egl_proc`, `render/gles2/renderer.c`
//! `load_gl_proc`). So the string answers and `eglGetProcAddress` must
//! agree, and every shader must compile and link, or Sway and Cage do not
//! start. The order and the checks are the census's (slice 7 ledger, Task
//! 0 Step 1), from `render/egl.c` and `render/gles2/renderer.c`.

use super::*;
use crate::gles::{self, GLenum, GLuint, Gpu};
use crate::kgpu::{Device, FakeDevice};
use core::ffi::{CStr, c_char};
use std::ffi::CString;
use std::string::String;
use std::vec::Vec;

const DEVICE: usize = 0x1000;
const DEVICE_FD: i32 = 3;

struct W {
    drv: Driver,
    dev: FakeDevice,
}

impl Gpu for W {
    type Dev = FakeDevice;
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
        f(&mut self.drv, &mut self.dev)
    }
    fn wait(&mut self, kgpu: u32, seqno: u64) -> core::result::Result<(), i32> {
        self.dev.wait(kgpu, seqno, -1)
    }
    fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> core::result::Result<(), i32> {
        self.dev.wait(kgpu, seqno, timeout_ns)
    }
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> core::result::Result<(), i32> {
        self.dev.fd_wait(fd, timeout_ns)
    }
    fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
        f(&mut self.dev)
    }
}

fn words(s: &CStr) -> Vec<&str> {
    s.to_str().unwrap().split(' ').collect()
}

/// wlroots 0.20.2's shaders, verbatim (`render/gles2/shaders/`; MIT).
const COMMON_VERT: &str = "uniform mat3 proj;
uniform mat3 tex_proj;
attribute vec2 pos;
varying vec2 v_texcoord;

void main() {
\tvec3 pos3 = vec3(pos, 1.0);
\tgl_Position = vec4(pos3 * proj, 1.0);
\tv_texcoord = (pos3 * tex_proj).xy;
}
";
/// Declares `v_color`, which the vertex shader does not; it is not
/// statically used, so the link succeeds (GLSL ES 1.00 §4.3.5).
const QUAD_FRAG: &str = "#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

varying vec4 v_color;
varying vec2 v_texcoord;
uniform vec4 color;

void main() {
\tgl_FragColor = color;
}
";
const TEX_RGBA_FRAG: &str = "#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

varying vec2 v_texcoord;
uniform sampler2D tex;
uniform float alpha;

void main() {
\tgl_FragColor = texture2D(tex, v_texcoord) * alpha;
}
";
const TEX_RGBX_FRAG: &str = "#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

varying vec2 v_texcoord;
uniform sampler2D tex;
uniform float alpha;

void main() {
\tgl_FragColor = vec4(texture2D(tex, v_texcoord).rgb, 1.0) * alpha;
}
";
/// Compiled only when `GL_OES_EGL_image_external` is listed, and then
/// fatally (renderer.c:666-678).
const TEX_EXTERNAL_FRAG: &str = "#extension GL_OES_EGL_image_external : require

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

varying vec2 v_texcoord;
uniform samplerExternalOES texture0;
uniform float alpha;

void main() {
\tgl_FragColor = texture2D(texture0, v_texcoord) * alpha;
}
";

fn shader(w: &mut W, kind: GLenum, text: &str) -> GLuint {
    let s = gles::create_shader(w, kind);
    let text = CString::new(text).unwrap();
    let ptr: *const c_char = text.as_ptr();
    unsafe { gles::shader_source(w, s, 1, &ptr, core::ptr::null()) };
    gles::compile_shader(w, s);
    assert_eq!(gles::get_shader(w, s, gles::GL_COMPILE_STATUS), Some(1), "compile failed: {}\n{text:?}", shader_log(w, s));
    s
}

fn shader_log(w: &mut W, s: GLuint) -> String {
    let mut buf = [0 as c_char; 2048];
    let mut len = 0;
    unsafe { gles::get_shader_info_log(w, s, buf.len() as i32, &mut len, buf.as_mut_ptr()) };
    let bytes: Vec<u8> = buf[..len as usize].iter().map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn program_log(w: &mut W, p: GLuint) -> String {
    let mut buf = [0 as c_char; 2048];
    let mut len = 0;
    unsafe { gles::get_program_info_log(w, p, buf.len() as i32, &mut len, buf.as_mut_ptr()) };
    let bytes: Vec<u8> = buf[..len as usize].iter().map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A program of `common.vert` and `frag`, linked as wlroots links it
/// (`link_program`): attach, link, check, detach.
fn link(w: &mut W, frag: &str) -> GLuint {
    let (v, f) = (shader(w, gles::GL_VERTEX_SHADER, COMMON_VERT), shader(w, gles::GL_FRAGMENT_SHADER, frag));
    let p = gles::create_program(w);
    gles::attach_shader(w, p, v);
    gles::attach_shader(w, p, f);
    gles::link_program(w, p);
    gles::detach_shader(w, p, v);
    gles::detach_shader(w, p, f);
    gles::delete_shader(w, v);
    gles::delete_shader(w, f);
    assert_eq!(gles::get_program(w, p, gles::GL_LINK_STATUS), Some(1), "link failed: {}\n{frag}", program_log(w, p));
    assert_eq!(gles::get_error(w), gles::GL_NO_ERROR);
    p
}

#[test]
fn wlroots_init_sequence_on_gbm() {
    let mut w = W { drv: Driver::new(), dev: FakeDevice::new() };
    w.dev.gbm.linked = true;
    w.dev.gbm.devices.insert(DEVICE, (DEVICE_FD, 77));

    // egl.c:195-210: the client extensions, with EGL_EXT_platform_base
    // fatal, then eglGetPlatformDisplayEXT through eglGetProcAddress
    // (abort on NULL).
    let client = words(w.drv.query_string(NO_HANDLE, EGL_EXTENSIONS).unwrap());
    for ext in ["EGL_EXT_client_extensions", "EGL_EXT_platform_base", "EGL_KHR_platform_gbm"] {
        assert!(client.contains(&ext), "{ext}: {client:?}");
    }
    // Optional client extensions wlroots would then load procs for.
    for ext in ["EGL_EXT_platform_device", "EGL_KHR_display_reference", "EGL_EXT_device_base", "EGL_KHR_debug"] {
        assert!(!client.contains(&ext), "{ext} is listed: its procs would be loaded");
    }
    assert!(get_proc_address(b"eglGetPlatformDisplayEXT").is_some());
    // egl.c:254.
    assert_eq!(thread::bind_api(EGL_OPENGL_ES_API as EGLenum), EGL_TRUE as EGLBoolean);
    // egl.c:384-398: the GBM display, with an EGLint list of EGL_NONE,
    // which is the core form's display.
    let gbm = EGL_PLATFORM_GBM_KHR as EGLenum;
    let dpy = w.drv.get_platform_display(&mut w.dev, gbm, DEVICE, &entry::widen_attribs(&[]));
    assert_ne!(dpy, NO_HANDLE, "error {:#x}", thread::get_error());
    assert_eq!(w.drv.get_platform_display(&mut w.dev, gbm, DEVICE, &[]), dpy);
    // egl.c:268-296.
    assert_eq!(w.drv.initialize(&mut w.dev, dpy, None, None), EGL_TRUE as EGLBoolean);
    let display = words(w.drv.query_string(dpy, EGL_EXTENSIONS).unwrap());
    // The fatal ones (egl.c:342-352, renderer.c:543-547), and those whose
    // procs it loads (egl.c:279-294, 354-364).
    for ext in [
        "EGL_KHR_image_base", "EGL_EXT_image_dma_buf_import", "EGL_EXT_image_dma_buf_import_modifiers",
        "EGL_EXT_create_context_robustness", "EGL_KHR_no_config_context", "EGL_KHR_surfaceless_context",
        "EGL_KHR_fence_sync", "EGL_ANDROID_native_fence_sync", "EGL_KHR_wait_sync",
    ] {
        assert!(display.contains(&ext), "{ext}: {display:?}");
    }
    for name in [
        "eglCreateImageKHR", "eglDestroyImageKHR", "eglQueryDmaBufFormatsEXT", "eglQueryDmaBufModifiersEXT",
        "eglCreateSyncKHR", "eglDestroySyncKHR", "eglDupNativeFenceFDANDROID", "eglWaitSyncKHR",
    ] {
        assert!(get_proc_address(name.as_bytes()).is_some(), "{name}");
    }
    assert!(!display.contains(&"EGL_IMG_context_priority"));

    // egl.c:107-189 `init_dmabuf_formats`: counts, then lists, then per
    // format the modifiers, none external-only.
    let n = w.drv.query_dmabuf_formats(dpy, 0, None).unwrap();
    let mut formats = vec![0; n as usize];
    assert_eq!(w.drv.query_dmabuf_formats(dpy, n, Some(&mut formats)).unwrap(), n);
    for &format in &formats {
        let m = w.drv.query_dmabuf_modifiers(dpy, format, 0, None, None).unwrap();
        let (mut mods, mut external) = (vec![0u64; m as usize], vec![1u32; m as usize]);
        assert_eq!(w.drv.query_dmabuf_modifiers(dpy, format, m, Some(&mut mods), Some(&mut external)).unwrap(), m);
        assert!(external.iter().all(|&e| e == EGL_FALSE as u32), "{format:#x} is external-only");
    }

    // egl.c:410-439: configless, ES 2, lose context on reset.
    let attribs = [
        EGL_CONTEXT_CLIENT_VERSION, 2,
        EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT, EGL_LOSE_CONTEXT_ON_RESET,
        EGL_NONE,
    ];
    let ctx = w.drv.create_context(&mut w.dev, dpy, NO_HANDLE, NO_HANDLE, &attribs);
    assert_ne!(ctx, NO_HANDLE, "error {:#x}", thread::get_error());
    // From here on, nothing waits or submits: queries answer from the
    // model, and a link queues its program for the next flush.
    let calls = w.dev.calls();
    // renderer.c:514: surfaceless.
    assert_eq!(w.drv.make_current(&mut w.dev, dpy, NO_HANDLE, NO_HANDLE, ctx), EGL_TRUE as EGLBoolean);

    // renderer.c:518-561: the extensions, three fatal.
    let gl = words(gles::get_string(&mut w, gles::GL_EXTENSIONS).expect("non-NULL"));
    for ext in [
        "GL_EXT_texture_format_BGRA8888", "GL_EXT_unpack_subimage", "GL_EXT_read_format_bgra",
        "GL_OES_texture_half_float_linear", "GL_OES_EGL_image", "GL_OES_EGL_image_external", "GL_KHR_robustness",
    ] {
        assert!(gl.contains(&ext), "{ext}: {gl:?}");
    }
    // Not listed, so their procs are never loaded (renderer.c:572-578,
    // 607-617).
    for ext in ["GL_KHR_debug", "GL_EXT_disjoint_timer_query"] {
        assert!(!gl.contains(&ext), "{ext} is listed: its procs would be loaded");
    }
    for name in ["glEGLImageTargetTexture2DOES", "glEGLImageTargetRenderbufferStorageOES", "glGetGraphicsResetStatusKHR"] {
        assert!(get_proc_address(name.as_bytes()).is_some(), "{name}");
    }
    // renderer.c:592-605: only LOSE_CONTEXT_ON_RESET makes wlroots load
    // the reset status query.
    let strategy = gles::get(&mut w, gles::GL_RESET_NOTIFICATION_STRATEGY_EXT).unwrap().integers();
    assert_eq!(strategy.0[0] as GLenum, gles::GL_LOSE_CONTEXT_ON_RESET_EXT);
    for name in [gles::GL_VERSION, gles::GL_VENDOR, gles::GL_RENDERER] {
        assert!(gles::get_string(&mut w, name).is_some());
    }

    // renderer.c:621-679: the four programs, the external one because
    // the extension is listed; any failure is fatal.
    for frag in [QUAD_FRAG, TEX_RGBA_FRAG, TEX_RGBX_FRAG, TEX_EXTERNAL_FRAG] {
        let p = link(&mut w, frag);
        for attrib in ["pos"] {
            let name = CString::new(attrib).unwrap();
            assert_eq!(unsafe { gles::get_attrib_location(&mut w, p, name.as_ptr()) }, 0);
        }
    }
    // The pass's reset check (pass.c:312-319) answers no reset.
    assert_eq!(gles::graphics_reset_status(&mut w), gles::GL_NO_ERROR);
    assert_eq!(gles::get_error(&mut w), gles::GL_NO_ERROR);
    assert_eq!(w.dev.calls(), calls, "no kgpu call beyond context creation");
    assert!(crate::sys::take_diagnostics().is_empty());
}
