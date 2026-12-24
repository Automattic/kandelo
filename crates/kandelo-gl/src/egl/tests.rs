//! The EGL model over `FakeDevice`: every expectation is EGL 1.5's, or a
//! skeleton limit the plan documents.

use super::*;
use crate::kgpu::{Call, FakeDevice, FakeOp};
use kgpu_stream::Command;
use std::sync::{Arc, Mutex};
use std::vec::Vec;

const T: EGLBoolean = EGL_TRUE as EGLBoolean;
const F: EGLBoolean = EGL_FALSE as EGLBoolean;
const PBUFFER_ES2: [EGLint; 5] = [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE];
const ES2: [EGLint; 3] = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
const ES3: [EGLint; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];

struct Egl {
    drv: Driver,
    dev: FakeDevice,
}

impl Egl {
    fn new() -> Self {
        Self { drv: Driver::new(), dev: FakeDevice::new() }
    }

    fn init() -> Self {
        let mut e = Self::new();
        assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, None, None), T);
        e
    }

    fn config(&mut self) -> usize {
        let (mut configs, mut n) = ([0usize; 4], 0);
        assert_eq!(self.drv.choose_config(DISPLAY, &PBUFFER_ES2, Some(&mut configs), Some(&mut n)), T);
        // Three configs; the one without depth or stencil sorts first.
        assert_eq!(n, 3);
        configs[0]
    }

    fn pbuffer(&mut self, width: EGLint, height: EGLint) -> usize {
        let config = self.config();
        let s = self.drv.create_pbuffer_surface(DISPLAY, config, &[EGL_WIDTH, width, EGL_HEIGHT, height, EGL_NONE]);
        assert_ne!(s, NO_HANDLE, "error {:#x}", error());
        s
    }

    fn context(&mut self) -> usize {
        let config = self.config();
        let c = self.drv.create_context(&mut self.dev, DISPLAY, config, NO_HANDLE, &ES2);
        assert_ne!(c, NO_HANDLE, "error {:#x}", error());
        c
    }

    fn make_current(&mut self, surface: usize, context: usize) -> EGLBoolean {
        self.drv.make_current(&mut self.dev, DISPLAY, surface, surface, context)
    }

    fn release(&mut self) -> EGLBoolean {
        self.make_current(NO_HANDLE, NO_HANDLE)
    }

    /// Every context's submissions; the device probe's is left out.
    fn submits(&self) -> Vec<Vec<Command>> {
        self.dev
            .log()
            .iter()
            .filter_map(|c| match c {
                Call::Submit { commands, .. } if !crate::kgpu::is_probe(commands) => Some(commands.clone()),
                _ => None,
            })
            .collect()
    }
}

fn error() -> EGLint {
    thread::get_error()
}

/// A wait on a context's work, not the eglInitialize probe's (context 1).
fn is_context_wait(c: &Call) -> bool {
    matches!(c, Call::Wait { context: 2.., .. })
}

/// The diagnostic lines this thread wrote since the last call.
fn diags() -> Vec<String> {
    crate::sys::take_diagnostics()
}

#[test]
fn initialize_reports_1_5() {
    let mut e = Egl::new();
    let (mut major, mut minor) = (0, 0);
    assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, Some(&mut major), Some(&mut minor)), T);
    assert_eq!((major, minor, error()), (1, 5, EGL_SUCCESS));
    // The probe creates one kgpu context, waits for a submission on it
    // that asks for OpenGL ES 3.0's limits (a renderer that refuses
    // contexts, or is below those limits, loses it), and destroys it.
    assert_eq!(e.dev.log(), [
        Call::ContextCreate,
        Call::Submit { context: 1, stream_context: 1, commands: vec![Command::RequireEs3Limits], buffers: vec![] },
        Call::Wait { context: 1, seqno: 1, timeout_ns: -1 },
        Call::ContextDestroy { context: 1 },
    ]);
    // A repeat call only reports the version again.
    let (mut major, mut minor) = (0, 0);
    assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, Some(&mut major), Some(&mut minor)), T);
    assert_eq!((major, minor), (1, 5));
    assert_eq!(e.dev.calls(), 4);
    // Any handle but the display is EGL_BAD_DISPLAY.
    assert_eq!(e.drv.initialize(&mut e.dev, 7, None, None), F);
    assert_eq!(error(), EGL_BAD_DISPLAY);
}

#[test]
fn initialize_without_renderer_is_not_initialized() {
    // -ENODEV (no renderer) and -EOPNOTSUPP (outside a memory group) each
    // name their boundary in one diagnostic (Rust GPU slice 6, ruling H2);
    // -EINVAL is a driver defect, reported, with the same answer.
    for (errno, line) in [
        (-19, Some("kandelo-gl: eglInitialize: this machine has no GPU renderer (ENODEV)\n")),
        (-95, Some("kandelo-gl: eglInitialize: the GPU serves only programs in the memory group that has it, and this process is not in that group (EOPNOTSUPP); \
                    on a kgpu display computer, start it from the dock, with `kandelo-page-terminal --display=kms COMMAND`, \
                    or with `kandelo-memgroup` in that group\n")),
        (-22, Some("kandelo-gl: eglInitialize: kgpu context create failed: EINVAL\n")),
    ] {
        diags();
        let mut e = Egl::new();
        e.dev.fail_next(FakeOp::ContextCreate, errno);
        let mut major = -7;
        assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, Some(&mut major), None), F);
        assert_eq!(error(), EGL_NOT_INITIALIZED);
        assert_eq!(major, -7, "major is not updated on failure");
        assert_eq!(e.drv.query_string(DISPLAY, EGL_VENDOR), None);
        assert_eq!(error(), EGL_NOT_INITIALIZED);
        let mut n = 0;
        assert_eq!(e.drv.get_configs(DISPLAY, None, Some(&mut n)), F);
        assert_eq!(error(), EGL_NOT_INITIALIZED);
        assert_eq!(e.dev.log(), [Call::ContextCreate]);
        assert_eq!(diags(), line.into_iter().collect::<Vec<_>>(), "errno {errno}");
    }
}

#[test]
fn initialize_fails_when_the_renderer_refuses_the_probe_context() {
    // A renderer that cannot meet the driver's fixed limits refuses every
    // context; the kernel reports that to the probe's wait as -EIO.
    for (op, line) in [
        (FakeOp::Wait, "kandelo-gl: eglInitialize: GPU context lost\n"),
        (FakeOp::Submit, "kandelo-gl: eglInitialize: GPU context lost\n"),
    ] {
        diags();
        let mut e = Egl::new();
        e.dev.fail_next(op, -5);
        assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, None, None), F);
        assert_eq!(error(), EGL_NOT_INITIALIZED);
        assert_eq!(e.dev.log().last(), Some(&Call::ContextDestroy { context: 1 }), "the probe context is released");
        assert_eq!(diags(), [line], "{op:?}");
        // A later initialize probes again.
        assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, None, None), T);
    }
}

#[test]
fn query_strings_exact() {
    let mut e = Egl::new();
    let q = |e: &mut Egl, dpy, name| e.drv.query_string(dpy, name).map(|s| s.to_str().unwrap());
    // Client strings, before any initialization.
    assert_eq!(
        q(&mut e, NO_HANDLE, EGL_EXTENSIONS),
        Some(
            "EGL_EXT_client_extensions EGL_EXT_platform_base EGL_MESA_platform_surfaceless EGL_KHR_platform_gbm \
             EGL_MESA_platform_gbm EGL_KHR_platform_wayland EGL_EXT_platform_wayland"
        )
    );
    assert_eq!(q(&mut e, NO_HANDLE, EGL_VERSION), Some("1.5 kandelo-gl"));
    assert_eq!(q(&mut e, NO_HANDLE, EGL_VENDOR), None);
    assert_eq!(error(), EGL_BAD_DISPLAY);
    assert_eq!(q(&mut e, DISPLAY, EGL_VENDOR), None);
    assert_eq!(error(), EGL_NOT_INITIALIZED);
    let mut e = Egl::init();
    assert_eq!(q(&mut e, DISPLAY, EGL_VENDOR), Some("Kandelo"));
    assert_eq!(q(&mut e, DISPLAY, EGL_VERSION), Some("1.5 kandelo-gl"));
    assert_eq!(q(&mut e, DISPLAY, EGL_CLIENT_APIS), Some("OpenGL_ES"));
    assert_eq!(q(&mut e, DISPLAY, EGL_EXTENSIONS), Some(
        "EGL_KHR_create_context EGL_KHR_surfaceless_context EGL_KHR_no_config_context \
         EGL_EXT_create_context_robustness \
         EGL_KHR_fence_sync EGL_KHR_wait_sync EGL_ANDROID_native_fence_sync EGL_KHR_image_base EGL_KHR_image_pixmap \
         EGL_EXT_image_dma_buf_import EGL_EXT_image_dma_buf_import_modifiers EGL_KHR_gl_texture_2D_image \
         EGL_KHR_gl_texture_cubemap_image EGL_KHR_gl_renderbuffer_image"
    ));
    assert_eq!(error(), EGL_SUCCESS);
    assert_eq!(q(&mut e, DISPLAY, EGL_WIDTH), None);
    assert_eq!(error(), EGL_BAD_PARAMETER);
}

