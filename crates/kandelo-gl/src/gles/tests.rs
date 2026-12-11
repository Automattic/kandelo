//! The GLES2 skeleton over `FakeDevice`: every expectation is
//! GLES 2.0.25's, or a skeleton choice the plan documents.

use super::*;
use crate::egl::{self, DISPLAY, EGLint, NO_HANDLE};
use crate::kgpu::{Call, FakeDevice, FakeOp, KGPU_MAX_STREAM};
use kgpu_stream::{RECORD_HEADER_SIZE, STREAM_HEADER_SIZE};
use core::ffi::c_void;
use std::sync::Mutex;
use std::vec::Vec;

const EIO: i32 = -5;
const PBUFFER_ES2: [EGLint; 5] =
    [egl::EGL_SURFACE_TYPE, egl::EGL_PBUFFER_BIT, egl::EGL_RENDERABLE_TYPE, egl::EGL_OPENGL_ES2_BIT, egl::EGL_NONE];
const ES2: [EGLint; 3] = [egl::EGL_CONTEXT_CLIENT_VERSION, 2, egl::EGL_NONE];
pub(super) const ES3: [EGLint; 3] = [egl::EGL_CONTEXT_CLIENT_VERSION, 3, egl::EGL_NONE];

/// The driver over a fake device, with the lock modeled: `waits` counts the
/// waits made through `Gpu::wait`, which cannot run inside `locked`.
pub(super) struct Gl {
    pub(super) drv: Driver,
    pub(super) dev: FakeDevice,
    waits: usize,
}

impl Gpu for Gl {
    type Dev = FakeDevice;
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
        f(&mut self.drv, &mut self.dev)
    }
    fn wait(&mut self, kgpu: u32, seqno: u64) -> Result<(), i32> {
        self.waits += 1;
        self.dev.wait(kgpu, seqno, -1)
    }
    fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32> {
        self.waits += 1;
        self.dev.wait(kgpu, seqno, timeout_ns)
    }
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32> {
        self.waits += 1;
        self.dev.fd_wait(fd, timeout_ns)
    }
    fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
        f(&mut self.dev)
    }
}

/// One driver shared by threads, as the global lock shares it.
impl Gpu for &Mutex<Gl> {
    type Dev = FakeDevice;
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
        let mut g = self.lock().unwrap();
        let g = &mut *g;
        f(&mut g.drv, &mut g.dev)
    }
    fn wait(&mut self, kgpu: u32, seqno: u64) -> Result<(), i32> {
        self.lock().unwrap().wait(kgpu, seqno)
    }
    fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32> {
        self.lock().unwrap().wait_timeout(kgpu, seqno, timeout_ns)
    }
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32> {
        self.lock().unwrap().fd_wait(fd, timeout_ns)
    }
    fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
        f(&mut self.lock().unwrap().dev)
    }
}

impl Gl {
    fn init() -> Self {
        let mut g = Self { drv: Driver::new(), dev: FakeDevice::new(), waits: 0 };
        assert_eq!(g.drv.initialize(&mut g.dev, DISPLAY, None, None), 1);
        g
    }

    pub(super) fn config(&mut self) -> usize {
        let (mut configs, mut n) = ([0usize; 1], 0);
        assert_eq!(self.drv.choose_config(DISPLAY, &PBUFFER_ES2, Some(&mut configs), Some(&mut n)), 1);
        configs[0]
    }

    pub(super) fn pbuffer(&mut self, width: EGLint, height: EGLint) -> usize {
        let config = self.config();
        let attribs = [egl::EGL_WIDTH, width, egl::EGL_HEIGHT, height, egl::EGL_NONE];
        let s = self.drv.create_pbuffer_surface(DISPLAY, config, &attribs);
        assert_ne!(s, NO_HANDLE);
        s
    }

    pub(super) fn context(&mut self) -> usize {
        let config = self.config();
        let c = self.drv.create_context(&mut self.dev, DISPLAY, config, NO_HANDLE, &ES2);
        assert_ne!(c, NO_HANDLE);
        c
    }

    pub(super) fn make_current(&mut self, surface: usize, context: usize) -> u32 {
        self.drv.make_current(&mut self.dev, DISPLAY, surface, surface, context)
    }

    /// A context current with a `width`x`height` pbuffer: its surface name.
    pub(super) fn current_pbuffer(width: EGLint, height: EGLint) -> (Self, u32) {
        Self::current_pbuffer_with(width, height, &ES2)
    }

    /// An OpenGL ES 3.0 context current with a `width`x`height` pbuffer.
    pub(super) fn current_es3(width: EGLint, height: EGLint) -> (Self, u32) {
        Self::current_pbuffer_with(width, height, &ES3)
    }

    fn current_pbuffer_with(width: EGLint, height: EGLint, attribs: &[EGLint]) -> (Self, u32) {
        let mut g = Self::init();
        let config = g.config();
        let c = g.drv.create_context(&mut g.dev, DISPLAY, config, NO_HANDLE, attribs);
        assert_ne!(c, NO_HANDLE);
        let s = g.pbuffer(width, height);
        assert_eq!(g.make_current(s, c), 1);
        let name = g.drv.surface(s).unwrap().name();
        (g, name)
    }

    /// An OpenGL ES 3.0 context current with a `width`x`height` pbuffer
    /// of EGL config `id` (as `current_pbuffer_config`).
    pub(super) fn current_es3_config(id: EGLint, width: EGLint, height: EGLint) -> Self {
        let mut g = Self::init();
        let config = egl::config::by_key(id).map(|c| egl::config_handle(c.key())).unwrap();
        let c = g.drv.create_context(&mut g.dev, DISPLAY, config, NO_HANDLE, &ES3);
        let attribs = [egl::EGL_WIDTH, width, egl::EGL_HEIGHT, height, egl::EGL_NONE];
        let s = g.drv.create_pbuffer_surface(DISPLAY, config, &attribs);
        assert_eq!(g.make_current(s, c), 1);
        g
    }

    /// A context current with a 4x4 pbuffer of EGL config `id` (1: no
    /// depth or stencil, 2: depth 24, 3: depth 24 and stencil 8).
    pub(super) fn current_pbuffer_config(id: EGLint) -> Self {
        Self::current_config_with(id, &ES2)
    }

    fn current_config_with(id: EGLint, context: &[EGLint]) -> Self {
        let mut g = Self::init();
        let config = egl::config::by_key(id).map(|c| egl::config_handle(c.key())).unwrap();
        let c = g.drv.create_context(&mut g.dev, DISPLAY, config, NO_HANDLE, context);
        let attribs = [egl::EGL_WIDTH, 4, egl::EGL_HEIGHT, 4, egl::EGL_NONE];
        let s = g.drv.create_pbuffer_surface(DISPLAY, config, &attribs);
        assert_eq!(g.make_current(s, c), 1);
        g
    }

    pub(super) fn current_surfaceless() -> Self {
        let mut g = Self::init();
        let c = g.context();
        assert_eq!(g.make_current(NO_HANDLE, c), 1);
        g
    }

