//! EGLImages of dma-bufs and their GL siblings over `FakeDevice` (Rust GPU
//! slice 5 Task 7, ruling G9, review I4): the driver's own DRM file, the
//! refcounted GEM handles, and the BOs each submission lists.

use super::tests::{Gl, diags};
use super::texture::egl_image_target;
use super::*;
use crate::egl::image::{
    EGL_DMA_BUF_PLANE0_FD_EXT, EGL_DMA_BUF_PLANE0_OFFSET_EXT, EGL_DMA_BUF_PLANE0_PITCH_EXT, EGL_LINUX_DMA_BUF_EXT,
    EGL_LINUX_DRM_FOURCC_EXT,
};
use crate::egl::{self, DISPLAY, EGLAttrib, NO_HANDLE};
use crate::kgpu::{Call, KGPU_ACCESS_READ};
use std::vec::Vec;
use wasm_posix_shared::kgpu::KGPU_ACCESS_BO;

const ARGB8888: u32 = 0x3432_5241;
const XRGB8888: u32 = 0x3432_5258;

/// `eglCreateImage` of a 64x64 dma-buf `fd` of `fourcc`.
pub(super) fn create(g: &mut Gl, fd: i32, fourcc: u32) -> usize {
    create_sized(g, fd, fourcc, 64, 64, 256)
}

/// `eglCreateImage` of dma-buf `fd` claiming `width` x `height` at `pitch`.
fn create_sized(g: &mut Gl, fd: i32, fourcc: u32, width: EGLAttrib, height: EGLAttrib, pitch: EGLAttrib) -> usize {
    let attribs: [EGLAttrib; 13] = [
        egl::EGL_WIDTH as EGLAttrib, width, egl::EGL_HEIGHT as EGLAttrib, height,
        EGL_LINUX_DRM_FOURCC_EXT as EGLAttrib, fourcc as EGLAttrib,
        EGL_DMA_BUF_PLANE0_FD_EXT as EGLAttrib, fd as EGLAttrib,
        EGL_DMA_BUF_PLANE0_OFFSET_EXT as EGLAttrib, 0,
        EGL_DMA_BUF_PLANE0_PITCH_EXT as EGLAttrib, pitch,
        egl::EGL_NONE as EGLAttrib,
    ];
    g.drv.create_image(&mut g.dev, DISPLAY, NO_HANDLE, EGL_LINUX_DMA_BUF_EXT as u32, 0, &attribs)
}

fn texture(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(GL_TEXTURE_2D, name)).unwrap();
    name
}

fn closes(g: &Gl) -> Vec<u32> {
    g.dev.log().iter().filter_map(|c| match *c { Call::GemClose { handle, .. } => Some(handle), _ => None }).collect()
}

/// The BO entries of the last context submission: (fd, handle, access).
pub(super) fn listed(g: &Gl) -> Vec<(i32, u32, u32)> {
    let (_, buffers) = g.submits().pop().expect("a submission");
    buffers.iter().filter(|b| b.access & KGPU_ACCESS_BO != 0).map(|b| (b.fd, b.handle, b.access)).collect()
}

#[test]
fn dma_buf_image_imports_prime_fd_once() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let a = g.dev.add_dmabuf(7, false, false);
    let b = g.dev.add_dmabuf(8, false, true);
    let ia = create(&mut g, a, ARGB8888);
    let ib = create(&mut g, b, XRGB8888);
    assert!(ia != NO_HANDLE && ib != NO_HANDLE && ia != ib);
    let log = g.dev.log();
    assert_eq!(log.iter().filter(|c| matches!(c, Call::DrmOpen)).count(), 1, "one driver file per process");
    let drm = g.drv.drm.fd().unwrap();
    assert_eq!(log.iter().filter(|c| matches!(c, Call::PrimeToHandle { .. })).cloned().collect::<Vec<_>>(),
        vec![Call::PrimeToHandle { drm, prime_fd: a }, Call::PrimeToHandle { drm, prime_fd: b }]);
}

#[test]
fn caller_may_close_dmabuf_fd_after_create() {
    // The image holds the handle on the driver's own file, so the dma-buf
    // fd plays no further part: the submission names the driver's file.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, false, false);
    let image = create(&mut g, fd, ARGB8888);
    g.dev.dmabufs.remove(&fd);
    texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let drm = g.drv.drm.fd().unwrap();
    let handle = g.drv.image(image).unwrap().handle;
    // Making a sibling only reads its BO (ruling F19).
    assert_eq!(listed(&g), vec![(drm, handle, KGPU_ACCESS_READ | KGPU_ACCESS_BO)]);
    let (commands, _) = g.submits().pop().unwrap();
    assert!(commands.iter().any(|c| matches!(c, Command::TextureFromBo { buffer: 0, .. })), "{commands:?}");
}