#[test]
fn displays_are_the_one_surfaceless_display() {
    let mut e = Egl::new();
    assert_eq!(e.drv.get_display(&mut e.dev, NO_HANDLE), DISPLAY);
    assert_eq!(e.drv.get_platform_display(&mut e.dev, EGL_PLATFORM_SURFACELESS_MESA as EGLenum, NO_HANDLE, &[]), DISPLAY);
    assert_eq!(
        e.drv.get_platform_display(&mut e.dev, EGL_PLATFORM_SURFACELESS_MESA as EGLenum, NO_HANDLE, &[EGL_NONE as EGLAttrib]),
        DISPLAY
    );
    // Another native display is unavailable: no display and no error.
    assert_eq!(e.drv.get_display(&mut e.dev, 0x1234), NO_HANDLE);
    assert_eq!(error(), EGL_SUCCESS);
    // GBM (0x31D7) and any other platform are invalid here.
    assert_eq!(e.drv.get_platform_display(&mut e.dev, 0x31D7, NO_HANDLE, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(e.drv.get_platform_display(&mut e.dev, EGL_PLATFORM_SURFACELESS_MESA as EGLenum, 0x1234, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(
        e.drv.get_platform_display(&mut e.dev, EGL_PLATFORM_SURFACELESS_MESA as EGLenum, NO_HANDLE, &[0x3100, 1, EGL_NONE as EGLAttrib]),
        NO_HANDLE
    );
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
}

#[test]
fn three_configs_with_exact_attribs() {
    let mut e = Egl::init();
    let mut n = 0;
    assert_eq!(e.drv.get_configs(DISPLAY, None, Some(&mut n)), T);
    assert_eq!(n, 3);
    let mut configs = [0usize; 4];
    assert_eq!(e.drv.get_configs(DISPLAY, Some(&mut configs), Some(&mut n)), T);
    assert_eq!(n, 3);
    assert_eq!(e.drv.get_configs(DISPLAY, Some(&mut configs), None), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    for (i, (id, depth, stencil)) in [(1, 0, 0), (2, 24, 0), (3, 24, 8)].into_iter().enumerate() {
        let config = configs[i];
        assert_ne!(config, NO_HANDLE);
        let expected = [
            (EGL_BUFFER_SIZE, 32),
            (EGL_RED_SIZE, 8),
            (EGL_GREEN_SIZE, 8),
            (EGL_BLUE_SIZE, 8),
            (EGL_ALPHA_SIZE, 8),
            (EGL_LUMINANCE_SIZE, 0),
            (EGL_ALPHA_MASK_SIZE, 0),
            (EGL_DEPTH_SIZE, depth),
            (EGL_STENCIL_SIZE, stencil),
            (EGL_SAMPLES, 0),
            (EGL_SAMPLE_BUFFERS, 0),
            (EGL_CONFIG_ID, id),
            // Ruling S9: a pbuffer keeps its contents, so preserving can
            // be requested.
            (EGL_SURFACE_TYPE, EGL_PBUFFER_BIT | EGL_SWAP_BEHAVIOR_PRESERVED_BIT),
            // Both APIs are offered; neither passes its required
            // conformance tests, so neither is claimed conformant.
            (EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT | EGL_OPENGL_ES3_BIT),
            (EGL_CONFORMANT, 0),
            (EGL_COLOR_BUFFER_TYPE, EGL_RGB_BUFFER),
            (EGL_CONFIG_CAVEAT, EGL_NONE),
            (EGL_MAX_PBUFFER_WIDTH, 4096),
            (EGL_MAX_PBUFFER_HEIGHT, 4096),
            (EGL_MAX_PBUFFER_PIXELS, 4096 * 4096),
            (EGL_MIN_SWAP_INTERVAL, 0),
            (EGL_MAX_SWAP_INTERVAL, 1),
            (EGL_BIND_TO_TEXTURE_RGB, EGL_FALSE),
            (EGL_BIND_TO_TEXTURE_RGBA, EGL_FALSE),
            (EGL_LEVEL, 0),
            (EGL_NATIVE_RENDERABLE, EGL_FALSE),
            (EGL_NATIVE_VISUAL_ID, 0),
            (EGL_NATIVE_VISUAL_TYPE, EGL_NONE),
            (EGL_TRANSPARENT_TYPE, EGL_NONE),
        ];
        for (attribute, want) in expected {
            let mut v = -99;
            assert_eq!(e.drv.get_config_attrib(DISPLAY, config, attribute, Some(&mut v)), T, "{id} {attribute:#x}");
            assert_eq!(v, want, "config {id} {attribute:#x}");
        }
    }
    let config = configs[0];
    let mut v = -99;
    // EGL_MATCH_NATIVE_PIXMAP is selection-only (§3.4.3).
    assert_eq!(e.drv.get_config_attrib(DISPLAY, config, EGL_MATCH_NATIVE_PIXMAP, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    assert_eq!(e.drv.get_config_attrib(DISPLAY, config_handle(4), EGL_RED_SIZE, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_CONFIG);
    assert_eq!(v, -99);
}

#[test]
fn depth_stencil_configs_choose() {
    let mut e = Egl::init();
    let choose = |e: &mut Egl, attribs: &[EGLint]| {
        let (mut configs, mut n) = ([0usize; 4], -1);
        let r = e.drv.choose_config(DISPLAY, attribs, Some(&mut configs), Some(&mut n));
        (r, n)
    };
    // The chosen configs' IDs, in the §3.4.1.2 order.
    let ids = |e: &mut Egl, attribs: &[EGLint]| {
        let (mut configs, mut n) = ([0usize; 4], -1);
        assert_eq!(e.drv.choose_config(DISPLAY, attribs, Some(&mut configs), Some(&mut n)), T);
        configs[..n as usize]
            .iter()
            .map(|&c| {
                let mut id = 0;
                e.drv.get_config_attrib(DISPLAY, c, EGL_CONFIG_ID, Some(&mut id));
                id
            })
            .collect::<Vec<_>>()
    };
    let with = |extra: &[EGLint]| -> Vec<EGLint> {
        let mut list = PBUFFER_ES2[..4].to_vec();
        list.extend_from_slice(extra);
        list.push(EGL_NONE);
        list
    };
    // Smaller depth, then stencil, sorts first; sizes are minimums.
    assert_eq!(ids(&mut e, &with(&[])), [1, 2, 3]);
    assert_eq!(ids(&mut e, &with(&[EGL_DEPTH_SIZE, 1])), [2, 3]);
    assert_eq!(ids(&mut e, &with(&[EGL_DEPTH_SIZE, 24])), [2, 3]);
    assert_eq!(ids(&mut e, &with(&[EGL_STENCIL_SIZE, 1])), [3]);
    assert_eq!(ids(&mut e, &with(&[EGL_DEPTH_SIZE, 24, EGL_STENCIL_SIZE, 8])), [3]);
    assert_eq!(ids(&mut e, &with(&[EGL_SURFACE_TYPE, EGL_PBUFFER_BIT | EGL_SWAP_BEHAVIOR_PRESERVED_BIT])), [1, 2, 3]);
    assert_eq!(choose(&mut e, &with(&[EGL_DEPTH_SIZE, 25])), (T, 0));
    assert_eq!(choose(&mut e, &with(&[EGL_STENCIL_SIZE, 9])), (T, 0));
    assert_eq!(choose(&mut e, &with(&[EGL_SAMPLE_BUFFERS, 1])), (T, 0));
    assert_eq!(choose(&mut e, &with(&[EGL_RED_SIZE, 8, EGL_ALPHA_SIZE, 8])), (T, 3));
    assert_eq!(choose(&mut e, &with(&[EGL_RED_SIZE, 9])), (T, 0));
    assert_eq!(choose(&mut e, &with(&[EGL_DEPTH_SIZE, EGL_DONT_CARE])), (T, 3));
    // The Table 3.4 defaults ask for a window (EGL_SURFACE_TYPE) and
    // OpenGL ES 1.x (EGL_RENDERABLE_TYPE): the config offers neither.
    assert_eq!(choose(&mut e, &[EGL_NONE]), (T, 0));
    assert_eq!(choose(&mut e, &[EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE]), (T, 0));
    assert_eq!(choose(&mut e, &[EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE]), (T, 0));
    // EGL_CONFIG_ID overrides every other attribute.
    assert_eq!(ids(&mut e, &[EGL_CONFIG_ID, 1, EGL_DEPTH_SIZE, 24, EGL_NONE]), [1]);
    assert_eq!(ids(&mut e, &[EGL_CONFIG_ID, 3, EGL_NONE]), [3]);
    assert_eq!(choose(&mut e, &[EGL_CONFIG_ID, 4, EGL_NONE]), (T, 0));
    // Ignored attributes still need their value.
    assert_eq!(choose(&mut e, &with(&[EGL_MAX_PBUFFER_WIDTH, 99999])), (T, 3));
    assert_eq!(choose(&mut e, &with(&[EGL_TRANSPARENT_RED_VALUE, 5])), (T, 3));
    // Unknown attributes and unrecognized values.
    for bad in [
        &[0x1234, 0][..],
        &[EGL_LEVEL, EGL_DONT_CARE],
        &[EGL_DEPTH_SIZE, -2],
        &[EGL_SURFACE_TYPE, 0x10_0000],
        &[EGL_COLOR_BUFFER_TYPE, 5],
        &[EGL_MATCH_NATIVE_PIXMAP, EGL_DONT_CARE],
        &[EGL_RED_SIZE],
    ] {
        let mut list = bad.to_vec();
        if bad.len() == 2 {
            list.push(EGL_NONE);
        }
        assert_eq!(choose(&mut e, &list).0, F, "{bad:x?}");
        assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    }
    // §3.4.1.1: a native pixmap handle, and the surfaceless platform has
    // no native pixmaps (§3.1.2).
    assert_eq!(choose(&mut e, &[EGL_MATCH_NATIVE_PIXMAP, 0x1000, EGL_NONE]).0, F);
    assert_eq!(error(), EGL_BAD_NATIVE_PIXMAP);
    assert_eq!(choose(&mut e, &with(&[EGL_MATCH_NATIVE_PIXMAP, EGL_NONE])), (T, 3));
    // configs = NULL counts.
    let mut n = 0;
    assert_eq!(e.drv.choose_config(DISPLAY, &PBUFFER_ES2, None, Some(&mut n)), T);
    assert_eq!(n, 3);
}

#[test]
fn es3_contexts() {
    let mut e = Egl::init();
    // Every config offers ES 3.0.
    let es3 = [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_NONE];
    let mut n = 0;
    assert_eq!(e.drv.choose_config(DISPLAY, &es3, None, Some(&mut n)), T);
    assert_eq!(n, 3);
    let config = e.config();
    // ES 3.0 by either name, with a config or with EGL_NO_CONFIG_KHR.
    let by_client_version = e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES3);
    assert_ne!(by_client_version, NO_HANDLE, "error {:#x}", error());
    let by_major_minor = [EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 0, EGL_NONE];
    let no_config = e.drv.create_context(&mut e.dev, DISPLAY, NO_HANDLE, NO_HANDLE, &by_major_minor);
    assert_ne!(no_config, NO_HANDLE, "error {:#x}", error());
    let es2 = e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES2);
    // As EGL_KHR_create_context clients ask (dEQP does, for any ES 3.x),
    // with the flags an OpenGL ES context may set.
    let flags = EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR | EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR;
    let khr = [EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 0, EGL_CONTEXT_FLAGS_KHR, flags, EGL_NONE];
    let khr = e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &khr);
    assert_ne!(khr, NO_HANDLE, "error {:#x}", error());
    for (context, version) in [(by_client_version, 3), (no_config, 3), (es2, 2), (khr, 3)] {
        let mut v = -1;
        assert_eq!(e.drv.query_context(DISPLAY, context, EGL_CONTEXT_CLIENT_VERSION, Some(&mut v)), T);
        assert_eq!(v, version);
    }
}

#[test]
fn a_renderer_below_es3_limits_offers_es2_only() {
    // The executor loses the probe context that asked for ES 3.0's limits
    // with ENOTSUP; a second probe, which does not ask, is accepted.
    diags();
    let mut e = Egl::new();
    e.dev.fail_next(FakeOp::Wait, -5);
    e.dev.set_status(1, -95, 0);
    assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, None, None), T);
    assert_eq!(e.dev.log(), [
        Call::ContextCreate,
        Call::Submit { context: 1, stream_context: 1, commands: vec![Command::RequireEs3Limits], buffers: vec![] },
        Call::Wait { context: 1, seqno: 1, timeout_ns: -1 },
        Call::Status { context: 1 },
        Call::ContextDestroy { context: 1 },
        Call::ContextCreate,
        Call::Submit { context: 2, stream_context: 2, commands: vec![], buffers: vec![] },
        Call::Wait { context: 2, seqno: 2, timeout_ns: -1 },
        Call::ContextDestroy { context: 2 },
    ]);
    assert_eq!(diags(), [
        "kandelo-gl: eglInitialize: the renderer is below OpenGL ES 3.0's limits, so it offers OpenGL ES 2.0 only\n"
    ]);
    // No config offers ES 3.0, and no ES 3.0 context is made.
    let es3 = [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_NONE];
    let mut n = -1;
    assert_eq!(e.drv.choose_config(DISPLAY, &es3, None, Some(&mut n)), T);
    assert_eq!(n, 0);
    let config = e.config();
    let mut renderable = 0;
    assert_eq!(e.drv.get_config_attrib(DISPLAY, config, EGL_RENDERABLE_TYPE, Some(&mut renderable)), T);
    assert_eq!(renderable, EGL_OPENGL_ES2_BIT);
    let by_major_minor = [EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 0, EGL_NONE];
    for config in [config, NO_HANDLE] {
        assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES3), NO_HANDLE);
        assert_eq!(error(), EGL_BAD_MATCH);
        assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &by_major_minor), NO_HANDLE);
        assert_eq!(error(), EGL_BAD_MATCH);
        assert_ne!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES2), NO_HANDLE);
    }
}

#[test]
fn es1_es3x_and_later_contexts_bad_match() {
    let mut e = Egl::init();
    let config = e.config();
    let calls = e.dev.calls();
    for attribs in [
        &[EGL_NONE][..],
        &[EGL_CONTEXT_CLIENT_VERSION, 1, EGL_NONE],
        &[EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 1, EGL_NONE],
        &[EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 2, EGL_NONE],
        &[EGL_CONTEXT_MAJOR_VERSION, 4, EGL_NONE],
        &[EGL_CONTEXT_MAJOR_VERSION, 2, EGL_CONTEXT_MINOR_VERSION, 1, EGL_NONE],
    ] {
        assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, attribs), NO_HANDLE);
        assert_eq!(error(), EGL_BAD_MATCH, "{attribs:x?}");
    }
    // OpenGL-only attributes are not ES attributes.
    let gl = [EGL_CONTEXT_MAJOR_VERSION, 2, EGL_CONTEXT_OPENGL_PROFILE_MASK, 1, EGL_NONE];
    assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &gl), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    // EGL_KHR_create_context's flags: forward compatibility is OpenGL's,
    // and undefined bits are refused.
    for flags in [EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR, 0x8, 0x100] {
        let attribs = [EGL_CONTEXT_MAJOR_VERSION, 2, EGL_CONTEXT_FLAGS_KHR, flags, EGL_NONE];
        assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &attribs), NO_HANDLE);
        assert_eq!(error(), EGL_BAD_ATTRIBUTE, "{flags:#x}");
    }
    assert_eq!(e.dev.calls(), calls, "a refused context makes no kgpu call");
    // ES 2.0 by either name, with a config or with EGL_NO_CONFIG_KHR.
    let c = e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES2);
    assert_ne!(c, NO_HANDLE);
    let attribs = [EGL_CONTEXT_MAJOR_VERSION, 2, EGL_CONTEXT_MINOR_VERSION, 0, EGL_CONTEXT_OPENGL_DEBUG, EGL_TRUE, EGL_NONE];
    let nc = e.drv.create_context(&mut e.dev, DISPLAY, NO_HANDLE, NO_HANDLE, &attribs);
    assert_ne!(nc, NO_HANDLE);
    assert_eq!(e.dev.log()[calls..], [Call::ContextCreate, Call::ContextCreate]);
    let mut v = -1;
    assert_eq!(e.drv.query_context(DISPLAY, nc, EGL_CONFIG_ID, Some(&mut v)), T);
    assert_eq!(v, 0);
    assert_eq!(e.drv.query_context(DISPLAY, c, EGL_CONFIG_ID, Some(&mut v)), T);
    assert_eq!(v, 1);
    assert_eq!(e.drv.query_context(DISPLAY, c, EGL_CONTEXT_CLIENT_VERSION, Some(&mut v)), T);
    assert_eq!(v, 2);
    assert_eq!(e.drv.query_context(DISPLAY, c, EGL_CONTEXT_CLIENT_TYPE, Some(&mut v)), T);
    assert_eq!(v, EGL_OPENGL_ES_API);
    // Only OpenGL ES can be bound.
    for api in [EGL_OPENGL_API, EGL_OPENVG_API, 0x1234] {
        assert_eq!(thread::bind_api(api as EGLenum), F);
        assert_eq!(error(), EGL_BAD_PARAMETER);
    }
    assert_eq!(thread::query_api(), EGL_OPENGL_ES_API as EGLenum);
    assert_eq!(thread::bind_api(EGL_OPENGL_ES_API as EGLenum), T);
}