    /// Every context's submissions. The eglInitialize device probe's empty
    /// one is not a context's, and is left out.
    pub(super) fn submits(&self) -> Vec<(Vec<Command>, Vec<Buffer>)> {
        self.dev
            .log()
            .iter()
            .filter_map(|c| match c {
                Call::Submit { commands, buffers, .. } if !crate::kgpu::is_probe(commands) => {
                    Some((commands.clone(), buffers.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// The commands queued and not yet submitted.
    fn queued(&mut self) -> usize {
        let (_, r) = egl::current().expect("current");
        self.drv.context_mut(r).unwrap().cmds.stream_len()
    }
}

pub(super) fn ints(g: &mut impl Gpu, pname: GLenum) -> Vec<i32> {
    let (v, n) = get(g, pname).expect("a value").integers();
    v[..n].to_vec()
}

fn floats(g: &mut impl Gpu, pname: GLenum) -> Vec<f32> {
    let (v, n) = get(g, pname).expect("a value").floats();
    v[..n].to_vec()
}

fn booleans(g: &mut impl Gpu, pname: GLenum) -> Vec<GLboolean> {
    let (v, n) = get(g, pname).expect("a value").booleans();
    v[..n].to_vec()
}

/// A wait on a context's work, not the eglInitialize probe's (context 1).
fn is_context_wait(c: &Call) -> bool {
    matches!(c, Call::Wait { context: 2.., .. })
}

pub(super) fn diags() -> Vec<String> {
    crate::sys::take_diagnostics()
}

fn read(g: &mut impl Gpu, x: i32, y: i32, w: i32, h: i32, format: GLenum, type_: GLenum, pixels: &mut [u8]) {
    let ptr = if pixels.is_empty() { core::ptr::null_mut() } else { pixels.as_mut_ptr() };
    unsafe { read_pixels(g, x, y, w, h, format, type_, ptr) }
}

#[test]
fn clear_and_read_encodes_exact_stream() {
    let (mut g, n) = Gl::current_pbuffer(16, 8);
    clear_color(&mut g, 0.2, 0.4, 0.6, 1.0);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let mut pixels = vec![0xAB_u8; 16 * 8 * 4];
    read(&mut g, 0, 0, 16, 8, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let buffer = Buffer::memory(pixels.as_ptr() as usize as u64, 512, crate::kgpu::KGPU_ACCESS_WRITE);
    assert_eq!(g.submits(), [(
        vec![
            Command::SurfaceCreate { surface: n, width: 16, height: 8, depth_bits: 0, stencil_bits: 0, format: 0 },
            Command::SurfaceBind { surface: n },
            Command::Viewport { x: 0, y: 0, w: 16, h: 8 },
            Command::ClearColor { r: 0.2, g: 0.4, b: 0.6, a: 1.0 },
            Command::Clear { mask: 0x4000 },
            Command::ReadPixels { x: 0, y: 0, w: 16, h: 8, type_: 0x1401, buffer: 0 },
        ],
        vec![buffer],
    )]);
    // The read waited, forever, for exactly that submission, through the
    // unlocked wait.
    assert_eq!(g.dev.log().last(), Some(&Call::Wait { context: 2, seqno: 2, timeout_ns: -1 }));
    assert_eq!(g.waits, 1);
    assert!(diags().is_empty());
}

#[test]
fn the_stream_is_the_encoder_s() {
    // The header this crate finishes by hand is the one Encoder writes.
    let mut cmds = CommandBuffer::new(7);
    let mut dev = FakeDevice::new();
    let commands = [Command::Viewport { x: 1, y: 2, w: 3, h: 4 }, Command::Clear { mask: 0x4000 }];
    for c in commands {
        cmds.record(&mut dev, c).unwrap();
    }
    let mut expected = [0u8; 64];
    let mut e = kgpu_stream::Encoder::new(&mut expected, 7);
    e.viewport(1, 2, 3, 4).unwrap();
    e.clear(0x4000).unwrap();
    let len = e.finish().unwrap();
    assert_eq!(cmds.stream_len(), len);
    struct Bytes(Vec<u8>);
    impl crate::egl::native::Native for Bytes {}
    impl crate::egl::native::WaylandNative for Bytes {}

    impl Device for Bytes {
        fn context_create(&mut self) -> Result<u32, i32> {
            unreachable!()
        }
        fn context_destroy(&mut self, _: u32) -> Result<(), i32> {
            unreachable!()
        }
        fn submit(&mut self, _: u32, stream: &[u8], _: &[Buffer]) -> Result<u64, i32> {
            self.0 = stream.to_vec();
            Ok(1)
        }
        fn wait(&mut self, _: u32, _: u64, _: i64) -> Result<(), i32> {
            unreachable!()
        }
        fn status(&mut self, _: u32) -> Result<(i32, u32), i32> {
            unreachable!()
        }
        fn fence_export(&mut self, _: u32, _: u64) -> Result<i32, i32> {
            unreachable!()
        }
        fn fd_wait(&mut self, _: i32, _: i64) -> Result<(), i32> {
            unreachable!()
        }
        fn fd_is_sync_file(&mut self, _: i32) -> bool {
            unreachable!()
        }
        fn fd_dup(&mut self, _: i32) -> Result<i32, i32> {
            unreachable!()
        }
        fn fd_close(&mut self, _: i32) {
            unreachable!()
        }
        fn drm_open(&mut self) -> Result<i32, i32> {
            unreachable!()
        }
        fn prime_to_handle(&mut self, _: i32, _: i32) -> Result<u32, i32> {
            unreachable!()
        }
        fn gem_close(&mut self, _: i32, _: u32) {
            unreachable!()
        }
        fn bo_is_cpu(&mut self, _: i32, _: u32) -> bool {
            unreachable!()
        }
        fn bo_check_format(&mut self, _: i32, _: u32, _: u32) -> Result<(), i32> {
            unreachable!()
        }
        fn dmabuf_size(&mut self, _: i32) -> Result<u64, i32> {
            unreachable!()
        }
    }
    let mut bytes = Bytes(Vec::new());
    assert_eq!(cmds.flush(&mut bytes), Ok(Some(1)));
    assert_eq!(bytes.0, expected[..len]);
    assert!(cmds.is_empty());
    assert_eq!(cmds.flush(&mut bytes), Ok(None), "nothing queued, nothing submitted");
}

#[test]
fn get_calls_make_no_device_calls() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    for _ in 0..3 {
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert!(get_string(&mut g, GL_VERSION).is_some());
        for pname in state::PNAMES {
            let _ = (ints(&mut g, *pname), floats(&mut g, *pname), booleans(&mut g, *pname));
        }
        viewport(&mut g, 1, 1, 2, 2);
        clear_color(&mut g, 0.5, 0.5, 0.5, 0.5);
        clear(&mut g, GL_COLOR_BUFFER_BIT);
    }
    assert_eq!(g.dev.calls(), calls, "no kgpu trip until a flush");
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn extension_list_is_the_extension_string() {
    let joined: Vec<&str> = EXTENSION_LIST.iter().map(|e| e.to_str().unwrap()).collect();
    assert_eq!(joined.join(" "), EXTENSIONS.to_str().unwrap());
}

#[test]
fn get_string_i_lists_the_extensions() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let n = get(&mut g, es3::GL_NUM_EXTENSIONS).unwrap().integers();
    assert_eq!(n.1, 1);
    assert_eq!(n.0[0] as usize, EXTENSION_LIST_ES3.len());
    for (i, name) in EXTENSION_LIST_ES3.iter().enumerate() {
        assert_eq!(get_string_i(&mut g, GL_EXTENSIONS, i as GLuint), Some(*name));
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(get_string_i(&mut g, GL_EXTENSIONS, EXTENSION_LIST_ES3.len() as GLuint), None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(get_string_i(&mut g, GL_VENDOR, 0), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // An ES 3.0 entry point: ES 2.0 does not define it.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(get_string_i(&mut g, GL_EXTENSIONS, 0), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn version_queries_are_es3_only() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(get(&mut g, es3::GL_MAJOR_VERSION).unwrap(), state::Value::int(3));
    assert_eq!(get(&mut g, es3::GL_MINOR_VERSION).unwrap(), state::Value::int(0));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    for pname in [es3::GL_MAJOR_VERSION, es3::GL_MINOR_VERSION, es3::GL_NUM_EXTENSIONS] {
        assert!(get(&mut g, pname).is_none());
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
}

#[test]
fn es3_enums_on_an_es2_context_stay_invalid_enum() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    for pname in [es3::GL_MAX_3D_TEXTURE_SIZE, es3::GL_UNIFORM_BUFFER_BINDING, es3::GL_RASTERIZER_DISCARD] {
        assert!(get(&mut g, pname).is_none());
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    assert_eq!(state(&mut g, |s| s.is_enabled(es3::GL_RASTERIZER_DISCARD)), Some(GL_FALSE));
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert!(diags().is_empty());
}

#[test]
fn unmodeled_es3_enum_aborts_on_an_es3_context_after_unlock() {
    // Not an error ES 3.0 would raise: the call says it is not implemented.
    // Any ES 3.0 token glGet does not answer takes this path, a format as
    // well as a parameter not modeled yet.
    let (g, _) = Gl::current_es3(4, 4);
    let shared = Mutex::new(g);
    let call = || get(&mut &shared, es3::GL_RGBA32F);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
    assert!(r.is_err(), "an unmodeled enum must not answer");
    assert!(!shared.is_poisoned(), "the abort ran under the driver lock");
    assert_eq!(diags(), ["kandelo-gl: OpenGL ES 3.0 enum 0x8814 not implemented\n"]);
    // Values that are not ES 3.0 enums are still GL_INVALID_ENUM.
    let mut g = shared.into_inner().unwrap();
    assert!(get(&mut g, 0x1234).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
}

#[test]
fn es3_tokens_match_the_gles3_header() {
    let header = include_str!("../../../../libc/musl-overlay/include/GLES3/gl3.h");
    let start = header.find("#ifndef GL_ES_VERSION_3_0").unwrap();
    let end = header.find("#endif /* GL_ES_VERSION_3_0 */").unwrap();
    let defines: Vec<(&str, &str)> = header[start..end]
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next() == Some("#define")).then(|| (w.next().unwrap(), w.next().unwrap_or("")))
        })
        .filter(|(name, _)| *name != "GL_ES_VERSION_3_0")
        .collect();
    let parse = |v: &str| u64::from_str_radix(v.trim_start_matches("0x").trim_end_matches(['u', 'l']), 16).unwrap();
    let mut ours: Vec<(&str, u64)> = es3::HEADER_ENUMS.iter().map(|&(n, v)| (n, u64::from(v))).collect();
    for (n, v) in [
        ("GL_MAP_READ_BIT", es3::GL_MAP_READ_BIT),
        ("GL_MAP_WRITE_BIT", es3::GL_MAP_WRITE_BIT),
        ("GL_MAP_INVALIDATE_RANGE_BIT", es3::GL_MAP_INVALIDATE_RANGE_BIT),
        ("GL_MAP_INVALIDATE_BUFFER_BIT", es3::GL_MAP_INVALIDATE_BUFFER_BIT),
        ("GL_MAP_FLUSH_EXPLICIT_BIT", es3::GL_MAP_FLUSH_EXPLICIT_BIT),
        ("GL_MAP_UNSYNCHRONIZED_BIT", es3::GL_MAP_UNSYNCHRONIZED_BIT),
        ("GL_SYNC_FLUSH_COMMANDS_BIT", es3::GL_SYNC_FLUSH_COMMANDS_BIT),
        ("GL_INVALID_INDEX", u32::from(es3::GL_INVALID_INDEX)),
    ] {
        ours.push((n, u64::from(v)));
    }
    ours.push(("GL_TIMEOUT_IGNORED", es3::GL_TIMEOUT_IGNORED));
    let mut theirs: Vec<(&str, u64)> = defines.iter().map(|&(n, v)| (n, parse(v))).collect();
    ours.sort_unstable();
    theirs.sort_unstable();
    assert_eq!(ours, theirs);
    assert_eq!(es3::HEADER_ENUMS.len(), 312);
}

#[test]
fn version_strings_follow_the_context() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(get_string(&mut g, GL_VERSION), Some(c"OpenGL ES 3.0 kandelo-gl"));
    assert_eq!(get_string(&mut g, GL_SHADING_LANGUAGE_VERSION), Some(c"OpenGL ES GLSL ES 3.00"));
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(get_string(&mut g, GL_VERSION), Some(c"OpenGL ES 2.0 kandelo-gl"));
    assert_eq!(get_string(&mut g, GL_SHADING_LANGUAGE_VERSION), Some(c"OpenGL ES GLSL ES 1.00"));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn modeled_values_and_conversions() {
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    assert_eq!(get_string(&mut g, GL_VENDOR), Some(c"Kandelo"));
    assert_eq!(get_string(&mut g, GL_RENDERER), Some(c"kandelo-gl (WebGL 2)"));
    assert_eq!(get_string(&mut g, GL_VERSION), Some(c"OpenGL ES 2.0 kandelo-gl"));
    assert_eq!(get_string(&mut g, GL_SHADING_LANGUAGE_VERSION), Some(c"OpenGL ES GLSL ES 1.00"));
    assert_eq!(
        get_string(&mut g, GL_EXTENSIONS),
        Some(c"GL_OES_rgb8_rgba8 GL_OES_standard_derivatives GL_EXT_robustness GL_OES_EGL_image GL_OES_EGL_sync GL_OES_texture_half_float GL_OES_texture_half_float_linear GL_EXT_color_buffer_half_float GL_EXT_texture_rg GL_EXT_texture_format_BGRA8888 GL_EXT_unpack_subimage GL_EXT_read_format_bgra GL_KHR_robustness GL_OES_EGL_image_external GL_OES_texture_npot")
    );
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(get_string(&mut g, GL_VIEWPORT), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(ints(&mut g, GL_MAX_VIEWPORT_DIMS), [4096, 4096]);
    assert_eq!(floats(&mut g, GL_MAX_VIEWPORT_DIMS), [4096.0, 4096.0]);
    for pname in [GL_RED_BITS, GL_GREEN_BITS, GL_BLUE_BITS, GL_ALPHA_BITS] {
        assert_eq!(ints(&mut g, pname), [8]);
    }
    assert_eq!(ints(&mut g, GL_DEPTH_BITS), [0]);
    assert_eq!(booleans(&mut g, GL_STENCIL_BITS), [GL_FALSE]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [GL_RGBA as i32]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_BYTE as i32]);
    // Clear color: stored unclamped (GL_EXT_color_buffer_half_float
    // §4.2.3), NaN as 0; integers by Table 4.4's INT rule.
    assert_eq!(floats(&mut g, GL_COLOR_CLEAR_VALUE), [0.0; 4]);
    assert_eq!(booleans(&mut g, GL_COLOR_CLEAR_VALUE), [GL_FALSE; 4]);
    clear_color(&mut g, -1.0, 0.5, 2.0, f32::NAN);
    assert_eq!(floats(&mut g, GL_COLOR_CLEAR_VALUE), [-1.0, 0.5, 2.0, 0.0]);
    assert_eq!(ints(&mut g, GL_COLOR_CLEAR_VALUE), [-i32::MAX, 1_073_741_823, i32::MAX, 0]);
    assert_eq!(booleans(&mut g, GL_COLOR_CLEAR_VALUE), [GL_TRUE, GL_TRUE, GL_TRUE, GL_FALSE]);
    // Viewport: integers, coerced to floats, nonzero is true.
    viewport(&mut g, -3, 0, 5, 7);
    assert_eq!(floats(&mut g, GL_VIEWPORT), [-3.0, 0.0, 5.0, 7.0]);
    assert_eq!(booleans(&mut g, GL_VIEWPORT), [GL_TRUE, GL_FALSE, GL_TRUE, GL_TRUE]);
    // An invalid pname: GL_INVALID_ENUM, nothing written.
    assert!(get(&mut g, 0x1234).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn viewport_defaults_to_surface_size() {
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    assert_eq!(ints(&mut g, GL_VIEWPORT), [0, 0, 16, 8]);
    // Negative sizes are refused; large ones clamped (§2.12.1).
    viewport(&mut g, 1, 2, -1, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(ints(&mut g, GL_VIEWPORT), [0, 0, 16, 8], "the refused call changes nothing");
    viewport(&mut g, -5, 6, 100_000, 4097);
    assert_eq!(ints(&mut g, GL_VIEWPORT), [-5, 6, 4096, 4096]);
    // The same value again is not re-encoded.
    let queued = g.queued();
    viewport(&mut g, -5, 6, 4096, 4096);
    clear_color(&mut g, 0.0, 0.0, 0.0, 0.0);
    assert_eq!(g.queued(), queued);

    // A context first made current surfaceless keeps 0x0 (EGL 1.5 §3.7.3),
    // and a 0x0 pbuffer gives 0x0 as well.
    let mut g = Gl::current_surfaceless();
    assert_eq!(ints(&mut g, GL_VIEWPORT), [0, 0, 0, 0]);
    assert_eq!(ints(&mut g, GL_RED_BITS), [0], "no color buffer surfaceless");
    let (mut g, _) = Gl::current_pbuffer(0, 0);
    assert_eq!(ints(&mut g, GL_VIEWPORT), [0, 0, 0, 0]);
}

#[test]
fn state_set_surfaceless_is_encoded_at_bind() {
    let mut g = Gl::init();
    let (c, s) = (g.context(), g.pbuffer(4, 4));
    assert_eq!(g.make_current(NO_HANDLE, c), 1);
    viewport(&mut g, 1, 1, 2, 2);
    clear_color(&mut g, 1.0, 0.0, 0.0, 1.0);
    assert_eq!(g.queued(), 0, "nothing is encoded without a surface");
    assert_eq!(g.make_current(s, c), 1);
    assert_eq!(ints(&mut g, GL_VIEWPORT), [1, 1, 2, 2], "§3.7.3: only the first make-current sets it");
    flush(&mut g);
    let name = g.drv.surface(s).unwrap().name();
    assert_eq!(g.submits(), [(
        vec![
            Command::SurfaceCreate { surface: name, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
            Command::SurfaceBind { surface: name },
            Command::Viewport { x: 1, y: 1, w: 2, h: 2 },
            Command::ClearColor { r: 1.0, g: 0.0, b: 0.0, a: 1.0 },
        ],
        vec![],
    )]);
    assert!(!g.dev.log().iter().any(is_context_wait), "glFlush does not wait");
}

#[test]
fn first_error_sticks() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    clear(&mut g, 0x1);
    viewport(&mut g, 0, 0, -1, -1);
    assert!(get_string(&mut g, 0).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE, "the first error");
    assert_eq!(get_error(&mut g), GL_NO_ERROR, "and only it");
}

#[test]
fn clear_surfaceless_invalid_framebuffer_operation() {
    let mut g = Gl::current_surfaceless();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    assert_eq!(g.queued(), 0);
    flush(&mut g);
    finish(&mut g);
    assert!(g.submits().is_empty(), "nothing encoded, nothing submitted");
    assert_eq!(g.waits, 0);
}

#[test]
fn clear_bad_mask_invalid_value() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let queued = g.queued();
    for mask in [0x1, 0x8000, GL_COLOR_BUFFER_BIT | 0x2] {
        clear(&mut g, mask);
        assert_eq!(get_error(&mut g), GL_INVALID_VALUE, "{mask:#x}");
    }
    assert_eq!(g.queued(), queued);
    clear(&mut g, GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(g.queued(), queued + RECORD_HEADER_SIZE + 4);
}

#[test]
fn read_pixels_negative_invalid_value() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut pixels = vec![0u8; 64];
    let calls = g.dev.calls();
    read(&mut g, 0, 0, -1, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    read(&mut g, 0, 0, 4, -1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(g.dev.calls(), calls);
}

#[test]
fn read_pixels_bad_format_invalid_operation() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut pixels = vec![0u8; 64];
    let calls = g.dev.calls();
    // Allowable enums in an unsupported pair (§4.3.1).
    for (format, type_) in [
        (GL_RGB, GL_UNSIGNED_BYTE),
        (GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4),
        (GL_ALPHA, GL_UNSIGNED_BYTE),
        (GL_RGB, GL_UNSIGNED_SHORT_5_6_5),
        // Ruling S14: Table 3.4's luminance formats are allowable enums
        // that ReadPixels never accepts.
        (GL_LUMINANCE, GL_UNSIGNED_BYTE),
        (GL_LUMINANCE_ALPHA, GL_UNSIGNED_BYTE),
    ] {
        read(&mut g, 0, 0, 4, 4, format, type_, &mut pixels);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{format:#x} {type_:#x}");
    }
    // RGBA floats are the first pair of a floating-point buffer only
    // (GL_EXT_color_buffer_half_float §4.3.1), and half floats its second.
    for (format, type_) in [(GL_RGBA, GL_FLOAT), (GL_RGBA, GL_HALF_FLOAT_OES)] {
        read(&mut g, 0, 0, 4, 4, format, type_, &mut pixels);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{format:#x} {type_:#x}");
    }
    // Not allowable for ReadPixels at all (§2.5).
    for (format, type_) in [
        (GL_RGBA, 0x1407),
        (0x1234, GL_UNSIGNED_BYTE),
        (GL_DEPTH_BITS, GL_UNSIGNED_BYTE),
    ] {
        read(&mut g, 0, 0, 4, 4, format, type_, &mut pixels);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{format:#x} {type_:#x}");
    }
    assert_eq!(g.dev.calls(), calls);
    // Surfaceless: the framebuffer is incomplete (§4.4.5).
    let mut g = Gl::current_surfaceless();
    let calls = g.dev.calls();
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    assert_eq!(g.dev.calls(), calls);
}

#[test]
fn read_pixels_zero_area_no_submit() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    let mut pixels = vec![0u8; 64];
    read(&mut g, 0, 0, 0, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    read(&mut g, 0, 0, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, &mut []);
    // Entirely outside the surface: nothing to read, the pixels stay.
    pixels.fill(0xAB);
    read(&mut g, 4, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    read(&mut g, -4, -4, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert!(pixels.iter().all(|&b| b == 0xAB));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(g.dev.calls(), calls);
    // A 0x0 pbuffer has 1x1 storage, but the read clips to its EGL size.
    let (mut g, _) = Gl::current_pbuffer(0, 0);
    let calls = g.dev.calls();
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!((get_error(&mut g), g.dev.calls()), (GL_NO_ERROR, calls));
}

#[test]
fn read_pixels_partly_outside_reads_the_inside() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut pixels = vec![0xAB_u8; 3 * 2 * 4];
    // Columns 3..6 of rows -1..1: only (3, 0) is inside.
    read(&mut g, 3, -1, 3, 2, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    let (commands, buffers) = g.submits().pop().unwrap();
    assert_eq!(commands.last(), Some(&Command::ReadPixels { x: 3, y: 0, w: 1, h: 1, type_: 0x1401, buffer: 0 }));
    assert_eq!(buffers.len(), 1);
    assert_eq!(buffers[0].len, 4);
    assert_ne!(buffers[0].addr, pixels.as_ptr() as usize as u64, "a staging buffer");
    // The staged pixel (zeros: the fake writes nothing) lands at row 1,
    // column 0; the rest stays.
    let mut expected = vec![0xAB_u8; 24];
    expected[12..16].fill(0);
    assert_eq!(pixels, expected);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn read_pixels_null_invalid_value() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut []);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // A range no wasm32 buffer can be: refused rather than handed on.
    let mut one = [0u8; 4];
    read(&mut g, 0, 0, 65536, 65536, GL_RGBA, GL_UNSIGNED_BYTE, &mut one);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(g.dev.calls(), calls);
}

#[test]
fn no_current_context_is_noop() {
    let mut g = Gl::init();
    assert_eq!(egl::current(), None);
    let calls = g.dev.calls();
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(get_string(&mut g, GL_VENDOR), None);
    assert_eq!(get_string(&mut g, 0x1234), None);
    assert!(get(&mut g, GL_VIEWPORT).is_none());
    assert!(get(&mut g, GL_DEPTH_RANGE).is_none(), "no abort without a context");
    viewport(&mut g, 0, 0, -1, -1);
    clear_color(&mut g, 1.0, 1.0, 1.0, 1.0);
    clear(&mut g, 0xFFFF_FFFF);
    let mut pixels = [0xABu8; 4];
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    flush(&mut g);
    finish(&mut g);
    assert_eq!(pixels, [0xAB; 4]);
    assert_eq!((g.dev.calls(), g.waits), (calls, 0));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn two_threads_errors_isolated() {
    let shared = Mutex::new(Gl::init());
    let (a, b, s) = {
        let mut g = shared.lock().unwrap();
        (g.context(), g.context(), g.pbuffer(8, 8))
    };
    assert_eq!(shared.lock().unwrap().make_current(s, a), 1);
    clear(&mut &shared, 0x1);
    viewport(&mut &shared, 1, 2, 3, 4);
    std::thread::scope(|scope| {
        let shared = &shared;
        scope
            .spawn(move || {
                assert_eq!(shared.lock().unwrap().make_current(NO_HANDLE, b), 1);
                assert_eq!(get_error(&mut &*shared), GL_NO_ERROR, "a's error is a's");
                assert_eq!(ints(&mut &*shared, GL_VIEWPORT), [0, 0, 0, 0], "and so is its viewport");
                clear(&mut &*shared, GL_COLOR_BUFFER_BIT);
                assert_eq!(get_error(&mut &*shared), GL_INVALID_FRAMEBUFFER_OPERATION);
                assert!(get_string(&mut &*shared, 7).is_none());
            })
            .join()
            .unwrap();
    });
    assert_eq!(get_error(&mut &shared), GL_INVALID_VALUE);
    assert_eq!(get_error(&mut &shared), GL_NO_ERROR, "b's INVALID_ENUM stayed b's");
    assert_eq!(ints(&mut &shared, GL_VIEWPORT), [1, 2, 3, 4]);
}

#[test]
fn eio_wait_loses_context() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    diags();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, EIO);
    let mut pixels = vec![0xAB_u8; 64];
    read(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert!(pixels.iter().all(|&b| b == 0xAB), "a lost read leaves the pixels");
    let calls = g.dev.calls();
    // Later GL calls do nothing.
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    clear(&mut g, 0x1);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    read(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    flush(&mut g);
    finish(&mut g);
    assert_eq!(g.dev.calls(), calls, "nothing more reaches the device");
    let s = g.drv.get_current_surface(egl::EGL_DRAW);
    assert_eq!(g.drv.swap_buffers(&mut g.dev, DISPLAY, s), 0);
    assert_eq!(egl::thread::get_error(), egl::EGL_CONTEXT_LOST);
    assert_eq!(g.dev.calls(), calls);
    assert_eq!(diags(), ["kandelo-gl: glReadPixels: GPU context lost\n"], "exactly one diagnostic");
}

#[test]
fn unexpected_wait_errors_are_loud() {
    // ETIMEDOUT cannot happen with an infinite timeout, so it is a defect.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    diags();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, -110);
    finish(&mut g);
    assert_eq!(diags(), ["kandelo-gl: glFinish: kgpu wait failed: ETIMEDOUT\n"]);
    let calls = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "the context is lost");
}

#[test]
fn finish_waits_for_the_last_submission() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    // Nothing new is queued: finish waits for the flushed submission.
    finish(&mut g);
    assert_eq!(g.dev.log().last(), Some(&Call::Wait { context: 2, seqno: 2, timeout_ns: -1 }));
    assert_eq!((g.submits().len(), g.waits), (1, 1));
    // A context that never submitted has nothing to wait for.
    let mut g = Gl::current_surfaceless();
    finish(&mut g);
    assert_eq!(g.waits, 0);
}

/// The streams `g`'s current context holds until they retire.
fn held(g: &mut Gl) -> usize {
    with_context(g, |c, _| c.cmds.in_flight()).unwrap()
}

// The GPU worker copies a stream out of guest memory when it drains the
// submission, not at the submit, so a flushed stream must keep its bytes
// until it retires. FakeDevice checks that at every submit and wait.
// dEQP found this: reusing the buffer let the next stream's header
// overwrite one in flight, and the executor faulted the context (EPROTO).
#[test]
fn submitted_streams_stay_unchanged_until_retired() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let held_before = held(&mut g);
    for i in 0..cmdbuf::RECLAIM_AT - 1 {
        clear_color(&mut g, i as f32 / 8.0, 0.0, 0.0, 1.0);
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    assert_eq!(held(&mut g), held_before + cmdbuf::RECLAIM_AT - 1);
    assert!(!g.dev.log().iter().any(is_context_wait), "below RECLAIM_AT a flush does not poll");
    // A finish retires everything up to its submission.
    finish(&mut g);
    assert_eq!(held(&mut g), 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

/// The sequence numbers of the context waits logged after `from`, each
/// with its timeout.
fn context_waits_since(g: &Gl, from: usize) -> Vec<(u64, i64)> {
    g.dev.log()[from..]
        .iter()
        .filter_map(|c| match c {
            Call::Wait { context: 2.., seqno, timeout_ns } => Some((*seqno, *timeout_ns)),
            _ => None,
        })
        .collect()
}

/// How many submissions were logged after `from`.
fn seqnos_since(g: &Gl, from: usize) -> usize {
    g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Submit { .. })).count()
}

// Ruling F15: the retention limit is a submission throttle, as a native
// driver's is. A flush that finds `RECLAIM_AT` streams held waits, without
// the lock, for the oldest to retire: one real kgpu wait (no zero-timeout
// poll first), so in-flight GPU work per context stays bounded.
#[test]
fn submitting_past_the_limit_waits_once_on_the_oldest() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let start = g.dev.calls();
    for _ in 0..cmdbuf::RECLAIM_AT {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    assert_eq!(held(&mut g), cmdbuf::RECLAIM_AT);
    assert_eq!(context_waits_since(&g, start), [], "below the limit a flush does not wait");
    assert_eq!(g.waits, 0);
    let oldest = with_context(&mut g, |c, _| c.cmds.oldest_held_for_test()).unwrap().expect("held");
    let before = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(seqnos_since(&g, before), 1);
    assert_eq!(context_waits_since(&g, before), [(oldest, -1)], "exactly one blocking wait, on the oldest");
    assert_eq!(g.dev.calls(), before + 2, "one submit and one wait");
    assert_eq!(g.waits, 1, "the wait is made without the lock");
    assert_eq!(held(&mut g), cmdbuf::RECLAIM_AT, "the oldest retired");
    // Each later flush waits once more, always on the oldest held.
    for _ in 0..2 * cmdbuf::RECLAIM_AT {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
        assert!(held(&mut g) <= cmdbuf::RECLAIM_AT, "the throttle bounds what is held");
    }
    assert_eq!(g.waits, 1 + 2 * cmdbuf::RECLAIM_AT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

// Task 2 review M2: a call that is about to wait for its own, later
// submission drops the throttle its flush armed, since that wait retires
// the throttled submission too. glFinish and glReadPixels past the limit
// each make one wait, not two.
#[test]
fn waiting_calls_past_the_limit_wait_once() {
    for reads in [false, true] {
        let (mut g, _) = Gl::current_pbuffer(4, 4);
        for _ in 0..cmdbuf::RECLAIM_AT {
            clear(&mut g, GL_COLOR_BUFFER_BIT);
            flush(&mut g);
        }
        assert_eq!(held(&mut g), cmdbuf::RECLAIM_AT);
        let before = g.dev.calls();
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        if reads {
            let mut pixels = vec![0u8; 4];
            read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
        } else {
            finish(&mut g);
        }
        let last = with_context(&mut g, |c, _| c.cmds.last_seqno()).unwrap().expect("submitted");
        assert_eq!(seqnos_since(&g, before), 1);
        assert_eq!(context_waits_since(&g, before), [(last, -1)], "reads {reads}: one wait, on the call's own submission");
        assert_eq!(g.waits, 1, "reads {reads}");
        assert_eq!(held(&mut g), 0, "reads {reads}: the wait retired everything");
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
}

// Every surface kind is throttled: a pbuffer's `eglSwapBuffers` has no
// effect beyond its implicit flush (§3.10.1), so a program that only swaps
// would otherwise queue without bound.
#[test]
fn pbuffer_swaps_past_the_limit_wait_on_the_oldest() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let s = g.drv.get_current_surface(egl::EGL_DRAW);
    let start = g.dev.calls();
    for _ in 0..cmdbuf::RECLAIM_AT + 3 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        assert_eq!(call(&mut g, |drv, dev| drv.swap_buffers(dev, DISPLAY, s)), 1);
        assert!(held(&mut g) <= cmdbuf::RECLAIM_AT);
    }
    let waits = context_waits_since(&g, start);
    assert_eq!(waits.len(), 3, "{waits:?}");
    assert!(waits.iter().all(|&(_, timeout)| timeout == -1), "{waits:?}");
    assert_eq!(g.waits, 3);
}

/// The streams the calling thread's current context holds, lost or not.
fn held_even_if_lost(g: &mut Gl) -> usize {
    let (_, r) = egl::current().expect("current");
    g.drv.context_mut(r).unwrap().cmds.in_flight()
}

const ETIME: i32 = -62;

#[test]
fn a_failed_wait_keeps_held_streams() {
    // A wait that fails proves nothing retired, so nothing is released.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    for _ in 0..3 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    let before = held_even_if_lost(&mut g);
    assert!(before >= 3);
    diags();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, EIO);
    finish(&mut g);
    assert_eq!(diags(), ["kandelo-gl: glFinish: GPU context lost\n"]);
    assert_eq!(held_even_if_lost(&mut g), before + 1, "the finish's own stream is held too");

    // A throttle wait that answers -EIO releases nothing and reports
    // nothing; the next submit, which the kernel refuses the same way,
    // loses the context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    while held(&mut g) < cmdbuf::RECLAIM_AT {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    let held_now = held(&mut g);
    diags();
    let waits = g.dev.log().iter().filter(|c| is_context_wait(c)).count();
    g.dev.fail_next(FakeOp::Wait, EIO);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(g.dev.log().iter().filter(|c| is_context_wait(c)).count(), waits + 1, "one wait");
    assert_eq!(held_even_if_lost(&mut g), held_now + 1, "nothing released");
    assert_eq!(diags(), Vec::<String>::new());
    g.dev.fail_next(FakeOp::Submit, EIO);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(held_even_if_lost(&mut g), held_now + 1, "the refused stream is not held");
    assert_eq!(diags(), ["kandelo-gl: glFlush: GPU context lost\n"]);
    let calls = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "the context is lost");
}

/// A context current with a 4x4 pbuffer that has submitted three streams,
/// each with an upload's staging copy: (context handle, its kgpu id).
fn context_with_uploads(g: &mut Gl) -> (usize, u32) {
    let (c, s) = (g.context(), g.pbuffer(4, 4));
    assert_eq!(g.make_current(s, c), 1);
    for i in 0..3u8 {
        let texels = [i; 16];
        unsafe { tex_image_2d(g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, texels.as_ptr()) };
        clear(g, GL_COLOR_BUFFER_BIT);
        flush(g);
    }
    let kgpu = g.drv.context_mut(egl::current().unwrap().1).unwrap().kgpu_context();
    (c, kgpu)
}

fn destroys(g: &Gl, kgpu: u32) -> usize {
    g.dev.log().iter().filter(|c| matches!(c, Call::ContextDestroy { context } if *context == kgpu)).count()
}

#[test]
fn destroy_waits_for_unretired_work_before_freeing_it() {
    // Ruling S13: the GPU worker may copy a stream or upload after the
    // context's destroy, so nothing the destroy finds unretired is freed,
    // and its kgpu context is destroyed only after its work retires.
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    assert!(g.dev.unread_of(kgpu) >= 6, "three streams and three uploads");
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    // The destroy's poll finds the last submission still pending.
    g.dev.fail_next(FakeOp::Wait, ETIME);
    let from = g.dev.log().len();
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!(g.dev.log()[from..], [Call::Wait { context: kgpu, seqno: 4, timeout_ns: 0 }], "one poll, no destroy");
    assert_eq!(g.drv.retiring_for_test(), 1);
    // Another context's make-current polls it once more (pending again),
    // and its queries poll nothing.
    let c2 = g.context();
    let s2 = g.pbuffer(4, 4);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.make_current(s2, c2), 1);
    let calls = g.dev.calls();
    let _ = get_error(&mut g);
    let _ = ints(&mut g, GL_VIEWPORT);
    assert_eq!(g.dev.calls(), calls);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (0, 1));
    // Churn the allocator, so a freed stream or upload would most likely
    // be reused and overwritten; the next submit checks every unread one.
    let churn: Vec<Vec<u8>> = (0..2000).map(|i| vec![0x5A; 16 + (i % 64) * 16]).collect();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let from = g.dev.log().len();
    flush(&mut g);
    drop(churn);
    // That flush also polled the retiring context, which has now retired:
    // its memory is freed and only then its kgpu context destroyed.
    let after = &g.dev.log()[from..];
    assert!(matches!(after[0], Call::Submit { .. }));
    assert_eq!(after[1..], [Call::Wait { context: kgpu, seqno: 4, timeout_ns: 0 }, Call::ContextDestroy { context: kgpu }]);
    assert_eq!((g.dev.unread_of(kgpu), g.drv.retiring_for_test()), (0, 0));
    assert!(diags().is_empty());
}

#[test]
fn a_retiring_context_lost_to_eio_is_freed() {
    // After -EIO the kernel has retired the context's work: the GPU reads
    // none of it, so it is freed and destroyed without a diagnostic.
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!(g.drv.retiring_for_test(), 1);
    g.dev.fail_next(FakeOp::Wait, EIO);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (1, 0));
    assert!(diags().is_empty());

    // A destroy whose own poll answers -EIO destroys at once.
    let (c, kgpu) = context_with_uploads(&mut g);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    g.dev.fail_next(FakeOp::Wait, EIO);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (1, 0));
    assert!(diags().is_empty());
}

#[test]
fn terminate_polls_retiring_contexts() {
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (0, 1));
    // Still pending at the first terminate: it stays listed, unfreed.
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.drv.terminate(&mut g.dev, DISPLAY), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (0, 1));
    // Retired by the next: freed, then destroyed.
    assert_eq!(g.drv.terminate(&mut g.dev, DISPLAY), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (1, 0));
    assert_eq!(g.dev.unread_of(kgpu), 0);
    assert!(diags().is_empty());

    // A destroy whose poll shows the work retired destroys at once.
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test(), g.dev.unread_of(kgpu)), (1, 0, 0));
}

#[test]
fn a_failed_poll_at_destroy_never_frees_and_destroys_once() {
    // A wait answering an errno other than ETIME or EIO is a defect whose
    // effect on the GPU's reads is unknown: the held memory is never
    // freed, the failure is reported once, and the kgpu context is
    // destroyed once.
    const EINVAL: i32 = -22;
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    let unread = g.dev.unread_of(kgpu);
    g.dev.fail_next(FakeOp::Wait, EINVAL);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (1, 0));
    assert_eq!(diags(), ["kandelo-gl: eglDestroyContext: kgpu wait failed: EINVAL\n"]);
    // Churn the allocator: freed streams or uploads would be reused, and
    // the fake checks every unread one at the next submit and wait.
    let churn: Vec<Vec<u8>> = (0..2000).map(|i| vec![0xA5; 16 + (i % 64) * 16]).collect();
    let (c2, s2) = (g.context(), g.pbuffer(4, 4));
    assert_eq!(g.make_current(s2, c2), 1);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    finish(&mut g);
    drop(churn);
    assert_eq!(g.dev.unread_of(kgpu), unread, "the GPU may still read all of it");
    assert_eq!(destroys(&g, kgpu), 1);
    assert!(diags().is_empty());
}

#[test]
fn a_failed_retiring_poll_never_frees_and_destroys_once() {
    const EINVAL: i32 = -22;
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    let unread = g.dev.unread_of(kgpu);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (0, 1));
    // The next poll, from another context's flush, fails: reported once,
    // naming the call that polled, and destroyed once, unfreed.
    let (c2, s2) = (g.context(), g.pbuffer(4, 4));
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.make_current(s2, c2), 1);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, EINVAL);
    flush(&mut g);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (1, 0));
    assert_eq!(diags(), ["kandelo-gl: glFlush: kgpu wait failed: EINVAL\n"]);
    let churn: Vec<Vec<u8>> = (0..2000).map(|i| vec![0xA5; 16 + (i % 64) * 16]).collect();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    finish(&mut g);
    assert_eq!(g.drv.terminate(&mut g.dev, DISPLAY), 1);
    drop(churn);
    assert_eq!(g.dev.unread_of(kgpu), unread, "the GPU may still read all of it");
    assert_eq!(destroys(&g, kgpu), 1);
    assert!(diags().is_empty());
}