#[test]
fn destroy_image_keeps_handle_while_sibling_lives() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, false, false);
    let image = create(&mut g, fd, ARGB8888);
    let handle = g.drv.image(image).unwrap().handle;
    let name = texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, image), 1);
    assert_eq!(g.drv.drm.refs(handle), 1, "the texture holds its own reference");
    assert!(closes(&g).is_empty());
    // Deleting the texture lets go; the handle closes once no queued
    // record can name it.
    unsafe { delete_textures(&mut g, 1, &name) };
    flush(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(closes(&g), vec![handle]);
}

#[test]
fn prime_reimport_shares_one_handle() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let a = g.dev.add_dmabuf(7, false, false);
    let b = g.dev.add_dmabuf(7, false, false);
    let ia = create(&mut g, a, ARGB8888);
    let ib = create(&mut g, b, ARGB8888);
    let handle = g.drv.image(ia).unwrap().handle;
    assert_eq!(g.drv.image(ib).unwrap().handle, handle);
    assert_eq!(g.drv.drm.refs(handle), 2);
    // One image and its sibling go; the other still works.
    let name = texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, ia, false);
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, ia), 1);
    unsafe { delete_textures(&mut g, 1, &name) };
    flush(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert!(closes(&g).is_empty());
    texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, ib, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // The last release closes.
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, ib), 1);
    let name2 = state(&mut g, |s| s.texture_binding(GL_TEXTURE_2D)).unwrap();
    unsafe { delete_textures(&mut g, 1, &name2) };
    flush(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(closes(&g), vec![handle]);
}

#[test]
fn cpu_tier_dmabuf_bad_match() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, true, false);
    assert_eq!(create(&mut g, fd, ARGB8888), NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_BAD_MATCH);
    let d = diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].contains("CPU buffer"), "{d:?}");
    assert_eq!(closes(&g).len(), 1, "the import is released");
}

#[test]
fn each_submission_lists_only_the_bos_it_touches() {
    // Ruling F19: a submission lists a sibling's BO only when one of its
    // commands touches the sibling, with the access that command needs:
    // a parameter (as sampling does) READ; a clear of the pbuffer touches
    // no sibling, so it lists nothing.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, false, false);
    let image = create(&mut g, fd, ARGB8888);
    let drm = g.drv.drm.fd().unwrap();
    let handle = g.drv.image(image).unwrap().handle;
    let name = texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    flush(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(listed(&g), vec![]);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    flush(&mut g);
    assert_eq!(listed(&g), vec![(drm, handle, KGPU_ACCESS_READ | KGPU_ACCESS_BO)]);
    unsafe { delete_textures(&mut g, 1, &name) };
    flush(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(listed(&g), vec![]);
}

#[test]
fn dmabuf_queries_make_no_kgpu_call() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let before = g.dev.calls();
    let mut formats = [0; 8];
    assert_eq!(g.drv.query_dmabuf_formats(DISPLAY, 8, Some(&mut formats)), Ok(4));
    assert_eq!(&formats[..4], &[0x3432_5241, 0x3432_4241, 0x3432_5258, 0x3432_4258u32 as i32]);
    assert_eq!(g.drv.query_dmabuf_formats(DISPLAY, 0, None), Ok(4));
    let (mut m, mut e) = ([9u64; 2], [9u32; 2]);
    assert_eq!(g.drv.query_dmabuf_modifiers(DISPLAY, ARGB8888 as i32, 2, Some(&mut m), Some(&mut e)), Ok(1));
    assert_eq!((m[0], e[0]), (0, 0));
    assert_eq!(g.drv.query_dmabuf_modifiers(DISPLAY, 0x3631_4752, 2, Some(&mut m), None), Err(egl::EGL_BAD_PARAMETER));
    assert_eq!(g.dev.calls(), before);
}

#[test]
fn image_target_errors() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, false, false);
    let image = create(&mut g, fd, ARGB8888);
    texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_CUBE_MAP, image, false);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    egl_image_target(&mut g, GL_TEXTURE_2D, 12345, false);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // A sibling has no mipmaps of its own.
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A renderbuffer target with none bound.
    egl_image_target(&mut g, GL_RENDERBUFFER, image, true);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // An unsupported fourcc, a second plane's offset, a GL target.
    let bad = g.dev.add_dmabuf(9, false, false);
    assert_eq!(create(&mut g, bad, 0x3631_4752), NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_BAD_MATCH);
    // A GL target needs a context (Task 12): EGL_NO_CONTEXT is not one.
    let attribs: [EGLAttrib; 1] = [egl::EGL_NONE as EGLAttrib];
    assert_eq!(g.drv.create_image(&mut g.dev, DISPLAY, NO_HANDLE, 0x30B1, 0, &attribs), NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_BAD_CONTEXT);
    // A target in no table: EGL_GL_TEXTURE_3D is not offered.
    assert_eq!(g.drv.create_image(&mut g.dev, DISPLAY, NO_HANDLE, 0x30B2, 0, &attribs), NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_BAD_PARAMETER);
}