#[test]
fn share_context_bad_match() {
    let mut e = Egl::init();
    let config = e.config();
    let a = e.context();
    let calls = e.dev.calls();
    assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, a, &ES2), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_MATCH);
    // A share context that is not a context at all is EGL_BAD_CONTEXT.
    assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, a + 4, &ES2), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_CONTEXT);
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn pbuffer_bounds() {
    let mut e = Egl::init();
    let config = e.config();
    let size = |e: &mut Egl, s| {
        let (mut w, mut h) = (-1, -1);
        assert_eq!(e.drv.query_surface(DISPLAY, s, EGL_WIDTH, Some(&mut w)), T);
        assert_eq!(e.drv.query_surface(DISPLAY, s, EGL_HEIGHT, Some(&mut h)), T);
        (w, h)
    };
    let create = |e: &mut Egl, attribs: &[EGLint]| e.drv.create_pbuffer_surface(DISPLAY, config, attribs);
    let calls = e.dev.calls();
    for (attribs, want) in [
        (&[EGL_WIDTH, -1, EGL_HEIGHT, 8, EGL_NONE][..], EGL_BAD_PARAMETER),
        (&[EGL_WIDTH, 8, EGL_HEIGHT, -1, EGL_NONE], EGL_BAD_PARAMETER),
        // Larger than the executor can allocate.
        (&[EGL_WIDTH, 4097, EGL_HEIGHT, 8, EGL_NONE], EGL_BAD_ALLOC),
        (&[EGL_WIDTH, 8, EGL_HEIGHT, 4097, EGL_NONE], EGL_BAD_ALLOC),
        // The config binds to no texture.
        (&[EGL_TEXTURE_FORMAT, EGL_TEXTURE_RGBA, EGL_TEXTURE_TARGET, EGL_TEXTURE_2D, EGL_NONE], EGL_BAD_MATCH),
        (&[EGL_TEXTURE_FORMAT, EGL_TEXTURE_RGB, EGL_NONE], EGL_BAD_MATCH),
        (&[EGL_TEXTURE_TARGET, EGL_TEXTURE_2D, EGL_NONE], EGL_BAD_MATCH),
        (&[EGL_TEXTURE_FORMAT, 0x1234, EGL_NONE], EGL_BAD_ATTRIBUTE),
        (&[EGL_VG_ALPHA_FORMAT, EGL_VG_ALPHA_FORMAT_PRE, EGL_NONE], EGL_BAD_MATCH),
        (&[EGL_VG_COLORSPACE, EGL_VG_COLORSPACE_LINEAR, EGL_NONE], EGL_BAD_MATCH),
        (&[EGL_RENDER_BUFFER, EGL_BACK_BUFFER, EGL_NONE], EGL_BAD_ATTRIBUTE),
    ] {
        assert_eq!(create(&mut e, attribs), NO_HANDLE, "{attribs:x?}");
        assert_eq!(error(), want, "{attribs:x?}");
    }
    assert_eq!(e.drv.create_pbuffer_surface(DISPLAY, config_handle(4), &[EGL_NONE]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_CONFIG);
    // EGL 1.5 §3.5.2: the default size is 0x0, and it is valid.
    let s = create(&mut e, &[EGL_NONE]);
    assert_ne!(s, NO_HANDLE);
    assert_eq!(size(&mut e, s), (0, 0));
    let s = create(&mut e, &[EGL_WIDTH, 4096, EGL_HEIGHT, 4096, EGL_TEXTURE_FORMAT, EGL_NO_TEXTURE, EGL_NONE]);
    assert_eq!(size(&mut e, s), (4096, 4096));
    // EGL_LARGEST_PBUFFER clamps to the largest pbuffer, never beyond the
    // request.
    let s = create(&mut e, &[EGL_WIDTH, 5000, EGL_HEIGHT, 7, EGL_LARGEST_PBUFFER, EGL_TRUE, EGL_NONE]);
    assert_eq!(size(&mut e, s), (4096, 7));
    let mut v = 0;
    assert_eq!(e.drv.query_surface(DISPLAY, s, EGL_LARGEST_PBUFFER, Some(&mut v)), T);
    assert_eq!(v, EGL_TRUE);
    for (attribute, want) in [
        (EGL_CONFIG_ID, 1),
        (EGL_RENDER_BUFFER, EGL_BACK_BUFFER),
        (EGL_TEXTURE_FORMAT, EGL_NO_TEXTURE),
        (EGL_TEXTURE_TARGET, EGL_NO_TEXTURE),
        (EGL_HORIZONTAL_RESOLUTION, EGL_UNKNOWN),
        (EGL_PIXEL_ASPECT_RATIO, EGL_UNKNOWN),
        (EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED),
        (EGL_GL_COLORSPACE, EGL_GL_COLORSPACE_LINEAR),
    ] {
        assert_eq!(e.drv.query_surface(DISPLAY, s, attribute, Some(&mut v)), T, "{attribute:#x}");
        assert_eq!(v, want, "{attribute:#x}");
    }
    assert_eq!(e.drv.query_surface(DISPLAY, s, EGL_RED_SIZE, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    assert_eq!(e.dev.calls(), calls, "creating a pbuffer makes no kgpu call");
}

#[test]
fn make_current_surfaceless_ok() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(NO_HANDLE, c), T);
    assert_eq!(e.drv.get_current_context(), c);
    assert_eq!(e.drv.get_current_surface(EGL_DRAW), NO_HANDLE);
    assert_eq!(e.drv.get_current_display(), DISPLAY);
    let (_, r) = current().expect("current");
    assert_eq!(r.kgpu_context(), 2, "the probe used kgpu context 1");
    assert_eq!(e.drv.context_mut(r).unwrap().gl().viewport(), [0, 0, 0, 0]);
    let mut v = 0;
    assert_eq!(e.drv.query_context(DISPLAY, c, EGL_RENDER_BUFFER, Some(&mut v)), T);
    assert_eq!(v, EGL_NONE);
    // One surface without the other, or two different surfaces.
    let s2 = e.pbuffer(4, 4);
    assert_eq!(e.drv.make_current(&mut e.dev, DISPLAY, s, NO_HANDLE, c), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    assert_eq!(e.drv.make_current(&mut e.dev, DISPLAY, s, s2, c), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    // A surface with no context, an invalid surface or context.
    assert_eq!(e.drv.make_current(&mut e.dev, DISPLAY, s, s, NO_HANDLE), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    assert_eq!(e.make_current(s2 + 400, c), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.make_current(NO_HANDLE, c + 4), F);
    assert_eq!(error(), EGL_BAD_CONTEXT);
    assert_eq!(e.drv.get_current_context(), c, "failed calls leave the binding");
    // Nothing reached the executor: surfaceless needs no storage.
    assert!(e.submits().is_empty());
    assert_eq!(e.release(), T);
    assert_eq!(e.drv.get_current_context(), NO_HANDLE);
    assert_eq!(current(), None);
}

#[test]
fn first_bind_gives_the_surface_size_once() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(16, 8);
    let s2 = e.pbuffer(3, 2);
    assert_eq!(e.make_current(s, c), T);
    let (_, r) = current().unwrap();
    assert_eq!(e.drv.context_mut(r).unwrap().gl().viewport(), [0, 0, 16, 8]);
    assert_eq!(e.make_current(s2, c), T);
    assert_eq!(e.drv.context_mut(r).unwrap().gl().viewport(), [0, 0, 16, 8], "§3.7.3: only the first time");
    assert_eq!(e.drv.get_current_surface(EGL_READ), s2);
    assert_eq!(e.drv.get_current_surface(0x1234), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(e.release(), T);
    let (n, n2) = (e.drv.surface(s).unwrap().name(), e.drv.surface(s2).unwrap().name());
    // The switch to s2 flushes the context (EGL 1.5 §3.7.3, Task 9 review
    // I1), so each surface's commands go in their own submission.
    assert_eq!(e.submits(), [
        vec![
            Command::SurfaceCreate { surface: n, width: 16, height: 8, depth_bits: 0, stencil_bits: 0, format: 0 },
            Command::SurfaceBind { surface: n },
            // The executor's viewport starts at 0,0,0,0 (plan ruling S6).
            Command::Viewport { x: 0, y: 0, w: 16, h: 8 },
        ],
        vec![
            Command::SurfaceCreate { surface: n2, width: 3, height: 2, depth_bits: 0, stencil_bits: 0, format: 0 },
            Command::SurfaceBind { surface: n2 },
        ],
    ]);
}

#[test]
fn surface_current_on_two_threads_bad_access() {
    let shared = Arc::new(Mutex::new(Egl::init()));
    let (a, b, s) = {
        let mut e = shared.lock().unwrap();
        (e.context(), e.context(), e.pbuffer(4, 4))
    };
    assert_eq!(shared.lock().unwrap().make_current(s, a), T);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut e = shared.lock().unwrap();
            // The surface is current on the first thread, and so is a.
            assert_eq!(e.make_current(s, b), F);
            assert_eq!(error(), EGL_BAD_ACCESS);
            assert_eq!(e.make_current(NO_HANDLE, a), F);
            assert_eq!(error(), EGL_BAD_ACCESS);
            // This thread has nothing current.
            assert_eq!(e.drv.get_current_context(), NO_HANDLE);
            assert_eq!(e.make_current(NO_HANDLE, b), T);
            assert_eq!(e.drv.get_current_context(), b);
        });
    });
    let mut e = shared.lock().unwrap();
    assert_eq!(e.drv.get_current_context(), a);
    assert_eq!(e.drv.get_current_surface(EGL_DRAW), s);
}

#[test]
fn per_thread_error_isolated() {
    let shared = Arc::new(Mutex::new(Egl::init()));
    {
        let mut e = shared.lock().unwrap();
        assert_eq!(e.drv.query_string(DISPLAY, 0x1234), None);
    }
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // Another thread starts with no error, and its own error stays
            // its own.
            assert_eq!(error(), EGL_SUCCESS);
            assert_eq!(thread::bind_api(EGL_OPENVG_API as EGLenum), F);
            let c = shared.lock().unwrap().context();
            assert_eq!(shared.lock().unwrap().make_current(NO_HANDLE, c), T);
            assert_eq!(error(), EGL_SUCCESS);
        })
        .join()
        .unwrap();
    });
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(error(), EGL_SUCCESS, "eglGetError itself succeeds");
    // The other thread's current context is not this thread's.
    assert_eq!(shared.lock().unwrap().drv.get_current_context(), NO_HANDLE);
}