#[test]
fn a_retiring_context_keeps_only_its_submitted_work() {
    // Destroyed while current, with records queued: releasing it reaps it
    // before any flush, so its queue is never submitted. The retiring
    // entry holds only what the GPU may still read.
    let mut g = Gl::init();
    let (c, kgpu) = context_with_uploads(&mut g);
    let texels = [9u8; 16];
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, texels.as_ptr()) };
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
    // Pending at the reap's poll and at the make-current's.
    g.dev.fail_next(FakeOp::Wait, ETIME);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (0, 1));
    assert_eq!(g.drv.retiring_extra_for_test(), 0);
    assert_eq!(g.drv.terminate(&mut g.dev, DISPLAY), 1);
    assert_eq!((destroys(&g, kgpu), g.drv.retiring_for_test()), (1, 0));
    assert!(diags().is_empty());
}

#[test]
fn held_staging_bytes_also_trigger_the_throttle() {
    // Two 2048x2048 RGBA uploads hold 32 MiB of staging, past
    // RECLAIM_BYTES, with far fewer than RECLAIM_AT streams: the next
    // flush waits once, for as many of the oldest as bring it back to
    // the limit.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let texels = vec![7u8; 2048 * 2048 * 4];
    for _ in 0..2 {
        unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2048, 2048, 0, GL_RGBA, GL_UNSIGNED_BYTE, texels.as_ptr()) };
        flush(&mut g);
    }
    let cmds = |g: &mut Gl| {
        let r = egl::current().unwrap().1;
        let c = g.drv.context_mut(r).unwrap();
        (c.cmds.in_flight(), c.cmds.held_bytes())
    };
    assert_eq!(cmds(&mut g), (2, 2 * texels.len()), "two streams, each with an upload");
    let polls = g.dev.log().iter().filter(|c| is_context_wait(c)).count();
    assert_eq!(polls, 0);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    let waits: Vec<&Call> = g.dev.log().iter().filter(|c| is_context_wait(c)).collect();
    assert!(matches!(waits[..], [Call::Wait { timeout_ns: -1, .. }]), "{waits:?}");
    // The oldest is released; 16 MiB held is not past the threshold.
    assert_eq!(cmds(&mut g), (2, texels.len()), "the oldest upload retired");
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn a_failed_staging_allocation_reclaims_once_then_is_out_of_memory() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    for _ in 0..3 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    let texels = [1u8; 16];
    let upload = |g: &mut Gl| unsafe {
        tex_image_2d(g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, texels.as_ptr())
    };
    // One failure: the held submissions are polled (and here retire), and
    // the second allocation succeeds.
    let from = g.dev.log().len();
    format::fail_staging(1);
    upload(&mut g);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(held(&mut g), 0);
    assert!(g.dev.log()[from..].iter().all(|c| matches!(c, Call::Wait { timeout_ns: 0, .. })));
    assert!(!g.dev.log()[from..].is_empty());
    // Two: GL_OUT_OF_MEMORY, and the image is not specified.
    format::fail_staging(2);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA as GLint, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, texels.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 1)).unwrap(), None);
}

#[test]
fn stream_auto_flushes_before_1mib() {
    // Records of 96 bytes (inline uniform uploads) reach KGPU_MAX_STREAM
    // before MAX_RECORDS records: the stream is submitted only when full.
    let mut cmds = CommandBuffer::new(7);
    let mut dev = FakeDevice::new();
    const UPLOADS: usize = 12_000;
    let upload = Command::UniformData(kgpu_stream::UniformData {
        program: 1, location: 0, count: 1, type_: kgpu_stream::uni::FLOAT, src: kgpu_stream::uni::INLINE,
        data: [0; 16], src_offset: 0,
    });
    for _ in 0..UPLOADS {
        cmds.record(&mut dev, upload).unwrap();
    }
    cmds.flush(&mut dev).unwrap();
    let streams: Vec<&Vec<Command>> = dev
        .log()
        .iter()
        .filter_map(|c| match c {
            Call::Submit { commands, .. } => Some(commands),
            _ => None,
        })
        .collect();
    assert_eq!(streams.len(), 2);
    let record = RECORD_HEADER_SIZE + kgpu_stream::UNIFORM_DATA_PAYLOAD_SIZE as usize;
    let first = STREAM_HEADER_SIZE + streams[0].len() * record;
    assert!(first <= KGPU_MAX_STREAM as usize, "{first}");
    assert!(first + record > KGPU_MAX_STREAM as usize, "it flushed only when full: {first}");
    assert_eq!(streams[0].len() + streams[1].len(), UPLOADS, "no record lost at the boundary");
}

#[test]
fn clears_auto_flush_at_max_records() {
    // Twelve-byte records reach MAX_RECORDS first (stream version 20).
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    const CLEARS: usize = 100_000;
    for _ in 0..CLEARS {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
    }
    flush(&mut g);
    let submits = g.submits();
    assert!(submits.iter().all(|(c, _)| c.len() <= kgpu_stream::MAX_RECORDS as usize));
    assert_eq!(submits[0].0.len(), kgpu_stream::MAX_RECORDS as usize, "it flushed only when full");
    let size = |commands: &[Command]| {
        STREAM_HEADER_SIZE
            + commands
                .iter()
                .map(|c| {
                    RECORD_HEADER_SIZE
                        + match c {
                            Command::SurfaceCreate { .. } => 16,
                            Command::SetState(_) => 40,
                            Command::Viewport { .. } | Command::ClearColor { .. } => 16,
                            Command::ReadPixels { .. } => 24,
                            _ => 4,
                        }
                })
                .sum::<usize>()
    };
    assert!(submits.iter().all(|(c, _)| size(c) <= KGPU_MAX_STREAM as usize));
    let clears = submits.iter().flat_map(|(c, _)| c).filter(|c| matches!(c, Command::Clear { .. })).count();
    assert_eq!(clears, CLEARS, "no record lost at the boundary");
    assert!(!g.dev.log().iter().any(is_context_wait));
}

#[test]
fn a_failed_auto_flush_loses_the_context() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    diags();
    g.dev.fail_next(FakeOp::Submit, EIO);
    let mut n = 0;
    while g.submits().is_empty() {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        n += 1;
    }
    let calls = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    finish(&mut g);
    assert_eq!(g.dev.calls(), calls);
    assert!(n > kgpu_stream::MAX_RECORDS as usize - 16, "{n}");
    assert_eq!(diags(), ["kandelo-gl: glClear: GPU context lost\n"]);
}

#[test]
fn gl_functions_are_in_get_proc_address() {
    let clear = egl::get_proc_address(b"glClear").unwrap();
    assert_eq!(clear as usize, glClear as *const () as usize);
    let draw = egl::get_proc_address(b"glDrawArrays").unwrap();
    assert_eq!(draw as usize, glDrawArrays as *const () as usize);
    // ES 3.0's functions resolve too (their stubs, until implemented).
    assert!(egl::get_proc_address(b"glDrawArraysInstanced").is_some());
    // Not GLES core: an extension's suffixed name, and no function at all.
    for name in ["glGenVertexArraysOES", "glclear", "gl"] {
        assert!(egl::get_proc_address(name.as_bytes()).is_none(), "{name}");
    }
}

/// The GLES 2.0 header's prototypes: name, parameter declarations (with
/// their names) and return type.
fn gl2_header_prototypes() -> Vec<(String, Vec<String>, String)> {
    header_prototypes(include_str!("../../../../libc/musl-overlay/include/GLES2/gl2.h"))
}

/// The GLES 3.0 header's prototypes, ES 2.0's included, in header order.
fn gl3_header_prototypes() -> Vec<(String, Vec<String>, String)> {
    header_prototypes(include_str!("../../../../libc/musl-overlay/include/GLES3/gl3.h"))
}

fn header_prototypes(header: &str) -> Vec<(String, Vec<String>, String)> {
    header
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("GL_APICALL ")?;
            let (ret, rest) = rest.split_once("GL_APIENTRY ")?;
            let (name, params) = rest.split_once(" (")?;
            let params = params.strip_suffix(");").expect("one prototype per line");
            let params =
                if params == "void" { Vec::new() } else { params.split(',').map(|p| p.trim().to_string()).collect() };
            Some((name.to_string(), params, ret.trim().to_string()))
        })
        .collect()
}

/// A C or Rust type as (base type, the constness of each pointee from the
/// innermost out), so `const GLchar *const *` and `*const *const GLchar`
/// compare equal. A C parameter's own top-level `const` is not part of
/// its type.
fn canonical_c(declaration: &str) -> (String, Vec<bool>) {
    // Drop the parameter name, the trailing identifier.
    let ty = declaration.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let (mut base, mut quals) = (String::new(), vec![false]);
    let mut token = String::new();
    for c in ty.chars().chain([' ']) {
        if c.is_ascii_alphanumeric() || c == '_' {
            token.push(c);
            continue;
        }
        match token.as_str() {
            "" => {}
            "const" => *quals.last_mut().unwrap() = true,
            t => base = t.to_string(),
        }
        token.clear();
        if c == '*' {
            quals.push(false);
        }
    }
    quals.pop();
    (base, quals)
}