#[test]
fn queued_records_keep_a_released_sibling_listed() {
    // Task 7 review I1: a record queued while a sibling lived (here a
    // parameter, standing for a draw that samples it) still names it when
    // the texture is deleted before the flush, so the submission carrying
    // it lists the BO, READ (ruling F19); only a later one does not.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, false, false);
    let image = create(&mut g, fd, ARGB8888);
    let drm = g.drv.drm.fd().unwrap();
    let handle = g.drv.image(image).unwrap().handle;
    let name = texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    flush(&mut g);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    unsafe { delete_textures(&mut g, 1, &name) };
    flush(&mut g);
    let entry = (drm, handle, KGPU_ACCESS_READ | KGPU_ACCESS_BO);
    assert_eq!(listed(&g), vec![entry]);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(listed(&g), vec![]);
}

#[test]
fn dmabuf_image_pitch_and_size_checked() {
    // Task 7 review M1, as Mesa: the pitch is required (EGL_BAD_PARAMETER),
    // one that cannot hold a row or a plane past the dma-buf's end is
    // EGL_BAD_ACCESS, and a layout other than the whole BO's is
    // EGL_BAD_MATCH; nothing is imported for any of them.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fd = g.dev.add_dmabuf(7, false, false);
    let attribs: [EGLAttrib; 11] = [
        egl::EGL_WIDTH as EGLAttrib, 64, egl::EGL_HEIGHT as EGLAttrib, 64,
        EGL_LINUX_DRM_FOURCC_EXT as EGLAttrib, ARGB8888 as EGLAttrib,
        EGL_DMA_BUF_PLANE0_FD_EXT as EGLAttrib, fd as EGLAttrib,
        EGL_DMA_BUF_PLANE0_OFFSET_EXT as EGLAttrib, 0,
        egl::EGL_NONE as EGLAttrib,
    ];
    assert_eq!(g.drv.create_image(&mut g.dev, DISPLAY, NO_HANDLE, EGL_LINUX_DMA_BUF_EXT as u32, 0, &attribs), NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_BAD_PARAMETER, "no pitch");
    for (width, height, pitch, error) in [
        (64, 64, 0, egl::EGL_BAD_ACCESS),
        (64, 64, 128, egl::EGL_BAD_ACCESS),
        (64, 128, 256, egl::EGL_BAD_ACCESS),
        (64, 64, 512, egl::EGL_BAD_ACCESS),
        (32, 64, 128, egl::EGL_BAD_MATCH),
        (32, 64, 256, egl::EGL_BAD_MATCH),
    ] {
        assert_eq!(create_sized(&mut g, fd, ARGB8888, width, height, pitch), NO_HANDLE, "{width}x{height} at {pitch}");
        assert_eq!(egl::eglGetError(), error, "{width}x{height} at {pitch}");
    }
    assert!(!g.dev.log().iter().any(|c| matches!(c, Call::PrimeToHandle { .. })), "nothing imported");
    assert_ne!(create_sized(&mut g, fd, ARGB8888, 64, 64, 256), NO_HANDLE);
}

#[test]
fn a_bo_sibling_made_a_gl_image_sibling_is_never_listed_again() {
    // Slice review I1: making a dma-buf sibling the sibling of a GL-object
    // image ends its BO relation (stream version 19), so once the image is
    // destroyed and the old handle closed, binding, sampling and drawing
    // with the texture list no BO: the kernel would answer a closed
    // handle with ENOENT and lose the context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    super::draw_tests::triangle(&mut g);
    let fd = g.dev.add_dmabuf(7, false, false);
    let dmabuf = create(&mut g, fd, ARGB8888);
    let handle = g.drv.image(dmabuf).unwrap().handle;
    let sibling = texture(&mut g);
    egl_image_target(&mut g, GL_TEXTURE_2D, dmabuf, false);
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, dmabuf), 1);
    flush(&mut g);
    // A GL texture's image, which `sibling` then shares.
    let source = texture(&mut g);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 64, 64, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    let (_, r) = egl::current().expect("current");
    let attribs = [egl::EGL_NONE as EGLAttrib];
    let gl_image = g.drv.create_image(&mut g.dev, DISPLAY, r.handle, crate::egl::image::EGL_GL_TEXTURE_2D as u32, source as usize, &attribs);
    assert_ne!(gl_image, NO_HANDLE);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, sibling)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, gl_image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, gl_image), 1);
    flush(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(closes(&g), vec![handle], "the BO's last reference is closed");
    let from = g.dev.log().len();
    // Bind, set a parameter, and draw sampling unit 0.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 0)).unwrap();
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, sibling)).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    super::draw::draw_arrays(&mut g, 4 /* GL_TRIANGLES */, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let submits: Vec<_> = g.dev.log()[from..]
        .iter()
        .filter_map(|c| match c {
            Call::Submit { commands, buffers, .. } => Some((commands.clone(), buffers.clone())),
            _ => None,
        })
        .collect();
    assert!(submits.iter().any(|(commands, _)| commands.iter().any(|c| matches!(c, Command::Draw { .. }))), "{submits:?}");
    for (commands, buffers) in &submits {
        assert!(buffers.iter().all(|b| b.access & KGPU_ACCESS_BO == 0), "{commands:?} listed {buffers:?}");
    }
}