#[test]
fn destroy_current_surface_deferred() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, c), T);
    let name = e.drv.surface(s).unwrap().name();
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s), T);
    // The handle is invalid at once, but the storage stays while current.
    let mut v = 0;
    assert_eq!(e.drv.query_surface(DISPLAY, s, EGL_WIDTH, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.drv.get_current_surface(EGL_DRAW), s);
    assert!(e.submits().is_empty(), "nothing is destroyed while current");
    assert_eq!(e.release(), T);
    assert_eq!(e.submits(), [vec![
        Command::SurfaceCreate { surface: name, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: name },
        Command::Viewport { x: 0, y: 0, w: 4, h: 4 },
        Command::SurfaceDestroy { surface: name },
    ]]);
    assert!(e.drv.surface(s).is_none());
    // A current context is destroyed only when released too.
    assert_eq!(e.make_current(NO_HANDLE, c), T);
    assert_eq!(e.drv.destroy_context(&mut e.dev, DISPLAY, c), T);
    assert!(!e.dev.log().iter().any(|c| matches!(c, Call::ContextDestroy { context: 2 })));
    assert_eq!(e.make_current(NO_HANDLE, c), F, "the handle is invalid");
    assert_eq!(error(), EGL_BAD_CONTEXT);
    assert_eq!(e.release(), T);
    assert_eq!(e.dev.log().last(), Some(&Call::ContextDestroy { context: 2 }));
}

#[test]
fn destroying_an_idle_surface_flushes_its_context() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, c), T);
    assert_eq!(e.release(), T);
    let name = e.drv.surface(s).unwrap().name();
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s), T);
    assert_eq!(e.submits().last().unwrap(), &[Command::SurfaceDestroy { surface: name }]);
    // A never-bound surface has no storage to release.
    let calls = e.dev.calls();
    let s2 = e.pbuffer(4, 4);
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s2), T);
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn surface_with_second_context_bad_match() {
    diags();
    let mut e = Egl::init();
    let (a, b) = (e.context(), e.context());
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, a), T);
    // Switching straight to b fails before anything changes.
    assert_eq!(e.make_current(s, b), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    assert_eq!(e.drv.get_current_context(), a);
    assert_eq!(e.release(), T);
    assert_eq!(e.make_current(s, b), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    // Once a is destroyed, its storage is gone with it.
    assert_eq!(e.drv.destroy_context(&mut e.dev, DISPLAY, a), T);
    assert_eq!(e.make_current(s, b), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    assert_eq!(e.make_current(NO_HANDLE, b), T);
    // Each refusal names the limitation once.
    let shared = format!(
        "kandelo-gl: eglMakeCurrent: surface {s:#x} is bound to another context's GPU storage; \
         sharing a surface between contexts is not implemented yet\n"
    );
    let lost = format!(
        "kandelo-gl: eglMakeCurrent: surface {s:#x} lost its GPU storage with its destroyed context; \
         moving a surface to another context is not implemented yet\n"
    );
    assert_eq!(diags(), [shared.clone(), shared, lost]);
}

#[test]
fn swap_pbuffer_submits_without_wait() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(16, 8);
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), F, "not current");
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.make_current(s, c), T);
    let name = e.drv.surface(s).unwrap().name();
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), T);
    assert_eq!(e.submits(), [vec![
        Command::SurfaceCreate { surface: name, width: 16, height: 8, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: name },
        Command::Viewport { x: 0, y: 0, w: 16, h: 8 },
    ]]);
    assert!(!e.dev.log().iter().any(is_context_wait));
    assert!(e.dev.log().iter().any(|call| matches!(call, Call::Submit { context: 2, stream_context: 2, .. })));
    // Nothing queued: no submission.
    let calls = e.dev.calls();
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), T);
    assert_eq!(e.drv.wait_client(&mut e.dev), T);
    assert_eq!(e.dev.calls(), calls);
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, NO_HANDLE), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    // Swap interval: clamped and stored on the draw surface.
    assert_eq!(e.drv.swap_interval(DISPLAY, 7), T);
    assert_eq!(e.drv.surface(s).unwrap().swap_interval, 1);
    assert_eq!(e.drv.swap_interval(DISPLAY, -3), T);
    assert_eq!(e.drv.surface(s).unwrap().swap_interval, 0);
    assert_eq!(e.make_current(NO_HANDLE, c), T);
    assert_eq!(e.drv.swap_interval(DISPLAY, 1), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.release(), T);
    assert_eq!(e.drv.swap_interval(DISPLAY, 1), F);
    assert_eq!(error(), EGL_BAD_CONTEXT);
}

#[test]
fn lost_context_fails_swap_and_binds_again() {
    diags();
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, c), T);
    e.dev.fail_next(FakeOp::Submit, -5);
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), F);
    assert_eq!(error(), EGL_CONTEXT_LOST);
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), F);
    assert_eq!(error(), EGL_CONTEXT_LOST);
    let calls = e.dev.calls();
    // Releasing a lost context succeeds, and so does binding it again, so
    // its reset can be queried there (slice 7 J5: a bind makes no kgpu
    // call). A swap still fails: it cannot post a frame, and
    // EGL_CONTEXT_LOST tells the client to rebuild (slice 5).
    assert_eq!(e.release(), T);
    assert_eq!(e.make_current(s, c), T);
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), F);
    assert_eq!(error(), EGL_CONTEXT_LOST);
    assert_eq!(e.release(), T);
    assert_eq!(e.dev.calls(), calls, "a lost context submits nothing more");
    // It can still be destroyed.
    assert_eq!(e.drv.destroy_context(&mut e.dev, DISPLAY, c), T);
    assert_eq!(e.dev.log().last(), Some(&Call::ContextDestroy { context: 2 }));
    assert_eq!(diags(), ["kandelo-gl: eglSwapBuffers: GPU context lost\n"], "one line for the loss");
}

#[test]
fn create_context_maps_every_kgpu_error_and_reports_it() {
    for (errno, egl, line) in [
        (-28, EGL_BAD_ALLOC, "kgpu context create failed: ENOSPC"),
        (-12, EGL_BAD_ALLOC, "kgpu context create failed: ENOMEM"),
        (-19, EGL_CONTEXT_LOST, "kgpu context create failed: ENODEV"),
        (-5, EGL_CONTEXT_LOST, "GPU context lost"),
        (-22, EGL_BAD_ALLOC, "kgpu context create failed: EINVAL"),
    ] {
        let mut e = Egl::init();
        let config = e.config();
        diags();
        e.dev.fail_next(FakeOp::ContextCreate, errno);
        assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES2), NO_HANDLE);
        assert_eq!(error(), egl, "errno {errno}");
        assert_eq!(diags(), [format!("kandelo-gl: eglCreateContext: {line}\n")]);
        // The failure leaves nothing behind: the next create succeeds.
        assert_ne!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES2), NO_HANDLE);
    }
}

/// Every `kandelo.kgpu.v2` error the kernel can answer (its `ERRORS`
/// list), mapped (Rust GPU slice 8, K6): at context creation to the EGL
/// error `eglCreateContext` documents, and at a submit to a lost context,
/// which the next swap reports as `EGL_CONTEXT_LOST`; either way the one
/// diagnostic names the errno. `EINTR` is re-issued, never mapped
/// (`kgpu::retry_interrupted`), and `EIO`, the renderer's loss, has its own
/// tests (`create_context_maps_every_kgpu_error_and_reports_it`,
/// `lost_context_fails_swap_and_binds_again`).
fn assert_kgpu_errno_mapping(errno: i32, name: &str, create: EGLint) {
    diags();
    let mut e = Egl::init();
    let config = e.config();
    diags();
    e.dev.fail_next(FakeOp::ContextCreate, errno);
    assert_eq!(e.drv.create_context(&mut e.dev, DISPLAY, config, NO_HANDLE, &ES2), NO_HANDLE);
    assert_eq!(error(), create, "{name} at create");
    assert_eq!(diags(), [format!("kandelo-gl: eglCreateContext: kgpu context create failed: {name}\n")]);
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, c), T);
    diags();
    e.dev.fail_next(FakeOp::Submit, errno);
    assert_eq!(e.drv.swap_buffers(&mut e.dev, DISPLAY, s), F);
    assert_eq!(error(), EGL_CONTEXT_LOST, "{name} at submit");
    assert_eq!(diags(), [format!("kandelo-gl: eglSwapBuffers: kgpu submit failed: {name}\n")]);
}

macro_rules! kgpu_errno_mapping {
    ($($test:ident: $errno:expr, $name:literal => $create:ident;)*) => {$(
        #[test]
        fn $test() {
            assert_kgpu_errno_mapping($errno, $name, $create);
        }
    )*};
}

kgpu_errno_mapping! {
    errno_eperm_maps_to_egl_bad_alloc: -1, "EPERM" => EGL_BAD_ALLOC;
    errno_enoent_maps_to_egl_bad_alloc: -2, "ENOENT" => EGL_BAD_ALLOC;
    errno_e2big_maps_to_egl_bad_alloc: -7, "E2BIG" => EGL_BAD_ALLOC;
    errno_ebadf_maps_to_egl_bad_alloc: -9, "EBADF" => EGL_BAD_ALLOC;
    errno_eagain_maps_to_egl_bad_alloc: -11, "EAGAIN" => EGL_BAD_ALLOC;
    errno_enomem_maps_to_egl_bad_alloc: -12, "ENOMEM" => EGL_BAD_ALLOC;
    errno_eacces_maps_to_egl_bad_alloc: -13, "EACCES" => EGL_BAD_ALLOC;
    errno_efault_maps_to_egl_bad_alloc: -14, "EFAULT" => EGL_BAD_ALLOC;
    errno_enodev_maps_to_egl_context_lost: -19, "ENODEV" => EGL_CONTEXT_LOST;
    errno_einval_maps_to_egl_bad_alloc: -22, "EINVAL" => EGL_BAD_ALLOC;
    errno_emfile_maps_to_egl_bad_alloc: -24, "EMFILE" => EGL_BAD_ALLOC;
    errno_enospc_maps_to_egl_bad_alloc: -28, "ENOSPC" => EGL_BAD_ALLOC;
    errno_etime_maps_to_egl_bad_alloc: -62, "ETIME" => EGL_BAD_ALLOC;
    errno_eoverflow_maps_to_egl_bad_alloc: -75, "EOVERFLOW" => EGL_BAD_ALLOC;
    errno_eopnotsupp_maps_to_egl_bad_alloc: -95, "EOPNOTSUPP" => EGL_BAD_ALLOC;
}

#[test]
fn wait_client_with_a_deleted_current_surface_bad_current_surface() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    // §3.8: surfaceless is not an invalid surface.
    assert_eq!(e.make_current(NO_HANDLE, c), T);
    assert_eq!(e.drv.wait_client(&mut e.dev), T);
    assert_eq!(error(), EGL_SUCCESS);
    assert_eq!(e.make_current(s, c), T);
    assert_eq!(e.drv.wait_client(&mut e.dev), T);
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s), T);
    assert_eq!(e.drv.wait_client(&mut e.dev), F);
    assert_eq!(error(), EGL_BAD_CURRENT_SURFACE);
    assert_eq!(e.release(), T);
    // No current context: no effect, and success.
    assert_eq!(e.drv.wait_client(&mut e.dev), T);
    assert_eq!(error(), EGL_SUCCESS);
}

#[test]
fn terminate_while_another_thread_has_a_context_current() {
    let shared = Arc::new(Mutex::new(Egl::init()));
    let (a, s) = {
        let mut e = shared.lock().unwrap();
        (e.context(), e.pbuffer(4, 4))
    };
    let (bound_tx, bound_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let shared = &shared;
        let other = scope.spawn(move || {
            assert_eq!(shared.lock().unwrap().make_current(s, a), T);
            bound_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            // §3.2: still current to this thread after the terminate.
            let mut guard = shared.lock().unwrap();
            let e = &mut *guard;
            assert_eq!(e.drv.get_current_context(), a);
            assert_eq!(e.drv.get_current_surface(EGL_DRAW), s);
            assert!(!e.dev.log().iter().any(|c| matches!(c, Call::ContextDestroy { context: 2 })));
            // Releasing completes the deletion: the surface storage goes
            // with its context.
            assert_eq!(e.release(), T);
            assert_eq!(e.dev.log().last(), Some(&Call::ContextDestroy { context: 2 }));
        });
        bound_rx.recv().unwrap();
        {
            let mut guard = shared.lock().unwrap();
            let e = &mut *guard;
            assert_eq!(e.drv.terminate(&mut e.dev, DISPLAY), T);
            assert_eq!(e.drv.get_current_context(), NO_HANDLE, "this thread had none current");
            let mut v = 0;
            assert_eq!(e.drv.query_context(DISPLAY, a, EGL_CONFIG_ID, Some(&mut v)), F);
            assert_eq!(error(), EGL_NOT_INITIALIZED);
        }
        go_tx.send(()).unwrap();
        other.join().unwrap();
    });
    let e = shared.lock().unwrap();
    assert!(e.drv.surface(s).is_none());
}