fn canonical_rust(ty: &str) -> (String, Vec<bool>) {
    let mut rest = ty.trim();
    let mut quals = Vec::new();
    loop {
        if let Some(r) = rest.strip_prefix("*const") {
            quals.push(true);
            rest = r.trim_start();
        } else if let Some(r) = rest.strip_prefix("*mut") {
            quals.push(false);
            rest = r.trim_start();
        } else {
            break;
        }
    }
    quals.reverse();
    let base = if rest == "c_void" { "void" } else { rest };
    (base.to_string(), quals)
}

#[test]
fn every_gl3_header_function_is_exported() {
    let es2: Vec<String> = gl2_header_prototypes().into_iter().map(|(name, _, _)| name).collect();
    assert_eq!(es2.len(), 142, "GLES 2.0 has 142 functions");
    let header: Vec<String> = gl3_header_prototypes().into_iter().map(|(name, _, _)| name).collect();
    assert_eq!(header.len(), 246, "GLES 3.0 has 142 + 104 functions");
    for name in &es2 {
        assert!(header.contains(name), "gl3.h lacks GLES 2.0's {name}");
    }
    // GL_EXT_robustness's entry points are extension functions, not
    // gl2.h's (ruling G6).
    // GL_OES_EGL_image's (slice 5 Task 7) too.
    // GL_KHR_robustness's four (slice 7 Task 1) too.
    let robustness = ["glGetGraphicsResetStatusEXT", "glReadnPixelsEXT", "glGetnUniformfvEXT", "glGetnUniformivEXT",
        "glEGLImageTargetTexture2DOES", "glEGLImageTargetRenderbufferStorageOES", "glGetGraphicsResetStatusKHR",
        "glReadnPixelsKHR", "glGetnUniformfvKHR", "glGetnUniformivKHR"];
    let implemented: Vec<&str> =
        egl::exported_names().iter().copied().filter(|n| n.starts_with("gl") && !robustness.contains(n)).collect();
    let stubbed: Vec<&str> = stubs::STUB_NAMES.iter().chain(stubs::ES3_STUB_NAMES).copied().collect();
    // A name is implemented or a stub, never both (that would not link).
    for name in &stubbed {
        assert!(!implemented.contains(name), "{name} is both implemented and a stub");
    }
    // Each list holds its own version's functions.
    for name in stubs::STUB_NAMES {
        assert!(es2.iter().any(|n| n == name), "{name} is not GLES 2.0");
    }
    for name in stubs::ES3_STUB_NAMES {
        assert!(!es2.iter().any(|n| n == name), "{name} is GLES 2.0");
    }
    let mut exported: Vec<&str> = implemented.iter().chain(&stubbed).copied().collect();
    exported.sort_unstable();
    let mut expected: Vec<&str> = header.iter().map(String::as_str).collect();
    expected.sort_unstable();
    assert_eq!(exported, expected);
    // eglGetProcAddress resolves each one, to a distinct function.
    let mut addresses: Vec<usize> = expected
        .iter()
        .map(|name| egl::get_proc_address(name.as_bytes()).unwrap_or_else(|| panic!("{name}")) as usize)
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    assert_eq!(addresses.len(), 246);
}

#[test]
fn es3_stub_signatures_match_the_gles3_header() {
    let header = gl3_header_prototypes();
    assert_eq!(stubs::ES3_STUB_SIGNATURES.len(), stubs::ES3_STUB_NAMES.len());
    for &(name, params, ret) in stubs::ES3_STUB_SIGNATURES {
        let (_, c_params, c_ret) = header.iter().find(|(n, _, _)| n == name).unwrap_or_else(|| panic!("{name}"));
        let c: Vec<_> = c_params.iter().map(|p| canonical_c(p)).collect();
        let rust: Vec<_> = params.iter().map(|p| canonical_rust(p)).collect();
        assert_eq!(rust, c, "{name} parameters");
        // A return type has no name; give it one for the parser.
        let ret = if ret.is_empty() { "void" } else { ret };
        assert_eq!(canonical_rust(ret), canonical_c(&format!("{c_ret} r")), "{name} return type");
    }
}

#[test]
fn es3_function_on_an_es2_context_is_invalid_operation() {
    // ES 2.0 does not define the call: the program sees an error, not an
    // abort, and nothing reaches the GPU.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    stubs::unmodeled_es3(&mut g, "glBindVertexArray");
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
    assert_eq!(g.dev.calls(), calls);
}

#[test]
fn unmodeled_es3_function_aborts_on_an_es3_context_after_unlock() {
    let (g, _) = Gl::current_es3(4, 4);
    let shared = Mutex::new(g);
    let call = || stubs::unmodeled_es3(&mut &shared, "glBindVertexArray");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
    assert!(r.is_err(), "an unmodeled function must not return");
    assert!(!shared.is_poisoned(), "not_implemented ran under the driver lock");
    assert_eq!(diags(), ["kandelo-gl: glBindVertexArray not implemented\n"]);
}

#[test]
fn stub_signatures_match_the_gles2_header() {
    let header = gl2_header_prototypes();
    assert_eq!(stubs::STUB_SIGNATURES.len(), stubs::STUB_NAMES.len());
    for &(name, params, ret) in stubs::STUB_SIGNATURES {
        let (_, c_params, c_ret) = header.iter().find(|(n, _, _)| n == name).unwrap_or_else(|| panic!("{name}"));
        let c: Vec<_> = c_params.iter().map(|p| canonical_c(p)).collect();
        let rust: Vec<_> = params.iter().map(|p| canonical_rust(p)).collect();
        assert_eq!(rust, c, "{name} parameters");
        let ret = if ret.is_empty() { "void" } else { ret };
        assert_eq!(ret, c_ret, "{name} return type");
    }
    // The canonical forms themselves.
    assert_eq!(canonical_c("const GLchar *const*string"), canonical_rust("*const *const GLchar"));
    assert_eq!(canonical_c("void **pointer"), canonical_rust("*mut *mut c_void"));
    assert_ne!(canonical_c("const void *data"), canonical_rust("*mut c_void"));
    assert_eq!(canonical_c("GLuint program"), ("GLuint".to_string(), vec![]));
}

#[test]
fn unmodeled_gl_function_aborts_after_unlock() {
    // The shared driver's Mutex stands for the driver lock: aborting while
    // holding it would poison it.
    let (g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    let shared = Mutex::new(g);
    let call = || stubs::unmodeled(&mut &shared, "glDrawArrays");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
    assert!(r.is_err(), "an unmodeled function must not return");
    assert!(!shared.is_poisoned(), "not_implemented ran under the driver lock");
    assert_eq!(diags(), ["kandelo-gl: glDrawArrays not implemented\n"]);
    assert_eq!(shared.lock().unwrap().dev.calls(), calls);
}

#[test]
fn unmodeled_gl_function_without_a_context_does_nothing() {
    // As every GL call without a current (or with a lost) context.
    let mut g = Gl::init();
    let calls = g.dev.calls();
    stubs::unmodeled(&mut g, "glDrawArrays");
    assert_eq!(g.dev.calls(), calls);
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    g.dev.fail_next(FakeOp::Submit, EIO);
    flush(&mut g);
    let _ = diags();
    stubs::unmodeled(&mut g, "glDrawArrays");
    // The exported stub on a thread with no current context returns zero.
    std::thread::spawn(|| {
        assert_eq!(glCreateProgram(), 0);
        assert_eq!(glIsTexture(1), GL_FALSE);
        glDrawArrays(0, 0, 3);
    })
    .join()
    .unwrap();
    assert!(diags().is_empty());
}

#[test]
fn tokens_match_the_gles2_header() {
    // The core header, then gl2ext.h for the extensions' tokens.
    let header = concat!(
        include_str!("../../../../libc/musl-overlay/include/GLES2/gl2.h"),
        include_str!("../../../../libc/musl-overlay/include/GLES2/gl2ext.h"),
    );
    let defined = |name: &str| -> Option<u32> {
        header.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            if words.next() == Some("#define") && words.next() == Some(name) {
                let v = words.next()?;
                Some(match v.strip_prefix("0x") {
                    Some(hex) => u32::from_str_radix(hex, 16).unwrap(),
                    None => v.parse().unwrap(),
                })
            } else {
                None
            }
        })
    };
    for &(name, value) in HEADER_TOKENS {
        assert_eq!(defined(name), Some(value), "{name}");
    }
    assert_eq!(defined("GL_TRUE"), Some(u32::from(GL_TRUE)));
    assert_eq!(defined("GL_FALSE"), Some(u32::from(GL_FALSE)));
}

#[test]
fn fork_child_forgets_state_without_destroys_or_frees() {
    let lock = egl::thread::DriverLock::new(Gl::init().drv);
    let mut dev = FakeDevice::new();
    let (c, s);
    {
        let mut drv = lock.lock();
        let config = {
            let (mut configs, mut n) = ([0usize; 1], 0);
            drv.choose_config(DISPLAY, &PBUFFER_ES2, Some(&mut configs), Some(&mut n));
            configs[0]
        };
        // A destroyed context whose work has not retired: the child
        // inherits a non-empty retiring list and must neither free nor
        // destroy it.
        let pbuffer = [egl::EGL_WIDTH, 4, egl::EGL_HEIGHT, 4, egl::EGL_NONE];
        let dying = drv.create_context(&mut dev, DISPLAY, config, NO_HANDLE, &ES2);
        let ds = drv.create_pbuffer_surface(DISPLAY, config, &pbuffer);
        assert_eq!(drv.make_current(&mut dev, DISPLAY, ds, ds, dying), 1);
        let _ = drv.context_mut(egl::current().unwrap().1).unwrap().flush(&mut dev, "test");
        assert_eq!(drv.make_current(&mut dev, DISPLAY, NO_HANDLE, NO_HANDLE, NO_HANDLE), 1);
        dev.fail_next(FakeOp::Wait, ETIME);
        assert_eq!(drv.destroy_context(&mut dev, DISPLAY, dying), 1);
        assert_eq!(drv.retiring_for_test(), 1);
        c = drv.create_context(&mut dev, DISPLAY, config, NO_HANDLE, &ES2);
        s = drv.create_pbuffer_surface(DISPLAY, config, &pbuffer);
        dev.fail_next(FakeOp::Wait, ETIME);
        assert_eq!(drv.make_current(&mut dev, DISPLAY, s, s, c), 1);
        assert_eq!(drv.retiring_for_test(), 1, "the make-current's poll found it pending");
    }
    assert!(egl::current().is_some());
    let calls = dev.calls();
    let drops = egl::driver_drops_for_test();
    // Another parent thread held the lock at the fork.
    core::mem::forget(lock.lock());
    egl::fork_child_reset_for_test(&lock);
    // The lock is free and the state forgotten, never dropped (freeing in a
    // fork child can deadlock on the allocator), with no kgpu call: the
    // parent's contexts are not the child's.
    assert_eq!(egl::driver_drops_for_test(), drops);
    let mut drv = lock.lock();
    assert_eq!(egl::current(), None);
    assert_eq!(drv.get_current_context(), NO_HANDLE);
    let mut v = 0;
    assert_eq!(drv.query_surface(DISPLAY, s, egl::EGL_WIDTH, Some(&mut v)), 0);
    assert_eq!(egl::thread::get_error(), egl::EGL_NOT_INITIALIZED);
    assert_eq!(dev.calls(), calls);
    // The child may initialize anew; old handles name nothing.
    assert_eq!(drv.initialize(&mut dev, DISPLAY, None, None), 1);
    assert_eq!(drv.make_current(&mut dev, DISPLAY, s, s, c), 0);
    assert_eq!(egl::thread::get_error(), egl::EGL_BAD_CONTEXT);
    // Neither the destroyed context (1) nor the current one (2); the
    // child's eglInitialize probe creates and destroys its own.
    assert!(!dev.log().iter().any(|call| matches!(call, Call::ContextDestroy { context: 1 | 2 })));
    assert_eq!(drv.retiring_for_test(), 0, "the child starts with no retiring list");
    assert_eq!(dev.unread_of(1), 1, "the parent's in-flight stream is not the child's to free");
    drop(drv);
    // And a child whose lock was free forgets its state the same way.
    let drops = egl::driver_drops_for_test();
    egl::fork_child_reset_for_test(&lock);
    assert_eq!(egl::driver_drops_for_test(), drops);
    assert!(!lock.lock().initialized_for_test());
}

#[test]
fn gl_calls_in_a_fork_child_are_noops() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    clear(&mut g, 0x1);
    let lock = egl::thread::DriverLock::new(Driver::new());
    let drops = egl::driver_drops_for_test();
    egl::fork_child_reset_for_test(&lock);
    assert_eq!(egl::driver_drops_for_test(), drops);
    // The child thread's record is gone: no current context.
    let calls = g.dev.calls();
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    finish(&mut g);
    assert_eq!(g.dev.calls(), calls);
}

// ---------------------------------------------------------------------
// The whole context state (GLES 2.0.25 tables 6.2-6.24).

/// Runs `f` on the current context's GL state.
fn gl<R>(g: &mut impl Gpu, f: impl FnOnce(&mut State) -> R) -> R {
    state(g, f).expect("a current context")
}

/// A pname's expected initial value, in the type its table gives it.
#[derive(Clone, Copy, Debug)]
enum Initial {
    I(&'static [i32]),
    F(&'static [f32]),
    B(&'static [bool]),
}
use Initial::{B, F, I};

const MAXU: i32 = i32::MAX;

/// Every pname tables 6.2-6.24 query with GetBooleanv, GetIntegerv or
/// GetFloatv (and the IsEnabled capabilities, which §6.2 says those
/// commands return too), with its initial value for a context first made
/// current with a 16x8 pbuffer of config 1 (RGBA8888, no depth or
/// stencil). A Z+ mask of all ones reads back as `i32::MAX` from
/// GetIntegerv (§6.1.2: the nearest representable value).
const TABLE: &[(&str, GLenum, Initial)] = &[
    // 6.2 Vertex array data.
    ("ARRAY_BUFFER_BINDING", GL_ARRAY_BUFFER_BINDING, I(&[0])),
    ("ELEMENT_ARRAY_BUFFER_BINDING", GL_ELEMENT_ARRAY_BUFFER_BINDING, I(&[0])),
    // 6.4 Transformation.
    ("VIEWPORT", GL_VIEWPORT, I(&[0, 0, 16, 8])),
    ("DEPTH_RANGE", GL_DEPTH_RANGE, F(&[0.0, 1.0])),
    // 6.5 Rasterization.
    ("LINE_WIDTH", GL_LINE_WIDTH, F(&[1.0])),
    ("CULL_FACE", GL_CULL_FACE, B(&[false])),
    ("CULL_FACE_MODE", GL_CULL_FACE_MODE, I(&[GL_BACK as i32])),
    ("FRONT_FACE", GL_FRONT_FACE, I(&[GL_CCW as i32])),
    ("POLYGON_OFFSET_FACTOR", GL_POLYGON_OFFSET_FACTOR, F(&[0.0])),
    ("POLYGON_OFFSET_UNITS", GL_POLYGON_OFFSET_UNITS, F(&[0.0])),
    ("POLYGON_OFFSET_FILL", GL_POLYGON_OFFSET_FILL, B(&[false])),
    // 6.6 Multisampling.
    ("SAMPLE_ALPHA_TO_COVERAGE", GL_SAMPLE_ALPHA_TO_COVERAGE, B(&[false])),
    ("SAMPLE_COVERAGE", GL_SAMPLE_COVERAGE, B(&[false])),
    ("SAMPLE_COVERAGE_VALUE", GL_SAMPLE_COVERAGE_VALUE, F(&[1.0])),
    ("SAMPLE_COVERAGE_INVERT", GL_SAMPLE_COVERAGE_INVERT, B(&[false])),
    // 6.7, 6.9 Textures.
    ("TEXTURE_BINDING_2D", GL_TEXTURE_BINDING_2D, I(&[0])),
    ("TEXTURE_BINDING_CUBE_MAP", GL_TEXTURE_BINDING_CUBE_MAP, I(&[0])),
    ("ACTIVE_TEXTURE", GL_ACTIVE_TEXTURE, I(&[GL_TEXTURE0 as i32])),
    // 6.10 Pixel operations.
    ("SCISSOR_TEST", GL_SCISSOR_TEST, B(&[false])),
    ("SCISSOR_BOX", GL_SCISSOR_BOX, I(&[0, 0, 16, 8])),
    ("STENCIL_TEST", GL_STENCIL_TEST, B(&[false])),
    ("STENCIL_FUNC", GL_STENCIL_FUNC, I(&[GL_ALWAYS as i32])),
    ("STENCIL_VALUE_MASK", GL_STENCIL_VALUE_MASK, I(&[MAXU])),
    ("STENCIL_REF", GL_STENCIL_REF, I(&[0])),
    ("STENCIL_FAIL", GL_STENCIL_FAIL, I(&[GL_KEEP as i32])),
    ("STENCIL_PASS_DEPTH_FAIL", GL_STENCIL_PASS_DEPTH_FAIL, I(&[GL_KEEP as i32])),
    ("STENCIL_PASS_DEPTH_PASS", GL_STENCIL_PASS_DEPTH_PASS, I(&[GL_KEEP as i32])),
    ("STENCIL_BACK_FUNC", GL_STENCIL_BACK_FUNC, I(&[GL_ALWAYS as i32])),
    ("STENCIL_BACK_VALUE_MASK", GL_STENCIL_BACK_VALUE_MASK, I(&[MAXU])),
    ("STENCIL_BACK_REF", GL_STENCIL_BACK_REF, I(&[0])),
    ("STENCIL_BACK_FAIL", GL_STENCIL_BACK_FAIL, I(&[GL_KEEP as i32])),
    ("STENCIL_BACK_PASS_DEPTH_FAIL", GL_STENCIL_BACK_PASS_DEPTH_FAIL, I(&[GL_KEEP as i32])),
    ("STENCIL_BACK_PASS_DEPTH_PASS", GL_STENCIL_BACK_PASS_DEPTH_PASS, I(&[GL_KEEP as i32])),
    ("DEPTH_TEST", GL_DEPTH_TEST, B(&[false])),
    ("DEPTH_FUNC", GL_DEPTH_FUNC, I(&[GL_LESS as i32])),
    // 6.11 Pixel operations (cont.).
    ("BLEND", GL_BLEND, B(&[false])),
    ("BLEND_SRC_RGB", GL_BLEND_SRC_RGB, I(&[GL_ONE as i32])),
    ("BLEND_SRC_ALPHA", GL_BLEND_SRC_ALPHA, I(&[GL_ONE as i32])),
    ("BLEND_DST_RGB", GL_BLEND_DST_RGB, I(&[GL_ZERO as i32])),
    ("BLEND_DST_ALPHA", GL_BLEND_DST_ALPHA, I(&[GL_ZERO as i32])),
    ("BLEND_EQUATION_RGB", GL_BLEND_EQUATION_RGB, I(&[GL_FUNC_ADD as i32])),
    ("BLEND_EQUATION_ALPHA", GL_BLEND_EQUATION_ALPHA, I(&[GL_FUNC_ADD as i32])),
    ("BLEND_COLOR", GL_BLEND_COLOR, F(&[0.0; 4])),
    ("DITHER", GL_DITHER, B(&[true])),
    // 6.12 Framebuffer control.
    ("COLOR_WRITEMASK", GL_COLOR_WRITEMASK, B(&[true; 4])),
    ("DEPTH_WRITEMASK", GL_DEPTH_WRITEMASK, B(&[true])),
    ("STENCIL_WRITEMASK", GL_STENCIL_WRITEMASK, I(&[MAXU])),
    ("STENCIL_BACK_WRITEMASK", GL_STENCIL_BACK_WRITEMASK, I(&[MAXU])),
    ("COLOR_CLEAR_VALUE", GL_COLOR_CLEAR_VALUE, F(&[0.0; 4])),
    ("DEPTH_CLEAR_VALUE", GL_DEPTH_CLEAR_VALUE, F(&[1.0])),
    ("STENCIL_CLEAR_VALUE", GL_STENCIL_CLEAR_VALUE, I(&[0])),
    // 6.13 Pixels.
    ("UNPACK_ALIGNMENT", GL_UNPACK_ALIGNMENT, I(&[4])),
    ("PACK_ALIGNMENT", GL_PACK_ALIGNMENT, I(&[4])),
    // 6.15 Program object state.
    ("CURRENT_PROGRAM", GL_CURRENT_PROGRAM, I(&[0])),
    // 6.17 Hints.
    ("GENERATE_MIPMAP_HINT", GL_GENERATE_MIPMAP_HINT, I(&[GL_DONT_CARE as i32])),
    // GL_OES_standard_derivatives (slice 4b F4).
    ("FRAGMENT_SHADER_DERIVATIVE_HINT_OES", GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES, I(&[GL_DONT_CARE as i32])),
    // 6.18-6.20 Implementation-dependent values.
    ("SUBPIXEL_BITS", GL_SUBPIXEL_BITS, I(&[4])),
    ("MAX_TEXTURE_SIZE", GL_MAX_TEXTURE_SIZE, I(&[4096])),
    ("MAX_CUBE_MAP_TEXTURE_SIZE", GL_MAX_CUBE_MAP_TEXTURE_SIZE, I(&[4096])),
    ("MAX_VIEWPORT_DIMS", GL_MAX_VIEWPORT_DIMS, I(&[4096, 4096])),
    ("ALIASED_POINT_SIZE_RANGE", GL_ALIASED_POINT_SIZE_RANGE, F(&[1.0, 64.0])),
    ("ALIASED_LINE_WIDTH_RANGE", GL_ALIASED_LINE_WIDTH_RANGE, F(&[1.0, 1.0])),
    ("SAMPLE_BUFFERS", GL_SAMPLE_BUFFERS, I(&[0])),
    ("SAMPLES", GL_SAMPLES, I(&[0])),
    ("COMPRESSED_TEXTURE_FORMATS", GL_COMPRESSED_TEXTURE_FORMATS, I(&[])),
    ("NUM_COMPRESSED_TEXTURE_FORMATS", GL_NUM_COMPRESSED_TEXTURE_FORMATS, I(&[0])),
    ("SHADER_BINARY_FORMATS", GL_SHADER_BINARY_FORMATS, I(&[])),
    ("NUM_SHADER_BINARY_FORMATS", GL_NUM_SHADER_BINARY_FORMATS, I(&[0])),
    ("SHADER_COMPILER", GL_SHADER_COMPILER, B(&[true])),
    ("MAX_VERTEX_ATTRIBS", GL_MAX_VERTEX_ATTRIBS, I(&[16])),
    ("MAX_VERTEX_UNIFORM_VECTORS", GL_MAX_VERTEX_UNIFORM_VECTORS, I(&[254])),
    ("MAX_VARYING_VECTORS", GL_MAX_VARYING_VECTORS, I(&[15])),
    ("MAX_COMBINED_TEXTURE_IMAGE_UNITS", GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS, I(&[32])),
    ("MAX_VERTEX_TEXTURE_IMAGE_UNITS", GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS, I(&[16])),
    ("MAX_TEXTURE_IMAGE_UNITS", GL_MAX_TEXTURE_IMAGE_UNITS, I(&[16])),
    ("MAX_FRAGMENT_UNIFORM_VECTORS", GL_MAX_FRAGMENT_UNIFORM_VECTORS, I(&[222])),
    ("MAX_RENDERBUFFER_SIZE", GL_MAX_RENDERBUFFER_SIZE, I(&[4096])),
    // 6.21 Implementation-dependent pixel depths.
    ("RED_BITS", GL_RED_BITS, I(&[8])),
    ("GREEN_BITS", GL_GREEN_BITS, I(&[8])),
    ("BLUE_BITS", GL_BLUE_BITS, I(&[8])),
    ("ALPHA_BITS", GL_ALPHA_BITS, I(&[8])),
    ("DEPTH_BITS", GL_DEPTH_BITS, I(&[0])),
    ("STENCIL_BITS", GL_STENCIL_BITS, I(&[0])),
    ("IMPLEMENTATION_COLOR_READ_TYPE", GL_IMPLEMENTATION_COLOR_READ_TYPE, I(&[GL_UNSIGNED_BYTE as i32])),
    ("IMPLEMENTATION_COLOR_READ_FORMAT", GL_IMPLEMENTATION_COLOR_READ_FORMAT, I(&[GL_RGBA as i32])),
    // 6.23, 6.24 Renderbuffer and framebuffer bindings.
    ("RENDERBUFFER_BINDING", GL_RENDERBUFFER_BINDING, I(&[0])),
    ("FRAMEBUFFER_BINDING", GL_FRAMEBUFFER_BINDING, I(&[0])),
];

#[test]
fn every_state_table_pname_is_queryable() {
    // The table, the model's list and gl2.h agree.
    let mut table: Vec<GLenum> = TABLE.iter().map(|&(_, p, _)| p).collect();
    let mut model = state::PNAMES.to_vec();
    table.sort_unstable();
    model.sort_unstable();
    assert_eq!(table, model, "every table pname is modeled, and only those");
    for &(name, pname, _) in TABLE {
        assert_eq!(HEADER_TOKENS.iter().find(|&&(n, _)| n == format!("GL_{name}")).map(|&(_, v)| v), Some(pname), "{name}");
    }
    // Each answers all three Gets, with the same number of values, and no
    // error.
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    for &(name, pname, initial) in TABLE {
        let n = match initial {
            I(v) => v.len(),
            F(v) => v.len(),
            B(v) => v.len(),
        };
        assert_eq!(ints(&mut g, pname).len(), n, "{name}");
        assert_eq!(floats(&mut g, pname).len(), n, "{name}");
        assert_eq!(booleans(&mut g, pname).len(), n, "{name}");
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{name}");
    }
    // Anything else is not a pname: GL_INVALID_ENUM, nothing written.
    for bad in [0x1234, GL_TEXTURE_2D, GL_ARRAY_BUFFER, GL_VERTEX_ATTRIB_ARRAY_ENABLED, GL_BLEND_EQUATION + 1] {
        assert!(get(&mut g, bad).is_none(), "{bad:#x}");
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{bad:#x}");
    }
    assert!(diags().is_empty());
}

#[test]
fn initial_values_match_tables() {
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    for &(name, pname, initial) in TABLE {
        match initial {
            I(v) => assert_eq!(ints(&mut g, pname), v, "{name}"),
            F(v) => assert_eq!(floats(&mut g, pname), v, "{name}"),
            B(v) => {
                let want: Vec<GLboolean> = v.iter().map(|&b| if b { GL_TRUE } else { GL_FALSE }).collect();
                assert_eq!(booleans(&mut g, pname), want, "{name}")
            }
        }
    }
    // §6.1.2 conversions of the non-integer kinds.
    assert_eq!(floats(&mut g, GL_STENCIL_WRITEMASK), [4_294_967_295.0], "a Z+ mask is unsigned");
    assert_eq!(ints(&mut g, GL_DEPTH_RANGE), [0, i32::MAX], "Table 4.4's INT rule");
    assert_eq!(ints(&mut g, GL_DEPTH_CLEAR_VALUE), [i32::MAX]);
    assert_eq!(ints(&mut g, GL_SAMPLE_COVERAGE_VALUE), [1], "rounded, not the INT rule");
    assert_eq!(ints(&mut g, GL_COLOR_WRITEMASK), [1; 4]);
    assert_eq!(floats(&mut g, GL_DITHER), [1.0]);
    assert_eq!(booleans(&mut g, GL_CULL_FACE_MODE), [GL_TRUE]);
    // Line width rounds to the nearest integer.
    gl(&mut g, |s| s.line_width(2.5));
    assert_eq!((ints(&mut g, GL_LINE_WIDTH), floats(&mut g, GL_LINE_WIDTH)), (vec![3], vec![2.5]));
    gl(&mut g, |s| s.polygon_offset(-1.5, 1e20));
    assert_eq!(ints(&mut g, GL_POLYGON_OFFSET_FACTOR), [-2]);
    assert_eq!(ints(&mut g, GL_POLYGON_OFFSET_UNITS), [i32::MAX], "too large: the nearest representable");
    // The surfaceless initial viewport and scissor box are 0x0 (EGL 1.5
    // §3.7.3), and there is no color buffer.
    let mut g = Gl::current_surfaceless();
    assert_eq!(ints(&mut g, GL_SCISSOR_BOX), [0, 0, 0, 0]);
    assert_eq!(ints(&mut g, GL_RED_BITS), [0]);
}

#[test]
fn enable_disable_isenabled_all_caps() {
    let caps = [
        (GL_CULL_FACE, false),
        (GL_POLYGON_OFFSET_FILL, false),
        (GL_SAMPLE_ALPHA_TO_COVERAGE, false),
        (GL_SAMPLE_COVERAGE, false),
        (GL_SCISSOR_TEST, false),
        (GL_STENCIL_TEST, false),
        (GL_DEPTH_TEST, false),
        (GL_BLEND, false),
        (GL_DITHER, true),
    ];
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let b = |on: bool| if on { GL_TRUE } else { GL_FALSE };
    for (cap, initial) in caps {
        assert_eq!(gl(&mut g, |s| s.is_enabled(cap)), b(initial), "{cap:#x}");
        gl(&mut g, |s| s.enable(cap, true));
        assert_eq!(gl(&mut g, |s| s.is_enabled(cap)), GL_TRUE, "{cap:#x}");
        assert_eq!(booleans(&mut g, cap), [GL_TRUE]);
        // The others are untouched.
        for (other, initial) in caps {
            if other != cap {
                assert_eq!(gl(&mut g, |s| s.is_enabled(other)), b(initial), "{cap:#x} changed {other:#x}");
            }
        }
        gl(&mut g, |s| s.enable(cap, false));
        assert_eq!(gl(&mut g, |s| s.is_enabled(cap)), GL_FALSE, "{cap:#x}");
        gl(&mut g, |s| s.enable(cap, initial));
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // GL_TEXTURE_2D is an ES 1.x capability, not an ES 2.0 one.
    for bad in [GL_TEXTURE_2D, 0x1234, GL_SCISSOR_BOX] {
        gl(&mut g, |s| s.enable(bad, true));
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{bad:#x}");
        gl(&mut g, |s| s.enable(bad, false));
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{bad:#x}");
        assert_eq!(gl(&mut g, |s| s.is_enabled(bad)), GL_FALSE);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{bad:#x}");
    }
}

/// Every `glGetVertexAttrib{fi}v` pname.
const ATTRIB_PNAMES: [GLenum; 7] = [
    GL_VERTEX_ATTRIB_ARRAY_ENABLED,
    GL_VERTEX_ATTRIB_ARRAY_SIZE,
    GL_VERTEX_ATTRIB_ARRAY_STRIDE,
    GL_VERTEX_ATTRIB_ARRAY_TYPE,
    GL_VERTEX_ATTRIB_ARRAY_NORMALIZED,
    GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING,
    GL_CURRENT_VERTEX_ATTRIB,
];

#[test]
fn invalid_enums_and_values() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // Every table value, as integers and as floats (so a change below the
    // integer rounding shows), and every attribute's state.
    let snapshot = |g: &mut Gl| -> (Vec<Vec<i32>>, Vec<Vec<f32>>, Vec<Vec<f32>>) {
        let ints_ = TABLE.iter().map(|&(_, p, _)| ints(g, p)).collect();
        let floats_ = TABLE.iter().map(|&(_, p, _)| floats(g, p)).collect();
        let attribs = (0..state::MAX_VERTEX_ATTRIBS as GLuint)
            .flat_map(|i| ATTRIB_PNAMES.iter().map(move |&p| (i, p)))
            .map(|(i, p)| {
                let (v, n) = gl(g, |s| s.vertex_attrib_query(i, p)).expect("a value").floats();
                let pointer = gl(g, |s| s.vertex_attrib_pointer_query(i, GL_VERTEX_ATTRIB_ARRAY_POINTER)).unwrap();
                let mut all = v[..n].to_vec();
                all.push(pointer as f32);
                all
            })
            .collect();
        (ints_, floats_, attribs)
    };
    let check = |g: &mut Gl, what: &str, f: &dyn Fn(&mut State), error: GLenum| {
        let before = snapshot(g);
        gl(g, |s| f(s));
        assert_eq!(get_error(g), error, "{what}");
        assert!(before == snapshot(g), "{what}: a refused call changes nothing");
    };
    use GL_INVALID_ENUM as E;
    use GL_INVALID_VALUE as V;
    check(&mut g, "blend func bad factor", &|s| s.blend_func_separate(0x1234, GL_ZERO, GL_ONE, GL_ZERO), E);
    check(&mut g, "blend func bad dst", &|s| s.blend_func_separate(GL_ONE, GL_ONE, GL_ONE, 0x0302 + 0x100), E);
    // Table 4.2: SRC_ALPHA_SATURATE is a source factor only.
    check(&mut g, "saturate as destination", &|s| s.blend_func_separate(GL_ONE, GL_SRC_ALPHA_SATURATE, GL_ONE, GL_ZERO), E);
    check(&mut g, "blend equation MIN (ES 3.0)", &|s| s.blend_equation_separate(0x8007, GL_FUNC_ADD), E);
    check(&mut g, "blend equation alpha", &|s| s.blend_equation_separate(GL_FUNC_ADD, 0), E);
    check(&mut g, "cull face", &|s| s.cull_face(GL_CCW), E);
    check(&mut g, "front face", &|s| s.front_face(GL_BACK), E);
    check(&mut g, "depth func", &|s| s.depth_func(GL_KEEP), E);
    check(&mut g, "negative line width", &|s| s.line_width(-1.0), V);
    check(&mut g, "zero line width", &|s| s.line_width(0.0), V);
    check(&mut g, "NaN line width", &|s| s.line_width(f32::NAN), V);
    check(&mut g, "stencil func bad face", &|s| s.stencil_func_separate(GL_CCW, GL_ALWAYS, 0, 1), E);
    check(&mut g, "stencil func bad func", &|s| s.stencil_func_separate(GL_FRONT, GL_KEEP, 0, 1), E);
    check(&mut g, "stencil mask bad face", &|s| s.stencil_mask_separate(GL_ZERO, 1), E);
    check(&mut g, "stencil op bad op", &|s| s.stencil_op_separate(GL_BACK, GL_KEEP, GL_ALWAYS, GL_KEEP), E);
    check(&mut g, "stencil op bad face", &|s| s.stencil_op_separate(GL_DEPTH_TEST, GL_KEEP, GL_KEEP, GL_KEEP), E);
    check(&mut g, "hint target", &|s| s.hint(GL_DITHER, GL_NICEST), E);
    check(&mut g, "hint mode", &|s| s.hint(GL_GENERATE_MIPMAP_HINT, GL_ONE), E);
    check(&mut g, "derivative hint mode", &|s| s.hint(GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES, GL_ONE), E);
    check(&mut g, "pixel store pname", &|s| s.pixel_store(GL_SCISSOR_BOX, 4), E);
    check(&mut g, "pixel store value", &|s| s.pixel_store(GL_PACK_ALIGNMENT, 3), V);
    check(&mut g, "pixel store 16", &|s| s.pixel_store(GL_UNPACK_ALIGNMENT, 16), V);
    check(&mut g, "negative scissor", &|s| s.scissor(0, 0, -1, 1), V);
    check(&mut g, "active texture past the units", &|s| s.active_texture(GL_TEXTURE0 + 32), E);
    check(&mut g, "active texture below TEXTURE0", &|s| s.active_texture(GL_TEXTURE0 - 1), E);
    check(&mut g, "bind buffer target", &|s| s.bind_buffer(GL_TEXTURE_2D, 1), E);
    check(&mut g, "bind texture target", &|s| s.bind_texture(GL_ARRAY_BUFFER, 1), E);
    check(&mut g, "bind framebuffer target", &|s| s.bind_framebuffer(GL_RENDERBUFFER, 1), E);
    check(&mut g, "bind renderbuffer target", &|s| s.bind_renderbuffer(GL_FRAMEBUFFER, 1), E);
    check(&mut g, "use a program that does not exist", &|s| s.use_program(1), V);
    check(&mut g, "attrib index", &|s| s.enable_vertex_attrib_array(16, true), V);
    check(&mut g, "attrib pointer size", &|s| s.vertex_attrib_pointer(0, 5, GL_FLOAT, false, 0, 0), V);
    check(&mut g, "attrib pointer stride", &|s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, -4, 0), V);
    check(&mut g, "attrib pointer type", &|s| s.vertex_attrib_pointer(0, 4, 0x1404, false, 0, 0), E);
    check(&mut g, "attrib value index", &|s| s.vertex_attrib(16, [1.0; 4]), V);
    // Valid calls at the edges are not errors.
    for f in [
        &(|s: &mut State| s.blend_func_separate(GL_SRC_ALPHA_SATURATE, GL_ONE_MINUS_CONSTANT_ALPHA, GL_CONSTANT_COLOR, GL_DST_ALPHA))
            as &dyn Fn(&mut State),
        &|s| s.active_texture(GL_TEXTURE0 + 31),
        &|s| s.pixel_store(GL_PACK_ALIGNMENT, 8),
        &|s| s.stencil_func_separate(GL_FRONT_AND_BACK, GL_NEVER, -5, 0),
        &|s| s.use_program(0),
        &|s| s.vertex_attrib_pointer(15, 1, GL_FIXED, true, 0, 0x10),
        &|s| s.line_width(1e9),
        &|s| s.scissor(-5, -5, 0, 0),
    ] {
        gl(&mut g, f);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
}

#[test]
fn es3_blending_takes_min_max_and_a_saturating_destination() {
    // ES 3.0.6 §4.1.7 adds the MIN and MAX equations, and its Table 4.2
    // takes SRC_ALPHA_SATURATE as a destination factor too.
    let (mut g, _) = Gl::current_es3(4, 4);
    gl(&mut g, |s| s.blend_equation_separate(es3::GL_MIN, es3::GL_MAX));
    gl(&mut g, |s| s.blend_func_separate(GL_ONE, GL_SRC_ALPHA_SATURATE, GL_ONE, GL_SRC_ALPHA_SATURATE));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_BLEND_EQUATION_RGB), [es3::GL_MIN as i32]);
    assert_eq!(ints(&mut g, GL_BLEND_EQUATION_ALPHA), [es3::GL_MAX as i32]);
    assert_eq!(ints(&mut g, GL_BLEND_DST_RGB), [GL_SRC_ALPHA_SATURATE as i32]);
    assert_eq!(ints(&mut g, GL_BLEND_DST_ALPHA), [GL_SRC_ALPHA_SATURATE as i32]);
    gl(&mut g, |s| s.blend_equation_separate(0x8009, GL_FUNC_ADD));
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
}

#[test]
fn setters_store_and_clamp_as_the_spec_says() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    gl(&mut g, |s| {
        s.blend_color(-1.0, 0.5, 2.0, f32::NAN);
        s.depth_range(1.5, -0.5);
        s.clear_depth(2.0);
        s.sample_coverage(-3.0, true);
        s.color_mask(GL_FALSE, 7, GL_TRUE, GL_FALSE);
        s.depth_mask(2);
        s.clear_stencil(-1);
        s.stencil_func_separate(GL_BACK, GL_GEQUAL, 3, 0xF0);
        s.stencil_op_separate(GL_FRONT, GL_INCR_WRAP, GL_INVERT, GL_DECR);
        s.stencil_mask_separate(GL_FRONT, 0x0F);
        s.blend_equation_separate(GL_FUNC_SUBTRACT, GL_FUNC_REVERSE_SUBTRACT);
        s.hint(GL_GENERATE_MIPMAP_HINT, GL_NICEST);
        s.hint(GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES, GL_FASTEST);
        s.pixel_store(GL_UNPACK_ALIGNMENT, 1);
    });
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // GL_EXT_color_buffer_half_float §4.1.6: not clamped when specified.
    assert_eq!(floats(&mut g, GL_BLEND_COLOR), [-1.0, 0.5, 2.0, 0.0], "unclamped, NaN as 0");
    assert_eq!(floats(&mut g, GL_DEPTH_RANGE), [1.0, 0.0], "clamped, not reordered");
    assert_eq!(floats(&mut g, GL_DEPTH_CLEAR_VALUE), [1.0]);
    assert_eq!(floats(&mut g, GL_SAMPLE_COVERAGE_VALUE), [0.0]);
    assert_eq!(booleans(&mut g, GL_SAMPLE_COVERAGE_INVERT), [GL_TRUE]);
    assert_eq!(booleans(&mut g, GL_COLOR_WRITEMASK), [GL_FALSE, GL_TRUE, GL_TRUE, GL_FALSE]);
    assert_eq!(booleans(&mut g, GL_DEPTH_WRITEMASK), [GL_TRUE]);
    // The clear value is kept as given; a clear masks it to the buffer.
    assert_eq!(ints(&mut g, GL_STENCIL_CLEAR_VALUE), [-1]);
    // Only the back face changed.
    assert_eq!(ints(&mut g, GL_STENCIL_BACK_FUNC), [GL_GEQUAL as i32]);
    assert_eq!(ints(&mut g, GL_STENCIL_FUNC), [GL_ALWAYS as i32]);
    assert_eq!(ints(&mut g, GL_STENCIL_BACK_VALUE_MASK), [0xF0]);
    // §4.1.4: a query of ref clamps it to the stencil bits, none here.
    assert_eq!(ints(&mut g, GL_STENCIL_BACK_REF), [0]);
    assert_eq!(ints(&mut g, GL_STENCIL_FAIL), [GL_INCR_WRAP as i32]);
    assert_eq!(ints(&mut g, GL_STENCIL_PASS_DEPTH_FAIL), [GL_INVERT as i32]);
    assert_eq!(ints(&mut g, GL_STENCIL_PASS_DEPTH_PASS), [GL_DECR as i32]);
    assert_eq!(ints(&mut g, GL_STENCIL_BACK_FAIL), [GL_KEEP as i32]);
    assert_eq!(ints(&mut g, GL_STENCIL_WRITEMASK), [0x0F]);
    assert_eq!(ints(&mut g, GL_STENCIL_BACK_WRITEMASK), [i32::MAX]);
    assert_eq!(ints(&mut g, GL_BLEND_EQUATION_RGB), [GL_FUNC_SUBTRACT as i32]);
    assert_eq!(ints(&mut g, GL_BLEND_EQUATION_ALPHA), [GL_FUNC_REVERSE_SUBTRACT as i32]);
    assert_eq!(ints(&mut g, GL_GENERATE_MIPMAP_HINT), [GL_NICEST as i32]);
    assert_eq!(ints(&mut g, GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES), [GL_FASTEST as i32], "its own hint");
    assert_eq!(ints(&mut g, GL_UNPACK_ALIGNMENT), [1]);
    // The single-face forms set both faces.
    gl(&mut g, |s| {
        s.stencil_func_separate(GL_FRONT_AND_BACK, GL_EQUAL, 1, 3);
        s.stencil_mask_separate(GL_FRONT_AND_BACK, 0x5);
        s.blend_func_separate(GL_SRC_COLOR, GL_DST_COLOR, GL_SRC_COLOR, GL_DST_COLOR);
    });
    for pname in [GL_STENCIL_FUNC, GL_STENCIL_BACK_FUNC] {
        assert_eq!(ints(&mut g, pname), [GL_EQUAL as i32]);
    }
    for pname in [GL_STENCIL_WRITEMASK, GL_STENCIL_BACK_WRITEMASK] {
        assert_eq!(ints(&mut g, pname), [5]);
    }
    for pname in [GL_BLEND_SRC_RGB, GL_BLEND_SRC_ALPHA] {
        assert_eq!(ints(&mut g, pname), [GL_SRC_COLOR as i32]);
    }
}

#[test]
fn bindings_create_names_and_check_targets() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    gl(&mut g, |s| {
        s.bind_buffer(GL_ARRAY_BUFFER, 5);
        s.bind_buffer(GL_ELEMENT_ARRAY_BUFFER, 6);
        s.bind_renderbuffer(GL_RENDERBUFFER, 7);
        s.bind_texture(GL_TEXTURE_2D, 3);
        s.active_texture(GL_TEXTURE0 + 31);
        s.bind_texture(GL_TEXTURE_CUBE_MAP, 4);
    });
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_ARRAY_BUFFER_BINDING), [5]);
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [6]);
    assert_eq!(ints(&mut g, GL_RENDERBUFFER_BINDING), [7]);
    // Texture bindings are per unit.
    assert_eq!(ints(&mut g, GL_ACTIVE_TEXTURE), [GL_TEXTURE0 as i32 + 31]);
    assert_eq!((ints(&mut g, GL_TEXTURE_BINDING_2D), ints(&mut g, GL_TEXTURE_BINDING_CUBE_MAP)), (vec![0], vec![4]));
    gl(&mut g, |s| s.active_texture(GL_TEXTURE0));
    assert_eq!((ints(&mut g, GL_TEXTURE_BINDING_2D), ints(&mut g, GL_TEXTURE_BINDING_CUBE_MAP)), (vec![3], vec![0]));
    // §3.7.13: a texture is the target it was first bound to.
    gl(&mut g, |s| s.bind_texture(GL_TEXTURE_CUBE_MAP, 3));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_CUBE_MAP), [0]);
    gl(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 4));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // Binding 0 (dEQP's per-case reset) is always valid.
    gl(&mut g, |s| {
        for target in [GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP] {
            s.bind_texture(target, 0);
        }
        s.bind_buffer(GL_ARRAY_BUFFER, 0);
        s.bind_framebuffer(GL_FRAMEBUFFER, 0);
        s.bind_renderbuffer(GL_RENDERBUFFER, 0);
        s.use_program(0);
    });
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_2D), [0]);
    // A framebuffer object has no attachments yet: no bits, and it is
    // incomplete, so clears and reads fail (§4.4.5).
    gl(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 9));
    assert_eq!(ints(&mut g, GL_FRAMEBUFFER_BINDING), [9]);
    assert_eq!(ints(&mut g, GL_RED_BITS), [0]);
    let queued = g.queued();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    let mut pixels = [0u8; 4];
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    assert_eq!(g.queued(), queued);
    gl(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0));
    assert_eq!(ints(&mut g, GL_RED_BITS), [8]);
}