#[test]
fn terminate_invalidates_handles_and_defers_current() {
    let mut e = Egl::init();
    // The second context (kgpu 3) stays idle.
    let (a, _b) = (e.context(), e.context());
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, a), T);
    assert_eq!(e.drv.terminate(&mut e.dev, DISPLAY), T);
    // b was idle: destroyed now. a is current: kept until released.
    assert_eq!(e.dev.log().last(), Some(&Call::ContextDestroy { context: 3 }));
    assert_eq!(e.drv.get_current_context(), a);
    let mut v = 0;
    assert_eq!(e.drv.query_context(DISPLAY, a, EGL_CONFIG_ID, Some(&mut v)), F);
    assert_eq!(error(), EGL_NOT_INITIALIZED);
    // Re-initializing does not revive marked handles.
    assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, None, None), T);
    assert_eq!(e.drv.query_context(DISPLAY, a, EGL_CONFIG_ID, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_CONTEXT);
    assert_eq!(e.drv.terminate(&mut e.dev, DISPLAY), T);
    assert_eq!(e.drv.terminate(&mut e.dev, DISPLAY), T, "terminating twice is allowed");
    // Releasing on the uninitialized display completes the deletion.
    let destroys = |e: &Egl| e.dev.log().iter().filter(|c| matches!(c, Call::ContextDestroy { .. })).count();
    let before = destroys(&e);
    assert_eq!(e.release(), T);
    assert_eq!(destroys(&e), before + 1);
    assert_eq!(e.dev.log().last(), Some(&Call::ContextDestroy { context: 2 }));
    assert_eq!(e.drv.get_current_context(), NO_HANDLE);
}

#[test]
fn release_thread_releases_and_resets() {
    let mut e = Egl::init();
    let c = e.context();
    assert_eq!(e.make_current(NO_HANDLE, c), T);
    assert_eq!(e.drv.release_thread(&mut e.dev), T);
    assert_eq!(e.drv.get_current_context(), NO_HANDLE);
    assert_eq!(thread::query_api(), EGL_OPENGL_ES_API as EGLenum);
    assert_eq!(error(), EGL_SUCCESS);
}

#[test]
fn get_proc_address_known_and_unknown() {
    let names = [
        "eglGetError", "eglGetDisplay", "eglGetPlatformDisplay", "eglInitialize", "eglTerminate",
        "eglQueryString", "eglGetConfigs", "eglChooseConfig", "eglGetConfigAttrib",
        "eglCreatePbufferSurface", "eglDestroySurface", "eglQuerySurface", "eglBindAPI", "eglQueryAPI",
        "eglCreateContext", "eglDestroyContext", "eglMakeCurrent", "eglGetCurrentContext",
        "eglGetCurrentSurface", "eglGetCurrentDisplay", "eglQueryContext", "eglSwapBuffers",
        "eglSwapInterval", "eglWaitClient", "eglReleaseThread", "eglGetProcAddress",
    ];
    for name in names {
        assert!(get_proc_address(name.as_bytes()).is_some(), "{name}");
    }
    let get_error = get_proc_address(b"eglGetError").unwrap();
    assert_eq!(get_error as usize, eglGetError as *const () as usize);
    // Defined nowhere in this library: an EGL 1.5 function the driver
    // does not define yet, and near misses of defined names.
    for name in ["eglCreatePlatformPixmapSurface", "eglCreatePlatformWindowSurfaceKHR", "", "eglgeterror", "egl"] {
        assert!(get_proc_address(name.as_bytes()).is_none(), "{name}");
    }
}

#[test]
fn queries_make_no_device_calls() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    let config = e.config();
    assert_eq!(e.make_current(s, c), T);
    let calls = e.dev.calls();
    let mut v = 0;
    for _ in 0..3 {
        assert!(e.drv.query_string(DISPLAY, EGL_VENDOR).is_some());
        assert!(e.drv.query_string(NO_HANDLE, EGL_EXTENSIONS).is_some());
        assert_eq!(e.drv.get_config_attrib(DISPLAY, config, EGL_RED_SIZE, Some(&mut v)), T);
        assert_eq!(e.drv.query_surface(DISPLAY, s, EGL_WIDTH, Some(&mut v)), T);
        assert_eq!(e.drv.query_context(DISPLAY, c, EGL_RENDER_BUFFER, Some(&mut v)), T);
        assert_eq!(v, EGL_BACK_BUFFER);
        assert_eq!(e.drv.get_current_context(), c);
        assert_eq!(error(), EGL_SUCCESS);
    }
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn handles_are_tagged_by_kind() {
    let mut e = Egl::init();
    let (c, s) = (e.context(), e.pbuffer(1, 1));
    let config = e.config();
    let mut v = 0;
    // A context is not a surface, a surface not a context or config.
    assert_eq!(e.drv.query_surface(DISPLAY, c, EGL_WIDTH, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.drv.query_context(DISPLAY, s, EGL_CONFIG_ID, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_CONTEXT);
    assert_eq!(e.drv.get_config_attrib(DISPLAY, s, EGL_RED_SIZE, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_CONFIG);
    assert!([c, s, config].iter().all(|&h| h != NO_HANDLE && h != DISPLAY));
}

#[test]
fn the_storage_limit_matches_the_executor() {
    let executor = include_str!("../../../gpu-executor/src/lib.rs");
    assert!(
        executor.contains(&format!("pub const MAX_SURFACES_PER_CONTEXT: usize = {};", context::MAX_SURFACES_PER_CONTEXT)),
        "crates/gpu-executor's MAX_SURFACES_PER_CONTEXT changed"
    );
}

#[test]
fn a_context_holds_at_most_the_executor_s_surfaces() {
    let mut e = Egl::init();
    let c = e.context();
    for _ in 0..context::MAX_SURFACES_PER_CONTEXT {
        let s = e.pbuffer(1, 1);
        assert_eq!(e.make_current(s, c), T);
    }
    let s = e.pbuffer(1, 1);
    assert_eq!(e.make_current(s, c), F);
    assert_eq!(error(), EGL_BAD_ALLOC);
}

#[test]
fn tokens_match_the_khronos_headers() {
    let headers = [
        include_str!("../../../../libc/musl-overlay/include/EGL/egl.h"),
        include_str!("../../../../libc/musl-overlay/include/EGL/eglext.h"),
    ];
    let defined = |name: &str| -> Option<String> {
        headers.iter().flat_map(|h| h.lines()).find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("#define") && words.next() == Some(name)).then(|| words.collect::<String>())
        })
    };
    for &(name, value) in HEADER_TOKENS {
        let text = defined(name).unwrap_or_else(|| panic!("{name} is not in the EGL headers"));
        let parsed = if let Some(hex) = text.strip_prefix("0x") {
            i64::from_str_radix(hex, 16).unwrap()
        } else if let Some(inner) = text.strip_prefix("EGL_CAST(EGLint,").and_then(|t| t.strip_suffix(')')) {
            inner.parse().unwrap()
        } else {
            text.parse().unwrap_or_else(|_| panic!("{name}: cannot read {text}"))
        };
        assert_eq!(parsed, value as i64, "{name}");
    }
}

/// The EGL 1.0 to 1.4 functions `egl.h` declares, by name.
fn egl14_header_functions() -> Vec<&'static str> {
    let header = include_str!("../../../../libc/musl-overlay/include/EGL/egl.h");
    let mut version = None;
    let mut names = Vec::new();
    for line in header.lines() {
        if let Some(v) = line.strip_prefix("#ifndef EGL_VERSION_") {
            version = Some(v.trim());
        }
        if !matches!(version, Some("1_0" | "1_1" | "1_2" | "1_3" | "1_4")) {
            continue;
        }
        if let Some(rest) = line.strip_prefix("EGLAPI ")
            && let Some((_, rest)) = rest.split_once("EGLAPIENTRY ")
            && let Some((name, _)) = rest.split_once(" (")
        {
            names.push(name);
        }
    }
    names
}

#[test]
fn every_egl14_function_is_exported() {
    let mut expected = egl14_header_functions();
    assert_eq!(expected.len(), 34, "EGL 1.4 has 34 functions");
    expected.sort_unstable();
    let mut exported: Vec<&str> =
        entry::exported_names().iter().copied().filter(|n| n.starts_with("egl")).collect();
    exported.sort_unstable();
    // Beyond EGL 1.4: EGL 1.5's eglGetPlatformDisplay, which the
    // surfaceless platform needs, and the sync functions of EGL 1.5 and of
    // the three sync extensions the display lists.
    let mut extra: Vec<&str> = exported.iter().copied().filter(|n| !expected.contains(n)).collect();
    extra.sort_unstable();
    let mut syncs = vec![
        "eglGetPlatformDisplay", "eglCreateSync", "eglDestroySync", "eglClientWaitSync", "eglGetSyncAttrib",
        "eglWaitSync", "eglCreateSyncKHR", "eglDestroySyncKHR", "eglClientWaitSyncKHR", "eglGetSyncAttribKHR",
        "eglWaitSyncKHR", "eglDupNativeFenceFDANDROID",
        // EGL 1.5's images, EGL_KHR_image_base's forms and the dma-buf
        // format queries (slice 5 Task 7).
        "eglCreateImage", "eglDestroyImage", "eglCreateImageKHR", "eglDestroyImageKHR",
        "eglQueryDmaBufFormatsEXT", "eglQueryDmaBufModifiersEXT",
        // EGL 1.5's platform window surfaces (slice 5 Task 9).
        "eglCreatePlatformWindowSurface",
        // EGL_EXT_platform_base's three (slice 7 Task 1).
        "eglGetPlatformDisplayEXT", "eglCreatePlatformWindowSurfaceEXT", "eglCreatePlatformPixmapSurfaceEXT",
    ];
    syncs.sort_unstable();
    assert_eq!(extra, syncs);
    let missing: Vec<&str> = expected.iter().copied().filter(|n| !exported.contains(n)).collect();
    assert!(missing.is_empty(), "not exported: {missing:?}");
    for name in expected {
        assert!(get_proc_address(name.as_bytes()).is_some(), "{name}");
    }
}

/// Runs `f` on an uninitialized and then an initialized driver, expecting
/// `EGL_NOT_INITIALIZED` and `EGL_BAD_DISPLAY` before any other check.
fn display_errors_first(mut f: impl FnMut(&mut Egl, usize) -> bool) {
    let mut e = Egl::new();
    assert!(!f(&mut e, DISPLAY));
    assert_eq!(error(), EGL_NOT_INITIALIZED);
    let mut e = Egl::init();
    assert!(!f(&mut e, 7));
    assert_eq!(error(), EGL_BAD_DISPLAY);
}

#[test]
fn create_window_surface_bad_native_window() {
    display_errors_first(|e, dpy| e.drv.create_window_surface(&mut e.dev, dpy, 0, 0, &[]) != NO_HANDLE);
    // EGL_MESA_platform_surfaceless: the platform has no native windows,
    // so window surface creation always fails with EGL_BAD_NATIVE_WINDOW,
    // whatever the config, window or attributes (EGL 1.5 §3.5.1 makes
    // eglCreateWindowSurface identical to eglCreatePlatformWindowSurface).
    let mut e = Egl::init();
    let calls = e.dev.calls();
    assert_eq!(e.drv.create_window_surface(&mut e.dev, DISPLAY, 0, 0, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_NATIVE_WINDOW);
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn create_pixmap_surface_bad_native_pixmap() {
    display_errors_first(|e, dpy| e.drv.create_pixmap_surface(dpy) != NO_HANDLE);
    let mut e = Egl::init();
    let calls = e.dev.calls();
    assert_eq!(e.drv.create_pixmap_surface(DISPLAY), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_NATIVE_PIXMAP);
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn create_pbuffer_from_client_buffer_bad_parameter() {
    display_errors_first(|e, dpy| {
        let config = config_handle(1);
        e.drv.create_pbuffer_from_client_buffer(dpy, EGL_OPENVG_IMAGE as EGLenum, config) != NO_HANDLE
    });
    let mut e = Egl::init();
    let config = e.config();
    assert_eq!(e.drv.create_pbuffer_from_client_buffer(DISPLAY, EGL_OPENVG_IMAGE as EGLenum, 0x99), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_CONFIG);
    // §3.5.3: no client buffer type is recognized (OpenVG is not
    // supported), and no VGImage can name a valid buffer.
    for buftype in [EGL_OPENVG_IMAGE as EGLenum, 0x1234] {
        assert_eq!(e.drv.create_pbuffer_from_client_buffer(DISPLAY, buftype, config), NO_HANDLE);
        assert_eq!(error(), EGL_BAD_PARAMETER);
    }
}

#[test]
fn bind_and_release_tex_image_bad_match() {
    for release in [false, true] {
        let call = |e: &mut Egl, dpy: usize, surface: usize, buffer: EGLint| {
            if release {
                e.drv.release_tex_image(dpy, surface, buffer)
            } else {
                e.drv.bind_tex_image(dpy, surface, buffer)
            }
        };
        display_errors_first(|e, dpy| call(e, dpy, 0, EGL_BACK_BUFFER) == T);
        let mut e = Egl::init();
        let c = e.context();
        let s = e.pbuffer(4, 4);
        assert_eq!(call(&mut e, DISPLAY, NO_HANDLE, EGL_BACK_BUFFER), F);
        assert_eq!(error(), EGL_BAD_SURFACE);
        // §3.6.1, §3.6.2: EGL_TEXTURE_FORMAT is EGL_NO_TEXTURE on every
        // surface (the config binds to no texture), current or not.
        assert_eq!(call(&mut e, DISPLAY, s, EGL_BACK_BUFFER), F);
        assert_eq!(error(), EGL_BAD_MATCH);
        assert_eq!(e.make_current(s, c), T);
        let calls = e.dev.calls();
        assert_eq!(call(&mut e, DISPLAY, s, EGL_BACK_BUFFER), F);
        assert_eq!(error(), EGL_BAD_MATCH);
        assert_eq!(call(&mut e, DISPLAY, s, EGL_SINGLE_BUFFER), F);
        assert_eq!(error(), EGL_BAD_MATCH);
        assert_eq!(e.dev.calls(), calls, "no implicit flush on failure");
    }
}

#[test]
fn copy_buffers_bad_native_pixmap() {
    display_errors_first(|e, dpy| e.drv.copy_buffers(dpy, 0) == T);
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.drv.copy_buffers(DISPLAY, NO_HANDLE), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    // §3.10.4: the surface must be the current draw surface.
    assert_eq!(e.drv.copy_buffers(DISPLAY, s), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    assert_eq!(e.make_current(s, c), T);
    let calls = e.dev.calls();
    // §3.10.4: the implementation supports no native pixmaps.
    assert_eq!(e.drv.copy_buffers(DISPLAY, s), F);
    assert_eq!(error(), EGL_BAD_NATIVE_PIXMAP);
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn surface_attrib_follows_3_5_6() {
    display_errors_first(|e, dpy| e.drv.surface_attrib(dpy, 0, EGL_MIPMAP_LEVEL, 0) == T);
    let mut e = Egl::init();
    let s = e.pbuffer(4, 4);
    let calls = e.dev.calls();
    let query = |e: &mut Egl, attribute| {
        let mut v = 0;
        assert_eq!(e.drv.query_surface(DISPLAY, s, attribute, Some(&mut v)), T);
        v
    };
    assert_eq!(e.drv.surface_attrib(DISPLAY, NO_HANDLE, EGL_MIPMAP_LEVEL, 0), F);
    assert_eq!(error(), EGL_BAD_SURFACE);
    // EGL_MIPMAP_LEVEL may be set, with no effect without a texture
    // format; out-of-range levels are not an error.
    assert_eq!(query(&mut e, EGL_MIPMAP_LEVEL), 0);
    for level in [3, -2, 0] {
        assert_eq!(e.drv.surface_attrib(DISPLAY, s, EGL_MIPMAP_LEVEL, level), T);
        assert_eq!((error(), query(&mut e, EGL_MIPMAP_LEVEL)), (EGL_SUCCESS, level));
    }
    // The config has no EGL_MULTISAMPLE_RESOLVE_BOX_BIT.
    assert_eq!(query(&mut e, EGL_MULTISAMPLE_RESOLVE), EGL_MULTISAMPLE_RESOLVE_DEFAULT);
    assert_eq!(e.drv.surface_attrib(DISPLAY, s, EGL_MULTISAMPLE_RESOLVE, EGL_MULTISAMPLE_RESOLVE_BOX), F);
    assert_eq!(error(), EGL_BAD_MATCH);
    assert_eq!(e.drv.surface_attrib(DISPLAY, s, EGL_MULTISAMPLE_RESOLVE, EGL_MULTISAMPLE_RESOLVE_DEFAULT), T);
    assert_eq!(query(&mut e, EGL_MULTISAMPLE_RESOLVE), EGL_MULTISAMPLE_RESOLVE_DEFAULT);
    // Ruling S9: every config has EGL_SWAP_BEHAVIOR_PRESERVED_BIT (a
    // pbuffer keeps its contents), so either behavior may be set.
    assert_eq!(query(&mut e, EGL_SWAP_BEHAVIOR), EGL_BUFFER_PRESERVED);
    assert_eq!(e.drv.surface_attrib(DISPLAY, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_DESTROYED), T);
    assert_eq!((error(), query(&mut e, EGL_SWAP_BEHAVIOR)), (EGL_SUCCESS, EGL_BUFFER_DESTROYED));
    assert_eq!(e.drv.surface_attrib(DISPLAY, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED), T);
    assert_eq!((error(), query(&mut e, EGL_SWAP_BEHAVIOR)), (EGL_SUCCESS, EGL_BUFFER_PRESERVED));
    assert_eq!(e.drv.surface_attrib(DISPLAY, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_DESTROYED), T);
    // An unrecognized value, and an attribute that cannot be set.
    for (attribute, value) in [
        (EGL_SWAP_BEHAVIOR, EGL_NONE),
        (EGL_MULTISAMPLE_RESOLVE, EGL_BUFFER_DESTROYED),
        (EGL_WIDTH, 8),
        (EGL_RENDER_BUFFER, EGL_BACK_BUFFER),
    ] {
        assert_eq!(e.drv.surface_attrib(DISPLAY, s, attribute, value), F);
        assert_eq!(error(), EGL_BAD_ATTRIBUTE, "{attribute:#x}");
    }
    assert_eq!(query(&mut e, EGL_SWAP_BEHAVIOR), EGL_BUFFER_DESTROYED, "a failed call changes nothing");
    assert_eq!(e.dev.calls(), calls);
}

#[test]
fn wait_gl_is_wait_client_for_opengl_es() {
    let mut e = Egl::init();
    assert_eq!(e.drv.wait_gl(&mut e.dev), T, "no current context");
    assert_eq!(error(), EGL_SUCCESS);
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.make_current(s, c), T);
    // Queued work is submitted, never waited for.
    assert_eq!(e.drv.wait_gl(&mut e.dev), T);
    assert_eq!(e.submits().len(), 1);
    assert!(!e.dev.log().iter().any(is_context_wait));
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s), T);
    assert_eq!(e.drv.wait_gl(&mut e.dev), F);
    assert_eq!(error(), EGL_BAD_CURRENT_SURFACE);
    assert_eq!(thread::query_api(), EGL_OPENGL_ES_API as EGLenum, "the bound API is unchanged");
}

#[test]
fn wait_native_has_no_native_rendering_to_wait_for() {
    let mut e = Egl::init();
    let c = e.context();
    let s = e.pbuffer(4, 4);
    assert_eq!(e.drv.wait_native(EGL_CORE_NATIVE_ENGINE), T, "no current context");
    assert_eq!(e.make_current(s, c), T);
    let calls = e.dev.calls();
    assert_eq!(e.drv.wait_native(EGL_CORE_NATIVE_ENGINE), T);
    assert_eq!(error(), EGL_SUCCESS);
    assert_eq!(e.dev.calls(), calls, "nothing to wait for and nothing to flush");
    // §3.8: only EGL_CORE_NATIVE_ENGINE is a recognized marking engine.
    assert_eq!(e.drv.wait_native(0x1234), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(e.drv.destroy_surface(&mut e.dev, DISPLAY, s), T);
    assert_eq!(e.drv.wait_native(EGL_CORE_NATIVE_ENGINE), F);
    assert_eq!(error(), EGL_BAD_CURRENT_SURFACE);
}

// ---- Sync objects (slice 5 Task 5, ruling G8) ----

impl crate::gles::Gpu for Egl {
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

const ETIME: i32 = -62;

impl Egl {
    /// A current context on a 4x4 pbuffer, its kgpu context id.
    fn current(&mut self) -> u32 {
        let (c, s) = (self.context(), self.pbuffer(4, 4));
        assert_eq!(self.make_current(s, c), T);
        self.drv.live_context(DISPLAY, c).unwrap().kgpu
    }

    fn sync(&mut self, kind: EGLint, attribs: &[EGLAttrib]) -> usize {
        self.drv.create_sync(&mut self.dev, DISPLAY, kind as EGLenum, attribs)
    }

    fn status(&mut self, sync: usize) -> EGLAttrib {
        let mut v = 0;
        assert_eq!(self.drv.get_sync_attrib(&mut self.dev, DISPLAY, sync, EGL_SYNC_STATUS, Some(&mut v)), T);
        v
    }

    /// Queue a clear on the current context.
    fn clear(&mut self) {
        crate::gles::clear(self, crate::gles::GL_COLOR_BUFFER_BIT);
    }
}

#[test]
fn fence_sync_flushes_and_records_seqno() {
    let mut e = Egl::init();
    let kgpu = e.current();
    e.clear();
    let before = e.dev.log().len();
    let sync = e.sync(EGL_SYNC_FENCE, &[EGL_NONE as EGLAttrib]);
    assert_ne!(sync, NO_HANDLE, "error {:#x}", error());
    // The queued clear is submitted (EGL 1.5 §3.8.1: glFlush semantics).
    let submitted: Vec<&Call> = e.dev.log()[before..].iter().collect();
    assert!(matches!(submitted[..], [Call::Submit { context, .. }] if *context == kgpu), "{submitted:?}");
    let seqno = e.dev.log().iter().filter(|c| matches!(c, Call::Submit { .. })).count() as u64;
    // Created unsignaled, of type fence, on the prior-commands condition.
    let mut v = 0;
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, sync, EGL_SYNC_TYPE, Some(&mut v)), T);
    assert_eq!(v, EGL_SYNC_FENCE as EGLAttrib);
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, sync, EGL_SYNC_CONDITION, Some(&mut v)), T);
    assert_eq!(v, EGL_SYNC_PRIOR_COMMANDS_COMPLETE as EGLAttrib);
    e.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(e.status(sync), EGL_UNSIGNALED as EGLAttrib);
    assert_eq!(e.dev.log().last(), Some(&Call::Wait { context: kgpu, seqno, timeout_ns: 0 }));
    // Nothing queued: the sync is that same last submission, and nothing
    // more is submitted.
    let calls = e.dev.calls();
    let again = e.sync(EGL_SYNC_FENCE, &[]);
    assert_eq!(e.dev.calls(), calls);
    e.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(e.status(again), EGL_UNSIGNALED as EGLAttrib);
    assert_eq!(e.dev.log().last(), Some(&Call::Wait { context: kgpu, seqno, timeout_ns: 0 }));
    // Errors: no current context, an unsupported type, a bad attribute.
    assert_eq!(e.release(), T);
    assert_eq!(e.sync(EGL_SYNC_FENCE, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_MATCH);
    e.current();
    for kind in [EGL_SYNC_REUSABLE_KHR, EGL_SYNC_CL_EVENT, 0] {
        assert_eq!(e.sync(kind, &[]), NO_HANDLE);
        assert_eq!(error(), EGL_BAD_PARAMETER);
    }
    assert_eq!(e.sync(EGL_SYNC_FENCE, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, -1]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    // A context that never submitted (surfaceless, nothing queued) has
    // nothing to wait for.
    let mut fresh = Egl::init();
    let c = fresh.context();
    assert_eq!(fresh.make_current(NO_HANDLE, c), T);
    let calls = fresh.dev.calls();
    let sync = fresh.sync(EGL_SYNC_FENCE, &[]);
    assert_eq!(fresh.status(sync), EGL_SIGNALED as EGLAttrib);
    assert_eq!(fresh.dev.calls(), calls);
    assert_eq!(fresh.drv.destroy_sync(&mut fresh.dev, DISPLAY, sync), T);
    assert_eq!(fresh.drv.destroy_sync(&mut fresh.dev, DISPLAY, sync), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
}

#[test]
fn client_wait_timeout_and_satisfied() {
    let mut e = Egl::init();
    let kgpu = e.current();
    e.clear();
    let sync = e.sync(EGL_SYNC_FENCE, &[]);
    let seqno = 2;
    // The time runs out: EGL_TIMEOUT_EXPIRED, still unsignaled.
    e.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, sync, 0, 1_000_000), EGL_TIMEOUT_EXPIRED);
    assert_eq!(e.dev.log().last(), Some(&Call::Wait { context: kgpu, seqno, timeout_ns: 1_000_000 }));
    // EGL_FOREVER waits with no limit.
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, sync, 0, sync::EGL_FOREVER), EGL_CONDITION_SATISFIED);
    assert_eq!(e.dev.log().last(), Some(&Call::Wait { context: kgpu, seqno, timeout_ns: -1 }));
    assert_eq!(error(), EGL_SUCCESS);
    // Satisfied from now on, from the model.
    let calls = e.dev.calls();
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, sync, 0, 0), EGL_CONDITION_SATISFIED);
    assert_eq!(e.dev.calls(), calls);
    // EGL_SYNC_FLUSH_COMMANDS_BIT submits the current context's queue first.
    e.clear();
    let late = e.sync(EGL_SYNC_FENCE, &[]);
    e.clear();
    let before = e.dev.log().len();
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, late, EGL_SYNC_FLUSH_COMMANDS_BIT, 5), EGL_CONDITION_SATISFIED);
    assert!(matches!(e.dev.log()[before], Call::Submit { .. }));
    assert!(matches!(e.dev.log()[before + 1], Call::Wait { timeout_ns: 5, .. }));
    // A lost context: the loss diagnostic once, and the waiter is
    // released, not hung.
    diags();
    e.clear();
    let lost = e.sync(EGL_SYNC_FENCE, &[]);
    e.dev.set_status(kgpu, -5, crate::kgpu::KGPU_RESET_UNKNOWN);
    e.dev.fail_next(FakeOp::Wait, -5);
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, lost, 0, sync::EGL_FOREVER), EGL_CONDITION_SATISFIED);
    assert_eq!(e.status(lost), EGL_SIGNALED as EGLAttrib);
    assert_eq!(diags(), ["kandelo-gl: eglClientWaitSync: GPU context lost: EIO (renderer lost or device reset)\n"]);
    // A bad handle.
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, 0x40, 0, 0), EGL_FALSE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
}