#[test]
fn vertex_attrib_state_round_trip() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let attrib = |g: &mut Gl, index: GLuint, pname: GLenum| -> (Vec<i32>, Vec<f32>) {
        let v = gl(g, |s| s.vertex_attrib_query(index, pname)).expect("a value");
        let (i, n) = v.integers();
        let (f, m) = v.floats();
        (i[..n].to_vec(), f[..m].to_vec())
    };
    // Table 6.2 and 6.16 initial values, for every attribute.
    for index in 0..16 {
        assert_eq!(attrib(&mut g, index, GL_VERTEX_ATTRIB_ARRAY_ENABLED).0, [0]);
        assert_eq!(attrib(&mut g, index, GL_VERTEX_ATTRIB_ARRAY_SIZE).0, [4]);
        assert_eq!(attrib(&mut g, index, GL_VERTEX_ATTRIB_ARRAY_STRIDE).0, [0]);
        assert_eq!(attrib(&mut g, index, GL_VERTEX_ATTRIB_ARRAY_TYPE).0, [GL_FLOAT as i32]);
        assert_eq!(attrib(&mut g, index, GL_VERTEX_ATTRIB_ARRAY_NORMALIZED).0, [0]);
        assert_eq!(attrib(&mut g, index, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING).0, [0]);
        assert_eq!(attrib(&mut g, index, GL_CURRENT_VERTEX_ATTRIB).1, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(gl(&mut g, |s| s.vertex_attrib_pointer_query(index, GL_VERTEX_ATTRIB_ARRAY_POINTER)), Some(0));
    }
    // A client-memory pointer (buffer 0), then one into buffer 7.
    gl(&mut g, |s| {
        s.vertex_attrib_pointer(3, 2, GL_SHORT, true, 12, 0xdead0);
        s.enable_vertex_attrib_array(3, true);
        s.bind_buffer(GL_ARRAY_BUFFER, 7);
        s.vertex_attrib_pointer(15, 3, GL_UNSIGNED_BYTE, false, 0, 16);
    });
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_ENABLED).0, [1]);
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_SIZE).0, [2]);
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_TYPE).0, [GL_SHORT as i32]);
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_NORMALIZED).1, [1.0]);
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_STRIDE).0, [12]);
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING).0, [0]);
    assert_eq!(gl(&mut g, |s| s.vertex_attrib_pointer_query(3, GL_VERTEX_ATTRIB_ARRAY_POINTER)), Some(0xdead0));
    assert_eq!(attrib(&mut g, 15, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING).0, [7]);
    assert_eq!(gl(&mut g, |s| s.vertex_attrib_pointer_query(15, GL_VERTEX_ATTRIB_ARRAY_POINTER)), Some(16));
    gl(&mut g, |s| s.enable_vertex_attrib_array(3, false));
    assert_eq!(attrib(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_ENABLED).0, [0]);
    // Current values: missing components are 0, 0, 1 (§2.7), and the
    // integer query rounds.
    gl(&mut g, |s| {
        s.vertex_attrib(0, [2.5, 0.0, 0.0, 1.0]);
        s.vertex_attrib(1, [1.0, -2.5, 0.0, 1.0]);
    });
    assert_eq!(attrib(&mut g, 0, GL_CURRENT_VERTEX_ATTRIB), (vec![3, 0, 0, 1], vec![2.5, 0.0, 0.0, 1.0]));
    assert_eq!(attrib(&mut g, 1, GL_CURRENT_VERTEX_ATTRIB).0, [1, -3, 0, 1]);
    // The C entry points fill the missing components.
    let mut v = [0.0f32; 4];
    for (f, want) in [
        (vertex_attrib_1 as fn(&mut Gl), [9.0, 0.0, 0.0, 1.0]),
        (vertex_attrib_2, [9.0, 8.0, 0.0, 1.0]),
        (vertex_attrib_3, [9.0, 8.0, 7.0, 1.0]),
        (vertex_attrib_4, [9.0, 8.0, 7.0, 6.0]),
    ] {
        f(&mut g);
        let value = gl(&mut g, |s| s.vertex_attrib_query(5, GL_CURRENT_VERTEX_ATTRIB)).unwrap();
        v.copy_from_slice(&value.floats().0[..4]);
        assert_eq!(v, want);
    }
    // Errors: a bad index is INVALID_VALUE, a bad pname INVALID_ENUM.
    assert_eq!(gl(&mut g, |s| s.vertex_attrib_query(16, GL_VERTEX_ATTRIB_ARRAY_SIZE)), None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(gl(&mut g, |s| s.vertex_attrib_query(0, GL_VERTEX_ATTRIB_ARRAY_POINTER)), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(gl(&mut g, |s| s.vertex_attrib_pointer_query(0, GL_VERTEX_ATTRIB_ARRAY_SIZE)), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(gl(&mut g, |s| s.vertex_attrib_pointer_query(16, GL_VERTEX_ATTRIB_ARRAY_POINTER)), None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
}

fn vertex_attrib_1(g: &mut Gl) {
    unsafe { vertex_attrib_v(g, 5, 1, [9.0].as_ptr()) }
}
fn vertex_attrib_2(g: &mut Gl) {
    unsafe { vertex_attrib_v(g, 5, 2, [9.0, 8.0].as_ptr()) }
}
fn vertex_attrib_3(g: &mut Gl) {
    unsafe { vertex_attrib_v(g, 5, 3, [9.0, 8.0, 7.0].as_ptr()) }
}
fn vertex_attrib_4(g: &mut Gl) {
    unsafe { vertex_attrib_v(g, 5, 4, [9.0, 8.0, 7.0, 6.0].as_ptr()) }
}

#[test]
fn scissored_masked_clear_encodes_state() {
    let (mut g, n) = Gl::current_pbuffer(16, 8);
    gl(&mut g, |s| {
        s.scissor(2, 1, 4, 3);
        s.enable(GL_SCISSOR_TEST, true);
        s.color_mask(GL_TRUE, GL_FALSE, GL_TRUE, GL_FALSE);
        s.stencil_mask_separate(GL_BACK, 0x3);
        s.clear_depth(0.5);
    });
    // State alone encodes nothing; the clear brings it.
    let queued = g.queued();
    gl(&mut g, |s| s.enable(GL_DITHER, true));
    assert_eq!(g.queued(), queued);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    // A second clear with nothing changed adds no state.
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    // The box changes nothing while the test is off, and is encoded with
    // the test when it comes back on.
    gl(&mut g, |s| s.enable(GL_SCISSOR_TEST, false));
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    gl(&mut g, |s| s.scissor(0, 0, 1, 1));
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    gl(&mut g, |s| s.enable(GL_SCISSOR_TEST, true));
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    let mask = Command::Clear { mask: 0x4000 };
    assert_eq!(g.submits(), [(
        vec![
            Command::SurfaceCreate { surface: n, width: 16, height: 8, depth_bits: 0, stencil_bits: 0, format: 0 },
            Command::SurfaceBind { surface: n },
            Command::Viewport { x: 0, y: 0, w: 16, h: 8 },
            Command::SetState(kgpu_stream::StateBlock {
                scissor_box: Some([2, 1, 4, 3]),
                scissor_test: Some(true),
                color_mask: Some([true, false, true, false]),
                stencil_mask: Some([u32::MAX, 0x3]),
                clear_depth: Some(0.5),
                ..Default::default()
            }),
            mask,
            mask,
            Command::SetState(kgpu_stream::StateBlock { scissor_test: Some(false), ..Default::default() }),
            mask,
            mask,
            Command::SetState(kgpu_stream::StateBlock {
                scissor_box: Some([0, 0, 1, 1]),
                scissor_test: Some(true),
                ..Default::default()
            }),
            mask,
        ],
        vec![],
    )]);
}

#[test]
fn depth_stencil_surfaces_report_their_bits() {
    for (id, depth, stencil) in [(1, 0, 0), (2, 24, 0), (3, 24, 8)] {
        let mut g = Gl::init();
        let config = egl::config::by_key(id).map(|c| egl::config_handle(c.key())).unwrap();
        let c = g.drv.create_context(&mut g.dev, DISPLAY, config, NO_HANDLE, &ES2);
        let s = g.drv.create_pbuffer_surface(DISPLAY, config, &[egl::EGL_WIDTH, 4, egl::EGL_HEIGHT, 2, egl::EGL_NONE]);
        assert_eq!(g.make_current(s, c), 1);
        assert_eq!((ints(&mut g, GL_DEPTH_BITS), ints(&mut g, GL_STENCIL_BITS)), (vec![depth], vec![stencil]));
        // §4.1.4: queries of ref clamp it to [0, 2^s - 1].
        gl(&mut g, |st| st.stencil_func_separate(GL_FRONT_AND_BACK, GL_ALWAYS, 1000, 1));
        assert_eq!(ints(&mut g, GL_STENCIL_REF), [1000.min((1 << stencil) - 1)]);
        gl(&mut g, |st| st.stencil_func_separate(GL_FRONT, GL_ALWAYS, -4, 1));
        assert_eq!(ints(&mut g, GL_STENCIL_REF), [0]);
        clear(&mut g, GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
        flush(&mut g);
        let name = g.drv.surface(s).unwrap().name();
        let (commands, _) = g.submits().pop().unwrap();
        assert_eq!(commands[0], Command::SurfaceCreate {
            surface: name,
            width: 4,
            height: 2,
            depth_bits: depth as u8,
            stencil_bits: stencil as u8, format: 0 });
        assert_eq!(commands.last(), Some(&Command::Clear { mask: 0x500 }));
    }
}

#[test]
fn read_pixels_honours_pack_alignment() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // Alignment 8, 3 pixels a row: 12 bytes padded to 16.
    gl(&mut g, |s| s.pixel_store(GL_PACK_ALIGNMENT, 8));
    let mut pixels = vec![0xAB_u8; 16 + 12];
    read(&mut g, 0, 0, 3, 2, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let (commands, buffers) = g.submits().pop().unwrap();
    assert_eq!(commands.last(), Some(&Command::ReadPixels { x: 0, y: 0, w: 3, h: 2, type_: 0x1401, buffer: 0 }));
    assert_eq!(buffers[0].len, 24, "the executor writes tight rows");
    assert_ne!(buffers[0].addr, pixels.as_ptr() as usize as u64, "into a staging buffer");
    // The rows land 16 bytes apart; the padding is left as it was.
    let mut expected = vec![0u8; 28];
    expected[12..16].fill(0xAB);
    assert_eq!(pixels, expected);
    // Rows that need no padding are read in place, at any alignment.
    gl(&mut g, |s| s.pixel_store(GL_PACK_ALIGNMENT, 1));
    let mut pixels = vec![0xAB_u8; 12];
    read(&mut g, 0, 0, 3, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut pixels);
    let (_, buffers) = g.submits().pop().unwrap();
    assert_eq!((buffers[0].addr, buffers[0].len), (pixels.as_ptr() as usize as u64, 12));
}

#[test]
fn state_queries_make_no_device_calls() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    for _ in 0..2 {
        for &(_, pname, _) in TABLE {
            let _ = (ints(&mut g, pname), floats(&mut g, pname), booleans(&mut g, pname));
        }
        gl(&mut g, |s| {
            for cap in [GL_BLEND, GL_DITHER, GL_SCISSOR_TEST] {
                let _ = s.is_enabled(cap);
                s.enable(cap, true);
            }
            let _ = s.vertex_attrib_query(0, GL_CURRENT_VERTEX_ATTRIB);
            let _ = s.vertex_attrib_pointer_query(0, GL_VERTEX_ATTRIB_ARRAY_POINTER);
            s.blend_func_separate(GL_ONE, GL_ONE, GL_ONE, GL_ONE);
            s.scissor(0, 0, 1, 1);
            s.color_mask(0, 0, 0, 0);
            s.bind_texture(GL_TEXTURE_2D, 1);
            s.bind_framebuffer(GL_FRAMEBUFFER, 0);
            s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0);
        });
        let _ = get_error(&mut g);
    }
    assert_eq!(g.dev.calls(), calls, "no kgpu trip for any query or setter");
}


#[test]
fn binding_names_clamp_like_masks() {
    // §6.1.2: a name above i32::MAX reads back from GetIntegerv as the
    // nearest representable value, and exactly from GetFloatv.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let big = u32::MAX - 1;
    gl(&mut g, |s| {
        s.bind_buffer(GL_ARRAY_BUFFER, big);
        s.bind_renderbuffer(GL_RENDERBUFFER, big);
        s.bind_texture(GL_TEXTURE_2D, big);
        s.vertex_attrib_pointer(3, 4, GL_FLOAT, false, 0, 0);
    });
    for pname in [GL_ARRAY_BUFFER_BINDING, GL_RENDERBUFFER_BINDING, GL_TEXTURE_BINDING_2D] {
        assert_eq!(ints(&mut g, pname), [i32::MAX], "{pname:#x}");
        assert_eq!(floats(&mut g, pname), [big as f32], "{pname:#x}");
    }
    let (v, n) = gl(&mut g, |s| s.vertex_attrib_query(3, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING)).unwrap().integers();
    assert_eq!(&v[..n], [i32::MAX]);
}

/// The exported entry points, called as a C program calls them, over the
/// process's driver with a context made current through a fake device:
/// each must hand its arguments to the model in the order and with the
/// meaning `gl2.h` gives them. Only state calls are covered: they make no
/// kgpu call, so the real device behind `Global` is never reached.
#[test]
fn entry_points_map_their_arguments() {
    let mut dev = FakeDevice::new();
    let (surface, context) = egl::with_driver(|drv, _| {
        assert_eq!(drv.initialize(&mut dev, DISPLAY, None, None), 1);
        let (mut configs, mut n) = ([0usize; 1], 0);
        assert_eq!(drv.choose_config(DISPLAY, &PBUFFER_ES2, Some(&mut configs), Some(&mut n)), 1);
        let attribs = [egl::EGL_WIDTH, 4, egl::EGL_HEIGHT, 4, egl::EGL_NONE];
        let surface = drv.create_pbuffer_surface(DISPLAY, configs[0], &attribs);
        let context = drv.create_context(&mut dev, DISPLAY, configs[0], NO_HANDLE, &ES2);
        assert_eq!(drv.make_current(&mut dev, DISPLAY, surface, surface, context), 1);
        (surface, context)
    });
    let int = |pname: GLenum| -> Vec<i32> {
        let mut v = [-7i32; 4];
        unsafe { glGetIntegerv(pname, v.as_mut_ptr()) };
        let (_, n) = get(&mut Global, pname).unwrap().integers();
        v[..n].to_vec()
    };
    let float = |pname: GLenum| -> Vec<f32> {
        let mut v = [-7.0f32; 4];
        unsafe { glGetFloatv(pname, v.as_mut_ptr()) };
        let (_, n) = get(&mut Global, pname).unwrap().floats();
        v[..n].to_vec()
    };
    type Case = (&'static str, fn(), &'static [(GLenum, &'static [i32])]);
    let cases: &[Case] = &[
        ("glBlendFunc", || glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_DST_COLOR), &[
            (GL_BLEND_SRC_RGB, &[GL_SRC_ALPHA as i32]),
            (GL_BLEND_DST_RGB, &[GL_ONE_MINUS_DST_COLOR as i32]),
            (GL_BLEND_SRC_ALPHA, &[GL_SRC_ALPHA as i32]),
            (GL_BLEND_DST_ALPHA, &[GL_ONE_MINUS_DST_COLOR as i32]),
        ]),
        ("glBlendFuncSeparate", || glBlendFuncSeparate(GL_SRC_COLOR, GL_DST_COLOR, GL_ZERO, GL_DST_ALPHA), &[
            (GL_BLEND_SRC_RGB, &[GL_SRC_COLOR as i32]),
            (GL_BLEND_DST_RGB, &[GL_DST_COLOR as i32]),
            (GL_BLEND_SRC_ALPHA, &[GL_ZERO as i32]),
            (GL_BLEND_DST_ALPHA, &[GL_DST_ALPHA as i32]),
        ]),
        ("glBlendEquation", || glBlendEquation(GL_FUNC_SUBTRACT), &[
            (GL_BLEND_EQUATION_RGB, &[GL_FUNC_SUBTRACT as i32]),
            (GL_BLEND_EQUATION_ALPHA, &[GL_FUNC_SUBTRACT as i32]),
        ]),
        ("glBlendEquationSeparate", || glBlendEquationSeparate(GL_FUNC_ADD, GL_FUNC_REVERSE_SUBTRACT), &[
            (GL_BLEND_EQUATION_RGB, &[GL_FUNC_ADD as i32]),
            (GL_BLEND_EQUATION_ALPHA, &[GL_FUNC_REVERSE_SUBTRACT as i32]),
        ]),
        ("glStencilFunc", || glStencilFunc(GL_LEQUAL, 3, 0x0F), &[
            (GL_STENCIL_FUNC, &[GL_LEQUAL as i32]),
            (GL_STENCIL_BACK_FUNC, &[GL_LEQUAL as i32]),
            (GL_STENCIL_VALUE_MASK, &[0x0F]),
            (GL_STENCIL_BACK_VALUE_MASK, &[0x0F]),
        ]),
        ("glStencilFuncSeparate", || glStencilFuncSeparate(GL_BACK, GL_GREATER, 1, 0x3), &[
            (GL_STENCIL_FUNC, &[GL_LEQUAL as i32]),
            (GL_STENCIL_BACK_FUNC, &[GL_GREATER as i32]),
            (GL_STENCIL_BACK_VALUE_MASK, &[0x3]),
        ]),
        ("glStencilOp", || glStencilOp(GL_INCR, GL_DECR, GL_INVERT), &[
            (GL_STENCIL_FAIL, &[GL_INCR as i32]),
            (GL_STENCIL_PASS_DEPTH_FAIL, &[GL_DECR as i32]),
            (GL_STENCIL_PASS_DEPTH_PASS, &[GL_INVERT as i32]),
            (GL_STENCIL_BACK_FAIL, &[GL_INCR as i32]),
            (GL_STENCIL_BACK_PASS_DEPTH_FAIL, &[GL_DECR as i32]),
            (GL_STENCIL_BACK_PASS_DEPTH_PASS, &[GL_INVERT as i32]),
        ]),
        ("glStencilOpSeparate", || glStencilOpSeparate(GL_FRONT, GL_ZERO, GL_REPLACE, GL_INCR_WRAP), &[
            (GL_STENCIL_FAIL, &[GL_ZERO as i32]),
            (GL_STENCIL_PASS_DEPTH_FAIL, &[GL_REPLACE as i32]),
            (GL_STENCIL_PASS_DEPTH_PASS, &[GL_INCR_WRAP as i32]),
            (GL_STENCIL_BACK_FAIL, &[GL_INCR as i32]),
        ]),
        ("glStencilMask", || glStencilMask(0x5A), &[(GL_STENCIL_WRITEMASK, &[0x5A]), (GL_STENCIL_BACK_WRITEMASK, &[0x5A])]),
        ("glStencilMaskSeparate", || glStencilMaskSeparate(GL_FRONT, 0x11), &[
            (GL_STENCIL_WRITEMASK, &[0x11]),
            (GL_STENCIL_BACK_WRITEMASK, &[0x5A]),
        ]),
        ("glColorMask", || glColorMask(GL_TRUE, GL_FALSE, GL_FALSE, GL_TRUE), &[(GL_COLOR_WRITEMASK, &[1, 0, 0, 1])]),
        ("glDepthMask", || glDepthMask(GL_FALSE), &[(GL_DEPTH_WRITEMASK, &[0])]),
        ("glCullFace", || glCullFace(GL_FRONT_AND_BACK), &[(GL_CULL_FACE_MODE, &[GL_FRONT_AND_BACK as i32])]),
        ("glFrontFace", || glFrontFace(GL_CW), &[(GL_FRONT_FACE, &[GL_CW as i32])]),
        ("glDepthFunc", || glDepthFunc(GL_GEQUAL), &[(GL_DEPTH_FUNC, &[GL_GEQUAL as i32])]),
        ("glHint", || glHint(GL_GENERATE_MIPMAP_HINT, GL_FASTEST), &[(GL_GENERATE_MIPMAP_HINT, &[GL_FASTEST as i32])]),
        ("glPixelStorei pack", || glPixelStorei(GL_PACK_ALIGNMENT, 2), &[(GL_PACK_ALIGNMENT, &[2]), (GL_UNPACK_ALIGNMENT, &[4])]),
        ("glPixelStorei unpack", || glPixelStorei(GL_UNPACK_ALIGNMENT, 8), &[(GL_UNPACK_ALIGNMENT, &[8])]),
        ("glScissor", || glScissor(1, 2, 3, 4), &[(GL_SCISSOR_BOX, &[1, 2, 3, 4])]),
        ("glEnable", || glEnable(GL_BLEND), &[(GL_BLEND, &[1])]),
        ("glDisable", || glDisable(GL_DITHER), &[(GL_DITHER, &[0])]),
        ("glActiveTexture", || glActiveTexture(GL_TEXTURE0 + 5), &[(GL_ACTIVE_TEXTURE, &[GL_TEXTURE0 as i32 + 5])]),
        ("glBindTexture", || glBindTexture(GL_TEXTURE_CUBE_MAP, 9), &[(GL_TEXTURE_BINDING_CUBE_MAP, &[9]), (GL_TEXTURE_BINDING_2D, &[0])]),
        ("glBindBuffer", || glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, 6), &[(GL_ELEMENT_ARRAY_BUFFER_BINDING, &[6]), (GL_ARRAY_BUFFER_BINDING, &[0])]),
        ("glBindRenderbuffer", || glBindRenderbuffer(GL_RENDERBUFFER, 4), &[(GL_RENDERBUFFER_BINDING, &[4])]),
        ("glClearStencil", || glClearStencil(-3), &[(GL_STENCIL_CLEAR_VALUE, &[-3])]),
    ];
    for &(name, call, expect) in cases {
        call();
        assert_eq!(get_error(&mut Global), GL_NO_ERROR, "{name}");
        for &(pname, want) in expect {
            assert_eq!(int(pname), want, "{name}: {pname:#x}");
        }
    }
    // The float-valued setters, read back exactly.
    type FloatCase = (&'static str, fn(), GLenum, &'static [f32]);
    let float_cases: &[FloatCase] = &[
        ("glBlendColor", || glBlendColor(0.25, 0.5, 0.75, 1.0), GL_BLEND_COLOR, &[0.25, 0.5, 0.75, 1.0]),
        ("glClearDepthf", || glClearDepthf(0.125), GL_DEPTH_CLEAR_VALUE, &[0.125]),
        ("glDepthRangef", || glDepthRangef(0.25, 0.75), GL_DEPTH_RANGE, &[0.25, 0.75]),
        ("glLineWidth", || glLineWidth(1.5), GL_LINE_WIDTH, &[1.5]),
        ("glPolygonOffset factor", || glPolygonOffset(2.0, -3.0), GL_POLYGON_OFFSET_FACTOR, &[2.0]),
        ("glPolygonOffset units", || {}, GL_POLYGON_OFFSET_UNITS, &[-3.0]),
        ("glSampleCoverage", || glSampleCoverage(0.5, GL_TRUE), GL_SAMPLE_COVERAGE_VALUE, &[0.5]),
    ];
    for &(name, call, pname, want) in float_cases {
        call();
        assert_eq!(get_error(&mut Global), GL_NO_ERROR, "{name}");
        assert_eq!(float(pname), want, "{name}");
    }
    // The invert flag is a GLboolean: any nonzero value is true.
    assert_eq!(int(GL_SAMPLE_COVERAGE_INVERT), [1]);
    glSampleCoverage(1.0, 2);
    assert_eq!(int(GL_SAMPLE_COVERAGE_INVERT), [1]);
    glSampleCoverage(1.0, GL_FALSE);
    assert_eq!(int(GL_SAMPLE_COVERAGE_INVERT), [0]);
    // Vertex attributes: index first, then the pointer's arguments.
    glVertexAttribPointer(2, 3, GL_SHORT, GL_TRUE, 12, 0x40 as *const c_void);
    glEnableVertexAttribArray(2);
    glVertexAttrib4f(5, 1.0, 2.0, 3.0, 4.0);
    unsafe { glVertexAttrib2fv(6, [7.0f32, 8.0].as_ptr()) };
    let attrib = |index: GLuint, pname: GLenum| -> Vec<i32> {
        let mut v = [-7i32; 4];
        unsafe { glGetVertexAttribiv(index, pname, v.as_mut_ptr()) };
        let n = if pname == GL_CURRENT_VERTEX_ATTRIB { 4 } else { 1 };
        v[..n].to_vec()
    };
    assert_eq!(attrib(2, GL_VERTEX_ATTRIB_ARRAY_SIZE), [3]);
    assert_eq!(attrib(2, GL_VERTEX_ATTRIB_ARRAY_TYPE), [GL_SHORT as i32]);
    assert_eq!(attrib(2, GL_VERTEX_ATTRIB_ARRAY_NORMALIZED), [1]);
    assert_eq!(attrib(2, GL_VERTEX_ATTRIB_ARRAY_STRIDE), [12]);
    assert_eq!(attrib(2, GL_VERTEX_ATTRIB_ARRAY_ENABLED), [1]);
    assert_eq!(attrib(5, GL_CURRENT_VERTEX_ATTRIB), [1, 2, 3, 4]);
    assert_eq!(attrib(6, GL_CURRENT_VERTEX_ATTRIB), [7, 8, 0, 1]);
    let mut pointer = core::ptr::null_mut();
    unsafe { glGetVertexAttribPointerv(2, GL_VERTEX_ATTRIB_ARRAY_POINTER, &mut pointer) };
    assert_eq!(pointer as usize, 0x40);
    glViewport(0, 1, 2, 3);
    assert_eq!(int(GL_VIEWPORT), [0, 1, 2, 3]);
    glClearColor(0.5, 0.25, 0.0, 1.0);
    assert_eq!(float(GL_COLOR_CLEAR_VALUE), [0.5, 0.25, 0.0, 1.0]);
    assert_eq!(get_error(&mut Global), GL_NO_ERROR);
    // Release the process's driver for any later use.
    egl::with_driver(|drv, _| {
        assert_eq!(drv.make_current(&mut dev, DISPLAY, NO_HANDLE, NO_HANDLE, NO_HANDLE), 1);
        let _ = (surface, context);
        assert_eq!(drv.terminate(&mut dev, DISPLAY), 1);
    });
    assert!(diags().is_empty());
}

#[test]
fn linker_limits_are_the_reported_limits() {
    // The front end packs against, and gl_Max*UniformVectors report, the
    // values glGetIntegerv reports: one vector of each stage below what
    // the renderer must give, for the driver's depth uniform (F11) and
    // blend uniform (F12).
    use kandelo_glsl::check;
    use kgpu_stream::limits;
    assert_eq!(check::MAX_VERTEX_UNIFORM_VECTORS, limits::MAX_VERTEX_UNIFORM_VECTORS);
    assert_eq!(check::MAX_FRAGMENT_UNIFORM_VECTORS, limits::MAX_FRAGMENT_UNIFORM_VECTORS);
    assert_eq!(limits::MAX_VERTEX_UNIFORM_VECTORS + limits::RESERVED_VERTEX_UNIFORM_VECTORS, 256);
    assert_eq!(limits::MAX_FRAGMENT_UNIFORM_VECTORS + limits::RESERVED_FRAGMENT_UNIFORM_VECTORS, 224);
    for (pname, value) in [
        (GL_MAX_VERTEX_UNIFORM_VECTORS, check::MAX_VERTEX_UNIFORM_VECTORS),
        (GL_MAX_FRAGMENT_UNIFORM_VECTORS, check::MAX_FRAGMENT_UNIFORM_VECTORS),
        (GL_MAX_VARYING_VECTORS, check::MAX_VARYING_VECTORS),
        (GL_MAX_VERTEX_ATTRIBS, check::MAX_VERTEX_ATTRIBS),
    ] {
        let (mut g, _) = Gl::current_pbuffer(4, 4);
        assert_eq!(ints(&mut g, pname), [value], "{pname:#x}");
    }
    // An ES 3.0 context reports, and GLSL ES 3.00 packs against, ES 3.0's
    // minimums; the renderer must give the reserved vectors beyond them,
    // and each stage's swizzle uniform, which only ES 3.0 shaders declare.
    assert_eq!(limits::SWIZZLE_UNIFORM_VECTORS, kandelo_glsl::SWIZZLE_VECTORS as i32);
    assert_eq!(check::MAX_VERTEX_UNIFORM_VECTORS_300, limits::MAX_VERTEX_UNIFORM_VECTORS_ES3);
    assert_eq!(check::MAX_FRAGMENT_UNIFORM_VECTORS_300, limits::MAX_FRAGMENT_UNIFORM_VECTORS_ES3);
    for (pname, value) in [
        (GL_MAX_VERTEX_UNIFORM_VECTORS, 256),
        (GL_MAX_FRAGMENT_UNIFORM_VECTORS, 224),
        (GL_MAX_VARYING_VECTORS, check::MAX_VARYING_VECTORS),
        (GL_MAX_VERTEX_ATTRIBS, check::MAX_VERTEX_ATTRIBS),
    ] {
        let (mut g, _) = Gl::current_es3(4, 4);
        assert_eq!(ints(&mut g, pname), [value], "{pname:#x}");
    }
    // The emitter clamps gl_PointSize to the range glGetFloatv reports
    // (GLES 2.0.25 §3.3).
    assert_eq!(kandelo_glsl::POINT_SIZE_RANGE, limits::ALIASED_POINT_SIZE_RANGE.map(|v| v as f32));
}

// ---- GL_EXT_robustness and the loss diagnostic (slice 5 Task 4, G6) ----

/// A context created with `attribs`, current with a 4x4 pbuffer.
pub(super) fn current_with(attribs: &[EGLint]) -> Gl {
    let mut g = Gl::init();
    let config = g.config();
    let c = g.drv.create_context(&mut g.dev, DISPLAY, config, NO_HANDLE, attribs);
    assert_ne!(c, NO_HANDLE);
    let s = g.pbuffer(4, 4);
    assert_eq!(g.make_current(s, c), 1);
    g
}

const LOSE_ON_RESET: [EGLint; 5] = [
    egl::EGL_CONTEXT_CLIENT_VERSION, 2,
    egl::EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT, egl::EGL_LOSE_CONTEXT_ON_RESET,
    egl::EGL_NONE,
];
/// The kgpu id of the first context a test creates (the eglInitialize
/// probe's is 1).
const KGPU: u32 = 2;

/// Lose the current context at its next wait, with the kernel's status
/// `(errno, reset)`, and run a `glFinish` that meets it.
fn lose_at_finish(g: &mut Gl, errno: i32, reset: u32) {
    g.dev.set_status(KGPU, errno, reset);
    clear(g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, -5);
    finish(g);
}

#[test]
fn loss_diagnostic_names_executor_errno() {
    let mut g = current_with(&LOSE_ON_RESET);
    diags();
    lose_at_finish(&mut g, -71, crate::kgpu::KGPU_RESET_GUILTY);
    assert_eq!(diags(), ["kandelo-gl: glFinish: GPU context lost: EPROTO (driver defect)\n"]);
    // One status call, after the wait that answered -EIO.
    let statuses: Vec<_> = g.dev.log().iter().filter(|c| matches!(c, Call::Status { .. })).collect();
    assert_eq!(statuses, [&Call::Status { context: KGPU }]);
    assert!(matches!(g.dev.log().last(), Some(Call::Status { .. })));
    // Later calls on the lost context neither ask again nor say more.
    finish(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert!(diags().is_empty());
    assert_eq!(g.dev.log().iter().filter(|c| matches!(c, Call::Status { .. })).count(), 1);
    for (errno, line) in [
        (-12, "glFinish: GPU context lost: ENOMEM (out of GPU memory)"),
        (-95, "glFinish: GPU context lost: EOPNOTSUPP (renderer below limits or missing a required WebGL 2 extension)"),
        (-5, "glFinish: GPU context lost: EIO (renderer lost or device reset)"),
        (-13, "glFinish: GPU context lost: EACCES (unlisted BO (driver defect))"),
    ] {
        let mut g = current_with(&LOSE_ON_RESET);
        diags();
        lose_at_finish(&mut g, errno, crate::kgpu::KGPU_RESET_GUILTY);
        assert_eq!(diags(), [format!("kandelo-gl: {line}\n")]);
    }
}

#[test]
fn reset_status_reported_once() {
    for (reset, expected) in [
        (crate::kgpu::KGPU_RESET_GUILTY, GL_GUILTY_CONTEXT_RESET_EXT),
        (crate::kgpu::KGPU_RESET_UNKNOWN, GL_UNKNOWN_CONTEXT_RESET_EXT),
    ] {
        let mut g = current_with(&LOSE_ON_RESET);
        assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR, "no reset yet");
        lose_at_finish(&mut g, if reset == crate::kgpu::KGPU_RESET_GUILTY { -71 } else { -5 }, reset);
        diags();
        assert_eq!(graphics_reset_status(&mut g), expected);
        assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR, "reported once");
    }
}

#[test]
fn no_reset_notification_answers_no_error() {
    // The default strategy: EXT_robustness answers GL_NO_ERROR, though
    // the context is lost all the same.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    lose_at_finish(&mut g, -5, crate::kgpu::KGPU_RESET_UNKNOWN);
    diags();
    assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR);
    let calls = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    finish(&mut g);
    assert_eq!(g.dev.calls(), calls, "a lost context makes no kgpu call");
}

#[test]
fn get_graphics_reset_status_makes_no_kgpu_call() {
    let mut g = current_with(&LOSE_ON_RESET);
    let calls = g.dev.calls();
    for _ in 0..3 {
        assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR);
    }
    assert_eq!(g.dev.calls(), calls);
    lose_at_finish(&mut g, -5, crate::kgpu::KGPU_RESET_UNKNOWN);
    diags();
    let calls = g.dev.calls();
    assert_eq!(graphics_reset_status(&mut g), GL_UNKNOWN_CONTEXT_RESET_EXT);
    assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR);
    assert_eq!(g.dev.calls(), calls, "the model answers; the kernel is not asked");
}