#[test]
fn client_wait_blocks_only_the_calling_thread() {
    // The wait runs with the driver lock released: another thread's EGL
    // or GL call proceeds while one thread waits with a timeout. The fake
    // device records whether the lock was held at each wait, so a wait
    // made inside `locked` fails this test (Task 5 review I1), and the
    // hooks count their calls, so a wait that bypasses them does too.
    use crate::kgpu::DRIVER_LOCK_HELD;
    struct Shared<'a>(&'a Mutex<Egl>, usize);
    impl crate::gles::Gpu for Shared<'_> {
        type Dev = FakeDevice;
        fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
            let mut e = self.0.lock().unwrap();
            let e = &mut *e;
            DRIVER_LOCK_HELD.with(|held| held.set(true));
            let out = f(&mut e.drv, &mut e.dev);
            DRIVER_LOCK_HELD.with(|held| held.set(false));
            out
        }
        fn wait(&mut self, _: u32, _: u64) -> core::result::Result<(), i32> {
            unreachable!()
        }
        fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> core::result::Result<(), i32> {
            self.1 += 1;
            // Another thread can take the driver lock during the wait.
            let other = std::thread::scope(|scope| scope.spawn(|| self.0.lock().map(|_| ()).is_ok()).join().unwrap());
            assert!(other, "the driver lock is free during the wait");
            self.0.lock().unwrap().dev.wait(kgpu, seqno, timeout_ns)
        }
        fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> core::result::Result<(), i32> {
            self.1 += 1;
            let other = std::thread::scope(|scope| scope.spawn(|| self.0.lock().map(|_| ()).is_ok()).join().unwrap());
            assert!(other, "the driver lock is free during the wait");
            self.0.lock().unwrap().dev.fd_wait(fd, timeout_ns)
        }
        fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
            f(&mut self.0.lock().unwrap().dev)
        }
    }
    let mut e = Egl::init();
    e.current();
    e.clear();
    let sync = e.sync(EGL_SYNC_FENCE, &[]);
    let imported = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, 7]);
    let before = e.dev.waits_under_lock.len();
    let shared = Mutex::new(e);
    let mut gpu = Shared(&shared, 0);
    assert_eq!(sync::client_wait_sync(&mut gpu, DISPLAY, sync, 0, 1_000), EGL_CONDITION_SATISFIED);
    assert_eq!(sync::client_wait_sync(&mut gpu, DISPLAY, imported, 0, 1_000), EGL_CONDITION_SATISFIED);
    assert_eq!(gpu.1, 2, "both waits went through the unlocked hooks");
    assert_eq!(shared.lock().unwrap().dev.waits_under_lock[before..], [false, false]);
}

#[test]
fn imported_fd_must_be_a_sync_file() {
    // Task 5 review M3: an fd that answers no SYNC_IOC_FILE_INFO is
    // refused at import, as Mesa refuses it.
    let mut e = Egl::init();
    e.current();
    e.dev.non_sync_fds.push(9);
    let refused = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, 9]);
    assert_eq!(refused, NO_HANDLE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    let accepted = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, 7]);
    assert_ne!(accepted, NO_HANDLE);
}

#[test]
fn zero_timeout_client_wait_never_blocks() {
    // Task 5 review M4: EGL_SYNC_FLUSH_COMMANDS_BIT with a zero timeout
    // flushes, but the submission throttle that flush arms must not wait.
    let mut e = Egl::init();
    e.current();
    let r = crate::egl::current().unwrap().1;
    let mut sync = NO_HANDLE;
    for _ in 0..crate::gles::cmdbuf::RECLAIM_AT + 2 {
        e.clear();
        sync = e.sync(EGL_SYNC_FENCE, &[]);
    }
    e.clear();
    let held = e.drv.context_mut(r).unwrap().cmds.in_flight();
    assert!(held + 1 >= crate::gles::cmdbuf::RECLAIM_AT, "the next flush arms the throttle ({held} held)");
    e.dev.fail_next(FakeOp::Wait, ETIME);
    let before = e.dev.log().len();
    assert_eq!(sync::client_wait_sync(&mut e, DISPLAY, sync, EGL_SYNC_FLUSH_COMMANDS_BIT, 0), EGL_TIMEOUT_EXPIRED);
    let blocking: Vec<&Call> = e.dev.log()[before..].iter()
        .filter(|c| matches!(c, Call::Wait { timeout_ns, .. } if *timeout_ns != 0)).collect();
    assert!(blocking.is_empty(), "{blocking:?}");
    assert!(e.dev.log()[before..].iter().any(|c| matches!(c, Call::Submit { .. })), "it flushed");
}

#[test]
fn dup_native_fence_fd_exports_once() {
    let mut e = Egl::init();
    let kgpu = e.current();
    e.clear();
    let sync = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, -1]);
    assert_ne!(sync, NO_HANDLE, "error {:#x}", error());
    let exports = |e: &Egl| e.dev.log().iter().filter(|c| matches!(c, Call::FenceExport { .. })).count();
    assert_eq!(exports(&e), 1);
    assert!(e.dev.log().contains(&Call::FenceExport { context: kgpu, seqno: 2 }));
    let a = e.drv.dup_native_fence_fd(&mut e.dev, DISPLAY, sync);
    let b = e.drv.dup_native_fence_fd(&mut e.dev, DISPLAY, sync);
    assert!(a >= 0 && b >= 0 && a != b);
    assert_eq!(exports(&e), 1, "one export, then dups");
    let exported = e.dev.open_fds()[0];
    assert_eq!(e.dev.log().iter().filter(|c| **c == Call::FdDup { fd: exported }).count(), 2);
    // Without an fd it is a prior-commands sync on the kgpu point.
    let mut v = 0;
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, sync, EGL_SYNC_CONDITION, Some(&mut v)), T);
    assert_eq!(v, EGL_SYNC_PRIOR_COMMANDS_COMPLETE as EGLAttrib);
    // A plain fence sync has no native fence.
    let fence = e.sync(EGL_SYNC_FENCE, &[]);
    assert_eq!(e.drv.dup_native_fence_fd(&mut e.dev, DISPLAY, fence), EGL_NO_NATIVE_FENCE_FD_ANDROID);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    // An imported fd: the sync owns it, polls it, dups it, and closes it
    // when destroyed.
    let imported = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, 42]);
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, imported, EGL_SYNC_CONDITION, Some(&mut v)), T);
    assert_eq!(v, EGL_SYNC_NATIVE_FENCE_SIGNALED_ANDROID as EGLAttrib);
    e.dev.fail_next(FakeOp::FdWait, ETIME);
    assert_eq!(e.status(imported), EGL_UNSIGNALED as EGLAttrib);
    assert_eq!(e.dev.log().last(), Some(&Call::FdWait { fd: 42, timeout_ns: 0 }));
    assert!(e.drv.dup_native_fence_fd(&mut e.dev, DISPLAY, imported) >= 0);
    assert_eq!(e.dev.log().last(), Some(&Call::FdDup { fd: 42 }));
    assert_eq!(e.drv.destroy_sync(&mut e.dev, DISPLAY, imported), T);
    assert_eq!(e.dev.log().last(), Some(&Call::FdClose { fd: 42 }));
    // Destroying the exporting sync closes its export; the dups are the
    // program's.
    assert_eq!(e.drv.destroy_sync(&mut e.dev, DISPLAY, sync), T);
    assert_eq!(e.dev.log().last(), Some(&Call::FdClose { fd: exported }));
    // A failed export fails the creation.
    diags();
    e.clear();
    e.dev.fail_next(FakeOp::FenceExport, -24);
    assert_eq!(e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_ALLOC);
    assert_eq!(diags(), ["kandelo-gl: eglCreateSync: kgpu fence export failed: EMFILE\n"]);
}

#[test]
fn wait_sync_on_kgpu_fence_makes_no_wait() {
    let mut e = Egl::init();
    e.current();
    e.clear();
    let sync = e.sync(EGL_SYNC_FENCE, &[]);
    let native = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[]);
    // Ring order: later work of any kgpu context follows the sync's
    // submission in the one device FIFO.
    let calls = e.dev.calls();
    assert_eq!(sync::wait_sync(&mut e, DISPLAY, sync, 0), T);
    assert_eq!(sync::wait_sync(&mut e, DISPLAY, native, 0), T);
    assert_eq!(e.dev.calls(), calls);
    // An imported sync_file is waited for on the CPU, without limit.
    let imported = e.sync(EGL_SYNC_NATIVE_FENCE_ANDROID, &[EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EGLAttrib, 9]);
    assert_eq!(sync::wait_sync(&mut e, DISPLAY, imported, 0), T);
    assert_eq!(e.dev.log().last(), Some(&Call::FdWait { fd: 9, timeout_ns: -1 }));
    let calls = e.dev.calls();
    assert_eq!(sync::wait_sync(&mut e, DISPLAY, imported, 0), T, "signaled: no second wait");
    assert_eq!(e.dev.calls(), calls);
    // Flags must be 0, and a current context is needed.
    assert_eq!(sync::wait_sync(&mut e, DISPLAY, sync, 1), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(e.release(), T);
    assert_eq!(sync::wait_sync(&mut e, DISPLAY, sync, 0), F);
    assert_eq!(error(), EGL_BAD_MATCH);
}

#[test]
fn get_sync_attrib_signaled_is_cached() {
    let mut e = Egl::init();
    let kgpu = e.current();
    e.clear();
    let sync = e.sync(EGL_SYNC_FENCE, &[]);
    // Unsignaled: each status query is one zero-timeout poll.
    for _ in 0..2 {
        e.dev.fail_next(FakeOp::Wait, ETIME);
        let calls = e.dev.calls();
        assert_eq!(e.status(sync), EGL_UNSIGNALED as EGLAttrib);
        assert_eq!(e.dev.calls(), calls + 1);
    }
    assert_eq!(e.status(sync), EGL_SIGNALED as EGLAttrib);
    assert_eq!(e.dev.log().last(), Some(&Call::Wait { context: kgpu, seqno: 2, timeout_ns: 0 }));
    // Seen signaled: no kgpu call from now on.
    let calls = e.dev.calls();
    for _ in 0..3 {
        assert_eq!(e.status(sync), EGL_SIGNALED as EGLAttrib);
    }
    assert_eq!(e.dev.calls(), calls);
    // A destroyed kgpu context's work has all retired (Ruling S13).
    e.clear();
    let gone = e.sync(EGL_SYNC_FENCE, &[]);
    e.dev.fail_next(FakeOp::Wait, -2);
    assert_eq!(e.status(gone), EGL_SIGNALED as EGLAttrib);
    // Errors: an unknown attribute, a NULL value, a bad handle.
    let mut v = 0;
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, sync, EGL_WIDTH, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, sync, EGL_SYNC_TYPE, None), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, 0x40, EGL_SYNC_TYPE, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    // eglTerminate destroys every sync.
    assert_eq!(e.drv.terminate(&mut e.dev, DISPLAY), T);
    assert_eq!(e.drv.initialize(&mut e.dev, DISPLAY, None, None), T);
    assert_eq!(e.drv.get_sync_attrib(&mut e.dev, DISPLAY, sync, EGL_SYNC_TYPE, Some(&mut v)), F);
    assert_eq!(error(), EGL_BAD_PARAMETER);
}

#[test]
fn create_sync_unknown_type_error_follows_the_entry() {
    // EGL 1.5 §3.8.1: eglCreateSync with an unsupported type is
    // EGL_BAD_PARAMETER; EGL_KHR_fence_sync: eglCreateSyncKHR's is
    // EGL_BAD_ATTRIBUTE (dEQP-EGL fence_sync.invalid.create_invalid_type).
    let mut e = Egl::init();
    e.current();
    assert_eq!(e.drv.create_sync(&mut e.dev, DISPLAY, EGL_NONE as EGLenum, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    assert_eq!(e.drv.create_sync_khr(&mut e.dev, DISPLAY, EGL_NONE as EGLenum, &[]), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
}

/// The blocking kgpu waits (`timeout_ns` other than zero) logged since
/// `from`, by kgpu context.
fn blocking_waits(e: &Egl, from: usize) -> Vec<u32> {
    e.dev.log()[from..]
        .iter()
        .filter_map(|c| match *c {
            Call::Wait { context, timeout_ns, .. } if timeout_ns != 0 => Some(context),
            _ => None,
        })
        .collect()
}

/// Brings the calling thread's current context to `RECLAIM_AT` held
/// submissions, without waiting, and drops any throttle that armed.
fn fill_to_the_throttle(e: &mut Egl) {
    let r = crate::egl::current().unwrap().1;
    for _ in 0..crate::gles::cmdbuf::RECLAIM_AT {
        e.clear();
        e.sync(EGL_SYNC_FENCE, &[]);
    }
    let cmds = &mut e.drv.context_mut(r).unwrap().cmds;
    let _ = cmds.take_throttle();
    assert!(cmds.in_flight() >= crate::gles::cmdbuf::RECLAIM_AT);
}

/// Runs `f` on a second thread whose current context is a fresh one on a
/// 4x4 pbuffer, and answers the blocking waits it made, by kgpu context.
fn on_another_thread(shared: &Arc<Mutex<Egl>>, f: impl FnOnce(&mut Egl) + Send) -> Vec<u32> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut guard = shared.lock().unwrap();
                let e = &mut *guard;
                e.current();
                let from = e.dev.log().len();
                f(e);
                let waits = blocking_waits(e, from);
                assert_eq!(e.release(), T);
                waits
            })
            .join()
            .unwrap()
    })
}

#[test]
fn a_zero_timeout_client_wait_throttle_waits_only_on_its_own_thread() {
    // Slice review M1: the throttle a zero-timeout eglClientWaitSync's
    // flush arms is not waited by another thread's unrelated call; the
    // flushing context's own next call waits for it (F15's bound).
    let shared = Arc::new(Mutex::new(Egl::init()));
    let a = {
        let mut e = shared.lock().unwrap();
        let a = e.current();
        fill_to_the_throttle(&mut e);
        e.clear();
        let sync = e.sync(EGL_SYNC_FENCE, &[]);
        let r = crate::egl::current().unwrap().1;
        let _ = e.drv.context_mut(r).unwrap().cmds.take_throttle();
        e.clear();
        e.dev.fail_next(FakeOp::Wait, ETIME);
        assert_eq!(sync::client_wait_sync(&mut *e, DISPLAY, sync, EGL_SYNC_FLUSH_COMMANDS_BIT, 0), EGL_TIMEOUT_EXPIRED);
        a
    };
    let waits = on_another_thread(&shared, |e| {
        e.clear();
        assert_eq!(crate::gles::get_error(e), crate::gles::GL_NO_ERROR);
    });
    assert_eq!(waits, Vec::<u32>::new(), "another thread waited on context {a}'s backlog");
    let mut e = shared.lock().unwrap();
    let from = e.dev.log().len();
    assert_eq!(crate::gles::get_error(&mut *e), crate::gles::GL_NO_ERROR);
    assert_eq!(blocking_waits(&e, from), vec![a], "the flushing context's next call waits");
}

#[test]
fn an_exporters_throttle_waits_only_on_its_own_thread() {
    // Slice review M1: importing a GL-object image flushes the exporting
    // context; the throttle that flush arms is the exporter's, waited by
    // its own thread's next call, not by the importing thread.
    use crate::gles::{GL_RGBA, GL_TEXTURE_2D, GL_UNSIGNED_BYTE, GLint};
    let shared = Arc::new(Mutex::new(Egl::init()));
    let (a, image) = {
        let mut guard = shared.lock().unwrap();
        let e = &mut *guard;
        let a = e.current();
        let r = crate::egl::current().unwrap().1;
        let mut name = 0;
        unsafe { crate::gles::texture::gen_textures(e, 1, &mut name) };
        crate::gles::call(e, |drv, _| drv.context_mut(r).unwrap().gl.bind_texture(GL_TEXTURE_2D, name));
        unsafe {
            crate::gles::texture::tex_image_2d(
                e, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null(),
            )
        };
        let attribs = [EGL_NONE as EGLAttrib];
        let image = e.drv.create_image(&mut e.dev, DISPLAY, r.handle, image::EGL_GL_TEXTURE_2D as u32, name as usize, &attribs);
        assert_ne!(image, NO_HANDLE);
        fill_to_the_throttle(e);
        e.clear();
        (a, image)
    };
    let waits = on_another_thread(&shared, |e| {
        let r = crate::egl::current().unwrap().1;
        let mut name = 0;
        unsafe { crate::gles::texture::gen_textures(e, 1, &mut name) };
        crate::gles::call(e, |drv, _| drv.context_mut(r).unwrap().gl.bind_texture(GL_TEXTURE_2D, name));
        let from = e.dev.log().len();
        crate::gles::texture::egl_image_target(e, GL_TEXTURE_2D, image, false);
        assert!(
            e.dev.log()[from..].iter().any(|c| matches!(c, Call::Submit { commands, .. }
                if commands.iter().any(|c| matches!(c, Command::ImageExport { .. })))),
            "the exporter flushed"
        );
        assert_eq!(crate::gles::get_error(e), crate::gles::GL_NO_ERROR);
    });
    assert_eq!(waits, Vec::<u32>::new(), "the importing thread waited on context {a}'s backlog");
    let mut e = shared.lock().unwrap();
    let from = e.dev.log().len();
    assert_eq!(crate::gles::get_error(&mut *e), crate::gles::GL_NO_ERROR);
    assert_eq!(blocking_waits(&e, from), vec![a], "the exporter's next call waits");
}

#[test]
fn platform_base_ext_entry_points() {
    // EGL_EXT_platform_base is a client extension: listed before any
    // display exists, so wlroots can test for it first.
    let mut e = Egl::new();
    let client = e.drv.query_string(NO_HANDLE, EGL_EXTENSIONS).unwrap().to_str().unwrap();
    assert!(client.split(' ').any(|x| x == "EGL_EXT_platform_base"), "{client}");
    // eglGetProcAddress finds each of its three entry points, and each is
    // the exported function.
    let names: [(&str, usize); 3] = [
        ("eglGetPlatformDisplayEXT", entry::eglGetPlatformDisplayEXT as *const () as usize),
        ("eglCreatePlatformWindowSurfaceEXT", entry::eglCreatePlatformWindowSurfaceEXT as *const () as usize),
        ("eglCreatePlatformPixmapSurfaceEXT", entry::eglCreatePlatformPixmapSurfaceEXT as *const () as usize),
    ];
    for (name, addr) in names {
        assert_eq!(get_proc_address(name.as_bytes()).map(|p| p as usize), Some(addr), "{name}");
    }
    // The EGLint attribute list becomes the core form's EGLAttrib list,
    // sign-extended, so the EXT form names the same display as the core
    // call: wlroots passes {EGL_NONE} (egl.c:384-398).
    assert_eq!(entry::widen_attribs(&[]), Vec::<EGLAttrib>::new());
    assert_eq!(entry::widen_attribs(&[EGL_WIDTH, -1]), vec![EGL_WIDTH as EGLAttrib, -1]);
    let surfaceless = EGL_PLATFORM_SURFACELESS_MESA as EGLenum;
    let core = e.drv.get_platform_display(&mut e.dev, surfaceless, NO_HANDLE, &[]);
    let ext = e.drv.get_platform_display(&mut e.dev, surfaceless, NO_HANDLE, &entry::widen_attribs(&[]));
    assert_eq!((core, ext), (DISPLAY, DISPLAY));
    // An attribute the platform does not define is EGL_BAD_ATTRIBUTE in
    // either form.
    let bad = entry::widen_attribs(&[EGL_WIDTH, 1]);
    assert_eq!(e.drv.get_platform_display(&mut e.dev, surfaceless, NO_HANDLE, &bad), NO_HANDLE);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
}

#[test]
fn platform_base_ext_entry_point_bodies() {
    // The exported bodies, over the process's driver (review M2): each
    // walks its EGLint attribute list to EGL_NONE and hands it on. The
    // surfaceless platform needs no device, so this runs natively; no
    // test initializes the process's surfaceless display, so it stays
    // uninitialized here.
    let surfaceless = EGL_PLATFORM_SURFACELESS_MESA as EGLenum;
    let null = core::ptr::null_mut();
    let none = [EGL_NONE, EGL_WIDTH];
    let display = unsafe { entry::eglGetPlatformDisplayEXT(surfaceless, null, none.as_ptr()) };
    assert_eq!(display as usize, DISPLAY, "{{EGL_NONE}}, wlroots' list, is empty");
    assert_eq!(error(), EGL_SUCCESS);
    assert_eq!(unsafe { entry::eglGetPlatformDisplayEXT(surfaceless, null, core::ptr::null()) } as usize, DISPLAY);
    // Slice 7 Task 2 review M4: the walk stops at the EGLint EGL_NONE
    // whatever follows it. A walk at EGLAttrib width would read the word
    // after EGL_NONE into the first attribute natively (64-bit EGLAttrib);
    // a non-zero word there makes such a walk fail every time.
    let garbage_after = [EGL_NONE, 0xdead_beef_u32 as EGLint];
    assert_eq!(unsafe { entry::eglGetPlatformDisplayEXT(surfaceless, null, garbage_after.as_ptr()) } as usize, DISPLAY);
    assert_eq!(error(), EGL_SUCCESS);
    // An attribute before EGL_NONE is read as one EGLint pair: the
    // platform defines none, so it is EGL_BAD_ATTRIBUTE.
    let one = [EGL_WIDTH, 1, EGL_NONE];
    assert_eq!(unsafe { entry::eglGetPlatformDisplayEXT(surfaceless, null, one.as_ptr()) } as usize, NO_HANDLE);
    assert_eq!(error(), EGL_BAD_ATTRIBUTE);
    // A platform EGL does not know is EGL_BAD_PARAMETER.
    assert_eq!(unsafe { entry::eglGetPlatformDisplayEXT(0x1234, null, none.as_ptr()) } as usize, NO_HANDLE);
    assert_eq!(error(), EGL_BAD_PARAMETER);
    // The surface forms reach the driver with their EGLint lists: on the
    // uninitialized display both are EGL_NOT_INITIALIZED, and on a handle
    // that is no display EGL_BAD_DISPLAY, before anything else.
    let dpy = DISPLAY as *mut core::ffi::c_void;
    let window = unsafe { entry::eglCreatePlatformWindowSurfaceEXT(dpy, null, null, one.as_ptr()) };
    assert!(window.is_null());
    assert_eq!(error(), EGL_NOT_INITIALIZED);
    assert!(entry::eglCreatePlatformPixmapSurfaceEXT(dpy, null, null, one.as_ptr()).is_null());
    assert_eq!(error(), EGL_NOT_INITIALIZED);
    let bad = 7usize as *mut core::ffi::c_void;
    assert!(unsafe { entry::eglCreatePlatformWindowSurfaceEXT(bad, null, null, none.as_ptr()) }.is_null());
    assert_eq!(error(), EGL_BAD_DISPLAY);
}