#[test]
fn readn_pixels_bounds_buf_size() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    g.dev.fill_reads([1, 2, 3, 4]);
    let mut pixels = [0u8; 64];
    let calls = g.dev.calls();
    // 4x4 RGBA bytes need 64.
    unsafe { readn_pixels(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, 63, pixels.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { readn_pixels(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, -1, pixels.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(g.dev.calls(), calls, "a refused read makes no kgpu call");
    assert_eq!(pixels, [0u8; 64]);
    unsafe { readn_pixels(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, 64, pixels.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(&pixels[..8], &[1, 2, 3, 4, 1, 2, 3, 4]);
}

#[test]
fn robust_context_attributes() {
    use crate::egl::{
        EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT as STRATEGY_EXT, EGL_CONTEXT_OPENGL_ROBUST_ACCESS_EXT as ROBUST_EXT,
        EGL_LOSE_CONTEXT_ON_RESET as LOSE, EGL_NO_RESET_NOTIFICATION as NO_RESET,
    };
    let v2 = egl::EGL_CONTEXT_CLIENT_VERSION;
    let strategy = |g: &mut Gl| ints(g, GL_RESET_NOTIFICATION_STRATEGY_EXT)[0] as GLenum;
    let robust = |g: &mut Gl| booleans(g, GL_CONTEXT_ROBUST_ACCESS_EXT)[0];
    // WebGL 2 guarantees robust buffer access, so both names grant it.
    for name in [ROBUST_EXT, egl::EGL_CONTEXT_OPENGL_ROBUST_ACCESS] {
        let mut g = current_with(&[v2, 2, name, egl::EGL_TRUE, egl::EGL_NONE]);
        assert_eq!(robust(&mut g), 1);
        assert_eq!(strategy(&mut g), GL_NO_RESET_NOTIFICATION_EXT);
    }
    let mut g = current_with(&[v2, 2, STRATEGY_EXT, LOSE, egl::EGL_NONE]);
    assert_eq!(strategy(&mut g), GL_LOSE_CONTEXT_ON_RESET_EXT);
    assert_eq!(robust(&mut g), 0);
    let mut g = current_with(&[v2, 2, STRATEGY_EXT, NO_RESET, egl::EGL_NONE]);
    assert_eq!(strategy(&mut g), GL_NO_RESET_NOTIFICATION_EXT);
    // Any other value is EGL_BAD_ATTRIBUTE.
    let mut g = Gl::init();
    let config = g.config();
    for attribs in [[v2, 2, STRATEGY_EXT, 0x1234, egl::EGL_NONE], [v2, 2, ROBUST_EXT, 7, egl::EGL_NONE]] {
        assert_eq!(g.drv.create_context(&mut g.dev, DISPLAY, config, NO_HANDLE, &attribs), NO_HANDLE);
        assert_eq!(egl::thread::get_error(), egl::EGL_BAD_ATTRIBUTE);
    }
}

#[test]
fn khr_robustness_after_loss() {
    // GL_KHR_robustness on ES 2.0 (slice 7 Open decision 2): wlroots
    // loads glGetGraphicsResetStatusKHR once the strategy query answers
    // LOSE_CONTEXT_ON_RESET (render/gles2/renderer.c:592-605).
    for name in ["glGetGraphicsResetStatusKHR", "glReadnPixelsKHR", "glGetnUniformfvKHR", "glGetnUniformivKHR"] {
        assert!(egl::get_proc_address(name.as_bytes()).is_some(), "{name}");
    }
    // Its "Dependencies on OpenGL ES" removes GetnUniformuiv without ES
    // 3.0.
    assert!(egl::get_proc_address(b"glGetnUniformuivKHR").is_none());
    let mut g = current_with(&LOSE_ON_RESET);
    assert_eq!(ints(&mut g, GL_RESET_NOTIFICATION_STRATEGY_EXT), [GL_LOSE_CONTEXT_ON_RESET_EXT as i32]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    lose_at_finish(&mut g, -5, crate::kgpu::KGPU_RESET_INNOCENT);
    diags();
    // The command that lost the context generates GL_CONTEXT_LOST_KHR
    // (§2.3.1rob), which GetError reports as it reports any error.
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(get_error(&mut g), GL_NO_ERROR, "GetError itself generates nothing");
    // The reset is reported once.
    assert_eq!(graphics_reset_status(&mut g), GL_INNOCENT_CONTEXT_RESET_EXT);
    assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR);
    // Every later command: GL_CONTEXT_LOST_KHR, no side effect, no kgpu
    // call.
    let calls = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    // Queries write nothing (the entry points store only Some), and
    // glGetString answers NULL.
    assert!(get(&mut g, GL_VIEWPORT).is_none());
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(get_string(&mut g, GL_EXTENSIONS), None);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    let mut pixels = [0xEEu8; 64];
    unsafe { readn_pixels(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, 64, pixels.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(pixels, [0xEEu8; 64]);
    state(&mut g, |s| s.pixel_store(GL_UNPACK_ALIGNMENT, 1));
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    finish(&mut g);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(g.dev.calls(), calls, "a lost context makes no kgpu call");
    assert!(diags().is_empty());

    // Without LOSE_CONTEXT_ON_RESET nothing is delivered (§2.3.1rob:
    // NO_RESET_NOTIFICATION "will never deliver notification"): no error,
    // no status, as GL_EXT_robustness answered before.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    lose_at_finish(&mut g, -5, crate::kgpu::KGPU_RESET_GUILTY);
    diags();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR);
}

#[test]
fn lost_context_binds_again_and_reports_its_reset() {
    // Slice 7 J5: wlroots makes its renderer's context current with no
    // surface at each render pass and releases it afterwards
    // (render/egl.c `wlr_egl_make_current`, `wlr_egl_restore_context`), and
    // learns of a reset only from glGetGraphicsResetStatusKHR inside the
    // next pass (render/gles2/pass.c:312-318), on which Sway makes a new
    // renderer. A lost context must therefore bind again, or the reset is
    // never reported and the desktop stays black (seen on Firefox: one
    // `eglMakeCurrent failed` per frame after the loss). A bind makes no
    // kgpu call, so it succeeds; a swap, which cannot post a frame, still
    // answers EGL_CONTEXT_LOST (egl/context.rs `lost`).
    let mut g = current_with(&LOSE_ON_RESET);
    let c = g.drv.get_current_context();
    let s = g.drv.get_current_surface(egl::EGL_DRAW);
    lose_at_finish(&mut g, -5, crate::kgpu::KGPU_RESET_INNOCENT);
    diags();
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1, "releasing a lost context");
    let calls = g.dev.calls();
    // Bound again, surfaceless as wlroots binds it: the reset is reported
    // there, once, and the context stays lost.
    assert_eq!(g.make_current(NO_HANDLE, c), 1);
    assert_eq!(egl::thread::get_error(), egl::EGL_SUCCESS);
    assert_eq!(graphics_reset_status(&mut g), GL_INNOCENT_CONTEXT_RESET_EXT);
    assert_eq!(graphics_reset_status(&mut g), GL_NO_ERROR);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    // With its surface too; a swap still fails as before.
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    assert_eq!(g.make_current(s, c), 1);
    assert_eq!(g.drv.swap_buffers(&mut g.dev, DISPLAY, s), 0);
    assert_eq!(egl::thread::get_error(), egl::EGL_CONTEXT_LOST);
    assert_eq!(g.dev.calls(), calls, "binding a lost context makes no kgpu call");
    assert!(diags().is_empty(), "the loss was reported once, at the wait");
    // It is destroyed as any context is.
    assert_eq!(g.make_current(NO_HANDLE, NO_HANDLE), 1);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, c), 1);
}

#[test]
fn bgra_read_converts() {
    // GL_EXT_read_format_bgra: BGRA bytes and the two reversed packed
    // types, converted from the RGBA8 the executor reads, under the
    // caller's pack alignment. Every pixel and component differs
    // (review M4), so a conversion that reuses a pixel, misplaces one in
    // its row or swaps components fails.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    fn pattern(i: usize) -> [u8; 4] {
        let i = i as u8;
        [17 + 40 * i, 200 - 30 * i, 3 + 50 * i, 250 - 45 * i]
    }
    g.dev.pattern_reads(pattern);
    // Round to nearest into `bits` (Table 4.4).
    let q = |v: u8, bits: u32| (u32::from(v) * ((1 << bits) - 1) * 2 + 255) / 510;
    // The reversed types put the first component (blue) in the lowest
    // bits (OpenGL 1.2 Table 3.11): 4444_REV has B, G, R, A at bits 0,
    // 4, 8, 12, and 1555_REV B, G, R at 0, 5, 10 and A at 15.
    let bgra = |p: [u8; 4]| vec![p[2], p[1], p[0], p[3]];
    let rev4444 = move |p: [u8; 4]| {
        ((q(p[2], 4) | q(p[1], 4) << 4 | q(p[0], 4) << 8 | q(p[3], 4) << 12) as u16).to_le_bytes().to_vec()
    };
    let rev1555 = move |p: [u8; 4]| {
        ((q(p[2], 5) | q(p[1], 5) << 5 | q(p[0], 5) << 10 | q(p[3], 1) << 15) as u16).to_le_bytes().to_vec()
    };
    // The REV constants checked by hand once: (0x12, 0x34, 0x56, 0xFF)
    // is 0xF135 and 0x88CA.
    assert_eq!(rev4444([0x12, 0x34, 0x56, 0xFF]), 0xF135u16.to_le_bytes());
    assert_eq!(rev1555([0x12, 0x34, 0x56, 0xFF]), 0x88CAu16.to_le_bytes());
    type Pack = Box<dyn Fn([u8; 4]) -> Vec<u8>>;
    let cases: [(GLenum, usize, Pack); 3] = [
        (GL_UNSIGNED_BYTE, 4, Box::new(bgra)),
        (GL_UNSIGNED_SHORT_4_4_4_4_REV_EXT, 2, Box::new(rev4444)),
        (GL_UNSIGNED_SHORT_1_5_5_5_REV_EXT, 2, Box::new(rev1555)),
    ];
    for (type_, bpp, pack) in &cases {
        for alignment in [1usize, 4, 8] {
            state(&mut g, |s| s.pixel_store(GL_PACK_ALIGNMENT, alignment as GLint)).unwrap();
            // A 3x2 read: rows of 3 pixels, padded to the alignment. A
            // pbuffer is stored bottom row first, as GL reads it, so
            // pixel (x, y) is the executor's pixel y * 3 + x.
            let row = 3 * bpp;
            let stride = row.next_multiple_of(alignment);
            let mut pixels = vec![0xEEu8; stride + row];
            read(&mut g, 0, 0, 3, 2, GL_BGRA_EXT, *type_, &mut pixels);
            assert_eq!(get_error(&mut g), GL_NO_ERROR, "{type_:#x} align {alignment}");
            let mut want = vec![0xEEu8; stride + row];
            for y in 0..2 {
                for x in 0..3 {
                    want[y * stride + x * bpp..y * stride + (x + 1) * bpp].copy_from_slice(&pack(pattern(y * 3 + x)));
                }
            }
            assert_eq!(pixels, want, "{type_:#x} align {alignment}");
        }
    }
    state(&mut g, |s| s.pixel_store(GL_PACK_ALIGNMENT, 4)).unwrap();
    // Other pairs stay §4.3.1's: BGRA of a type the extension does not
    // name, and its REV types with another format.
    let mut pixels = [0u8; 64];
    for (format, type_) in [
        (GL_BGRA_EXT, GL_UNSIGNED_SHORT_5_6_5),
        (GL_BGRA_EXT, GL_UNSIGNED_SHORT_4_4_4_4),
        (GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4_REV_EXT),
    ] {
        read(&mut g, 0, 0, 1, 1, format, type_, &mut pixels);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{format:#x}/{type_:#x}");
    }
    // ReadnPixels bounds a BGRA read too: 2x2 of 2-byte pixels needs 8.
    unsafe {
        readn_pixels(&mut g, 0, 0, 2, 2, GL_BGRA_EXT, GL_UNSIGNED_SHORT_1_5_5_5_REV_EXT, 7, pixels.as_mut_ptr())
    };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // The reads are model conversions: one readback each, nothing more.
    assert!(diags().is_empty());
}

#[test]
fn a_stream_holds_at_most_max_records_records() {
    // Stream version 20 (slice review S1): the executor plans a whole
    // stream at 128 bytes a record in 16 MiB of memory, so a stream holds
    // at most MAX_RECORDS records; the next one goes in a new submission.
    let mut cmds = CommandBuffer::new(7);
    let mut dev = FakeDevice::new();
    let max = kgpu_stream::MAX_RECORDS as usize;
    for _ in 0..max + 1 {
        cmds.record(&mut dev, Command::Clear { mask: 0x4000 }).unwrap();
    }
    cmds.flush(&mut dev).unwrap();
    let counts: Vec<usize> = dev
        .log()
        .iter()
        .filter_map(|c| match c {
            Call::Submit { commands, .. } => Some(commands.len()),
            _ => None,
        })
        .collect();
    assert_eq!(counts, [max, 1]);
}
