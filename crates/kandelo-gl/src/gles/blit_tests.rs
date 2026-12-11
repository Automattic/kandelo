//! OpenGL ES 3.0 blits, invalidation and multisampled renderbuffers over
//! `FakeDevice` (ES 3.0.6 §4.3.3, §4.5, §4.4.2.1, §6.1.15): every error
//! in the order dEQP's negative API tests check them, the sample counts
//! and completeness, and the records the executor gets.

use super::es3::*;
use super::tests::{Gl, diags, ints};
use super::*;
use kgpu_stream::{BlitFramebuffer, BlitResolve, InvalidateFramebuffer, RenderbufferStorageMultisample, limits, tex};
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const COLOR: GLbitfield = GL_COLOR_BUFFER_BIT;

fn gen_fbo(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_framebuffers(g, 1, &mut name) };
    name
}

fn bind(g: &mut Gl, target: GLenum, name: GLuint) {
    state(g, |s| s.bind_framebuffer(target, name)).unwrap();
    assert_eq!(get_error(g), GL_NO_ERROR);
}

/// A new renderbuffer, bound, stored with `samples` of `format`.
fn rb(g: &mut Gl, samples: i32, format: GLenum, w: i32, h: i32) -> GLuint {
    let mut name = 0;
    unsafe { gen_renderbuffers(g, 1, &mut name) };
    state(g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
    renderbuffer_storage_multisample(g, GL_RENDERBUFFER, samples, format, w, h);
    assert_eq!(get_error(g), GL_NO_ERROR, "{format:#x}");
    name
}

fn attach_rb(g: &mut Gl, target: GLenum, point: GLenum, name: GLuint) {
    framebuffer_renderbuffer(g, target, point, GL_RENDERBUFFER, name);
    assert_eq!(get_error(g), GL_NO_ERROR);
}

/// A new 2D texture with a `w`x`h` level 0 of (`ifmt`, `format`, `type_`).
fn tex2d(g: &mut Gl, ifmt: GLenum, w: i32, h: i32, format: GLenum, type_: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(GL_TEXTURE_2D, name)).unwrap();
    unsafe { tex_image_2d(g, GL_TEXTURE_2D, 0, ifmt as GLint, w, h, 0, format, type_, NULL) };
    assert_eq!(get_error(g), GL_NO_ERROR, "{ifmt:#x}");
    name
}

fn attach_tex(g: &mut Gl, target: GLenum, point: GLenum, name: GLuint, level: i32) {
    framebuffer_texture_2d(g, target, point, GL_TEXTURE_2D, name, level);
    assert_eq!(get_error(g), GL_NO_ERROR);
}

fn blit(g: &mut Gl, src: [i32; 4], dst: [i32; 4], mask: GLbitfield, filter: GLenum) -> GLenum {
    blit_framebuffer(g, src, dst, mask, filter);
    get_error(g)
}

/// Every command `g` submitted from log entry `from` on.
fn sent(g: &mut Gl, from: usize) -> Vec<Command> {
    super::draw_tests::sent_since(g, from)
}

fn blits(commands: &[Command]) -> Vec<BlitFramebuffer> {
    commands.iter().filter_map(|c| if let Command::BlitFramebuffer(b) = c { Some(*b) } else { None }).collect()
}

fn invalidations(commands: &[Command]) -> Vec<InvalidateFramebuffer> {
    commands.iter().filter_map(|c| if let Command::InvalidateFramebuffer(i) = c { Some(*i) } else { None }).collect()
}

/// The executor name the last `FramebufferCreate` in `commands` made.
fn created(commands: &[Command]) -> u32 {
    commands
        .iter()
        .rev()
        .find_map(|c| if let Command::FramebufferCreate { framebuffer } = c { Some(*framebuffer) } else { None })
        .expect("a FramebufferCreate")
}

/// An OpenGL ES 3.0 context on a 16x8 pbuffer standing in for a window
/// of height 8: the default framebuffer is stored top row first.
fn es3_window() -> Gl {
    let (mut g, _) = Gl::current_es3(16, 8);
    with_context(&mut g, |c, _| c.gl.set_window(Some(8))).unwrap();
    g
}

#[test]
fn multisample_storage_errors_samples_and_records() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let name = rb(&mut g, 0, GL_RGBA4, 1, 1);
    let store = |g: &mut Gl, target, samples, format, w, h| {
        renderbuffer_storage_multisample(g, target, samples, format, w, h);
        get_error(g)
    };
    // dEQP negative_api.buffer.renderbuffer_storage_multisample.
    assert_eq!(store(&mut g, 0xFFFF_FFFF, 2, GL_RGBA4, 1, 1), GL_INVALID_ENUM);
    assert_eq!(store(&mut g, GL_FRAMEBUFFER, 2, GL_RGBA4, 1, 1), GL_INVALID_ENUM);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, limits::MAX_SAMPLES + 1, GL_RGBA4, 1, 1), GL_INVALID_OPERATION);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 2, 0xFFFF_FFFF, 1, 1), GL_INVALID_ENUM);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 2, GL_RG8_SNORM, 1, 1), GL_INVALID_ENUM);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 2, GL_RGBA4, -1, 1), GL_INVALID_VALUE);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 2, GL_RGBA4, 1, -1), GL_INVALID_VALUE);
    let max = limits::MAX_RENDERBUFFER_SIZE;
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 4, GL_RGBA4, max + 1, 1), GL_INVALID_VALUE);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 4, GL_RGBA4, 1, max + 1), GL_INVALID_VALUE);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, -1, GL_RGBA4, 1, 1), GL_INVALID_VALUE);
    // Integer formats have no multisampled storage.
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 1, GL_RGBA8UI, 1, 1), GL_INVALID_OPERATION);
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 0, GL_RGBA8UI, 1, 1), GL_NO_ERROR);
    // No renderbuffer bound.
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, 0)).unwrap();
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 2, GL_RGBA8, 1, 1), GL_INVALID_OPERATION);
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();

    // Any count from 1 to MAX_SAMPLES stores MAX_SAMPLES; 0 is single.
    let samples = |g: &mut Gl| get_renderbuffer_parameter(g, GL_RENDERBUFFER, GL_RENDERBUFFER_SAMPLES);
    for asked in 1..=limits::MAX_SAMPLES {
        let from = g.dev.log().len();
        assert_eq!(store(&mut g, GL_RENDERBUFFER, asked, GL_RGBA8, 2, 3), GL_NO_ERROR);
        assert_eq!(samples(&mut g), Some(limits::MAX_SAMPLES), "{asked}");
        let records: Vec<_> = sent(&mut g, from)
            .into_iter()
            .filter_map(|c| if let Command::RenderbufferStorageMultisample(r) = c { Some(r) } else { None })
            .collect();
        let want = RenderbufferStorageMultisample {
            renderbuffer: records[0].renderbuffer,
            samples: limits::MAX_SAMPLES,
            internalformat: GL_RGBA8,
            width: 2,
            height: 3,
        };
        assert_eq!(records, [want]);
    }
    let from = g.dev.log().len();
    assert_eq!(store(&mut g, GL_RENDERBUFFER, 0, GL_RGBA8, 2, 3), GL_NO_ERROR);
    assert_eq!(samples(&mut g), Some(0));
    let commands = sent(&mut g, from);
    assert!(commands.iter().any(|c| matches!(c, Command::RenderbufferStorage { width: 2, height: 3, .. })));
    assert!(!commands.iter().any(|c| matches!(c, Command::RenderbufferStorageMultisample(_))));
    // glRenderbufferStorage is single-sampled.
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA8, 2, 2);
    assert_eq!(samples(&mut g), Some(0));

    // An OpenGL ES 2.0 context has no such call.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    let mut name = 0;
    unsafe { gen_renderbuffers(&mut g2, 1, &mut name) };
    state(&mut g2, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
    renderbuffer_storage_multisample(&mut g2, GL_RENDERBUFFER, 0, GL_RGBA4, 1, 1);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
}

#[test]
fn sample_counts_decide_completeness_queries_and_reads() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(ints(&mut g, GL_MAX_SAMPLES), [limits::MAX_SAMPLES]);
    assert_eq!(ints(&mut g, GL_SAMPLES), [0]);
    assert_eq!(ints(&mut g, GL_SAMPLE_BUFFERS), [0]);
    let f = gen_fbo(&mut g);
    bind(&mut g, GL_FRAMEBUFFER, f);
    let color = rb(&mut g, 4, GL_RGBA8, 4, 4);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, color);
    let depth = rb(&mut g, 2, GL_DEPTH24_STENCIL8, 4, 4);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, depth);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
    assert_eq!(ints(&mut g, GL_SAMPLES), [limits::MAX_SAMPLES]);
    assert_eq!(ints(&mut g, GL_SAMPLE_BUFFERS), [1]);

    // ES 3.0.6 §4.3.2, §3.8.5: no reading or copying from it.
    let mut out = [0u8; 4];
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    tex2d(&mut g, GL_RGBA, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE);
    super::texture::copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);

    // §4.4.4.2: the same count at every attachment.
    let single = rb(&mut g, 0, GL_DEPTH24_STENCIL8, 4, 4);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, single);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_INCOMPLETE_MULTISAMPLE);
    assert_eq!(ints(&mut g, GL_SAMPLES), [0]);
    let t = tex2d(&mut g, GL_RGBA8, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE);
    attach_tex(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, t, 0);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, depth);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_INCOMPLETE_MULTISAMPLE);
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);

    // An OpenGL ES 2.0 context has no GL_MAX_SAMPLES.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert!(get(&mut g2, GL_MAX_SAMPLES).is_none());
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
}

#[test]
fn internal_format_sample_counts() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let query = |g: &mut Gl, target, format, pname, values: &mut [GLint], buf_size| {
        unsafe { get_internalformativ(g, target, format, pname, buf_size, values.as_mut_ptr()) };
        get_error(g)
    };
    for format in [GL_RGBA8, GL_RGBA4, GL_RGB565, GL_DEPTH24_STENCIL8, GL_DEPTH_COMPONENT16, GL_STENCIL_INDEX8] {
        let mut n = [-7];
        assert_eq!(query(&mut g, GL_RENDERBUFFER, format, GL_NUM_SAMPLE_COUNTS, &mut n, 1), GL_NO_ERROR);
        assert_eq!(n, [1], "{format:#x}");
        // At most bufSize values.
        let mut v = [-7; 3];
        assert_eq!(query(&mut g, GL_RENDERBUFFER, format, GL_SAMPLES, &mut v, 3), GL_NO_ERROR);
        assert_eq!(v, [limits::MAX_SAMPLES, -7, -7], "{format:#x}");
        let mut v = [-7];
        assert_eq!(query(&mut g, GL_RENDERBUFFER, format, GL_SAMPLES, &mut v, 0), GL_NO_ERROR);
        assert_eq!(v, [-7]);
    }
    // Integer formats have no sample counts.
    let mut n = [-7];
    assert_eq!(query(&mut g, GL_RENDERBUFFER, GL_RGBA32UI, GL_NUM_SAMPLE_COUNTS, &mut n, 1), GL_NO_ERROR);
    assert_eq!(n, [0]);
    let mut v = [-7];
    assert_eq!(query(&mut g, GL_RENDERBUFFER, GL_R8I, GL_SAMPLES, &mut v, 1), GL_NO_ERROR);
    assert_eq!(v, [-7]);
    // dEQP negative_api.state.get_internalformativ.
    let mut v = [-7];
    assert_eq!(query(&mut g, GL_RENDERBUFFER, GL_RGBA8, GL_NUM_SAMPLE_COUNTS, &mut v, -1), GL_INVALID_VALUE);
    assert_eq!(query(&mut g, GL_RENDERBUFFER, GL_RGBA8, 0xFFFF_FFFF, &mut v, 1), GL_INVALID_ENUM);
    assert_eq!(query(&mut g, GL_RENDERBUFFER, GL_RG8_SNORM, GL_NUM_SAMPLE_COUNTS, &mut v, 1), GL_INVALID_ENUM);
    let etc2 = GL_COMPRESSED_RGB8_ETC2;
    assert_eq!(query(&mut g, GL_RENDERBUFFER, etc2, GL_NUM_SAMPLE_COUNTS, &mut v, 1), GL_INVALID_ENUM);
    for target in [0xFFFF_FFFF, GL_FRAMEBUFFER, GL_TEXTURE_2D] {
        assert_eq!(query(&mut g, target, GL_RGBA8, GL_NUM_SAMPLE_COUNTS, &mut v, 1), GL_INVALID_ENUM);
    }
    assert_eq!(v, [-7]);
    // An OpenGL ES 2.0 context has no such call.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(query(&mut g2, GL_RENDERBUFFER, GL_RGBA4, GL_NUM_SAMPLE_COUNTS, &mut v, 1), GL_INVALID_OPERATION);
}

#[test]
fn blit_errors_in_the_negative_api_order() {
    // dEQP negative_api.buffer.blit_framebuffer: a 32x32 RGBA8 texture
    // and a DEPTH24_STENCIL8 renderbuffer on each side.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ub, rgba) = (GL_UNSIGNED_BYTE, GL_RGBA);
    let (read, draw) = (gen_fbo(&mut g), gen_fbo(&mut g));
    bind(&mut g, GL_READ_FRAMEBUFFER, read);
    let read_tex = tex2d(&mut g, GL_RGBA8, 32, 32, rgba, ub);
    attach_tex(&mut g, GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, read_tex, 0);
    let read_ds = rb(&mut g, 0, GL_DEPTH24_STENCIL8, 32, 32);
    attach_rb(&mut g, GL_READ_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, read_ds);
    bind(&mut g, GL_DRAW_FRAMEBUFFER, draw);
    let draw_tex = tex2d(&mut g, GL_RGBA8, 32, 32, rgba, ub);
    attach_tex(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, draw_tex, 0);
    let draw_ds = rb(&mut g, 0, GL_DEPTH24_STENCIL8, 32, 32);
    attach_rb(&mut g, GL_DRAW_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, draw_ds);
    let from = g.dev.log().len();
    let r = [0, 0, 16, 16];
    let (depth, stencil) = (GL_DEPTH_BUFFER_BIT, GL_STENCIL_BUFFER_BIT);
    assert_eq!(blit(&mut g, r, r, COLOR | 0x1, GL_NEAREST), GL_INVALID_VALUE);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_LINEAR_MIPMAP_LINEAR), GL_INVALID_ENUM);
    for mask in [COLOR | stencil, COLOR | depth, depth | stencil] {
        assert_eq!(blit(&mut g, r, r, mask, GL_LINEAR), GL_INVALID_OPERATION);
    }
    // Color: fixed or float to integer, and back, and signed to unsigned.
    let retex = |g: &mut Gl, t, ifmt: GLenum, format, type_| {
        state(g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
        unsafe { tex_image_2d(g, GL_TEXTURE_2D, 0, ifmt as GLint, 32, 32, 0, format, type_, NULL) };
        assert_eq!(get_error(g), GL_NO_ERROR);
    };
    retex(&mut g, read_tex, GL_RGBA32UI, GL_RGBA_INTEGER, GL_UNSIGNED_INT);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    retex(&mut g, read_tex, GL_RGBA32I, GL_RGBA_INTEGER, GL_INT);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    retex(&mut g, draw_tex, GL_RGBA32UI, GL_RGBA_INTEGER, GL_UNSIGNED_INT);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    retex(&mut g, read_tex, GL_RGBA8, rgba, ub);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    // LINEAR from integer data.
    retex(&mut g, read_tex, GL_RGBA32UI, GL_RGBA_INTEGER, GL_UNSIGNED_INT);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_LINEAR), GL_INVALID_OPERATION);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_NO_ERROR);
    // Depth and stencil formats that differ.
    retex(&mut g, read_tex, GL_RGBA8, rgba, ub);
    retex(&mut g, draw_tex, GL_RGBA8, rgba, ub);
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, read_ds)).unwrap();
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_DEPTH32F_STENCIL8, 32, 32);
    assert_eq!(blit(&mut g, r, r, depth, GL_NEAREST), GL_INVALID_OPERATION);
    assert_eq!(blit(&mut g, r, r, stencil, GL_NEAREST), GL_INVALID_OPERATION);
    // Only the integer-to-integer blit was sent.
    assert_eq!(blits(&sent(&mut g, from)).len(), 1);
    // Either framebuffer incomplete.
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_DEPTH24_STENCIL8, 16, 16);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_FRAMEBUFFER_OPERATION);
    // OpenGL ES 2.0 has no glBlitFramebuffer.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(blit(&mut g2, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
}

#[test]
fn blit_multisample_rules() {
    // dEQP negative_api.buffer.blit_framebuffer_multisample, then the
    // resolve it allows.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (read, draw) = (gen_fbo(&mut g), gen_fbo(&mut g));
    bind(&mut g, GL_READ_FRAMEBUFFER, read);
    let ms = rb(&mut g, 4, GL_RGBA8, 32, 32);
    attach_rb(&mut g, GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, ms);
    bind(&mut g, GL_DRAW_FRAMEBUFFER, draw);
    let target = rb(&mut g, 4, GL_RGBA8, 32, 32);
    attach_rb(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, target);
    let r = [0, 0, 16, 16];
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA4, 32, 32);
    assert_eq!(blit(&mut g, r, r, COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA8, 32, 32);
    assert_eq!(blit(&mut g, r, [2, 2, 18, 18], COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    let from = g.dev.log().len();
    assert_eq!(blit(&mut g, r, r, COLOR, GL_LINEAR), GL_NO_ERROR);
    let commands = sent(&mut g, from);
    let b = blits(&commands);
    assert_eq!(b.len(), 1, "{commands:?}");
    assert_eq!((b[0].src, b[0].dst, b[0].mask, b[0].filter), (r, r, COLOR, tex::LINEAR));
    assert_ne!(b[0].read, b[0].draw);
    // The same rectangles in storage too: resolved in one step.
    assert_eq!(b[0].resolve, BlitResolve::default());
    // The blit names both and binds neither.
    assert!(!commands.iter().any(|c| matches!(c, Command::FramebufferBind { .. })), "{commands:?}");
}

#[test]
fn blit_records_name_both_framebuffers_at_storage_y() {
    let mut g = es3_window();
    let f = gen_fbo(&mut g);
    bind(&mut g, GL_READ_FRAMEBUFFER, f);
    let color = rb(&mut g, 0, GL_RGBA8, 16, 8);
    attach_rb(&mut g, GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, color);
    // Scissored, from the object to the window: the window's rectangle
    // and scissor box are at storage y.
    state(&mut g, |s| {
        s.enable(GL_SCISSOR_TEST, true);
        s.scissor(1, 2, 3, 4)
    })
    .unwrap();
    let from = g.dev.log().len();
    assert_eq!(blit(&mut g, [0, 0, 4, 2], [1, 1, 5, 3], COLOR | GL_DEPTH_BUFFER_BIT, GL_NEAREST), GL_NO_ERROR);
    let commands = sent(&mut g, from);
    let exec = created(&commands);
    // The object has no depth buffer: the depth bit is ignored.
    let want = BlitFramebuffer {
        read: exec,
        draw: 0,
        src: [0, 0, 4, 2],
        dst: [1, 7, 5, 5],
        mask: COLOR,
        filter: tex::NEAREST,
        resolve: BlitResolve::default(),
    };
    assert_eq!(blits(&commands), [want]);
    let scissor = commands.iter().find_map(|c| if let Command::SetState(s) = c { s.scissor_box } else { None });
    assert_eq!(scissor, Some([1, 2, 3, 4]), "{commands:?}");
    assert!(!commands.iter().any(|c| matches!(c, Command::FramebufferBind { .. })), "{commands:?}");
    // From the window to the object.
    bind(&mut g, GL_READ_FRAMEBUFFER, 0);
    bind(&mut g, GL_DRAW_FRAMEBUFFER, f);
    let from = g.dev.log().len();
    assert_eq!(blit(&mut g, [0, 0, 4, 2], [1, 1, 5, 3], COLOR, GL_NEAREST), GL_NO_ERROR);
    let want = BlitFramebuffer { src: [0, 8, 4, 6], dst: [1, 1, 5, 3], read: 0, draw: exec, ..want };
    assert_eq!(blits(&sent(&mut g, from)), [want]);
    // A read buffer of GL_NONE reads nothing: no blit, no error.
    state(&mut g, |s| s.read_buffer(GL_NONE)).unwrap();
    let from = g.dev.log().len();
    assert_eq!(blit(&mut g, [0, 0, 4, 2], [1, 1, 5, 3], COLOR, GL_NEAREST), GL_NO_ERROR);
    assert_eq!(blits(&sent(&mut g, from)), []);
}

#[test]
fn multisample_resolve_onto_a_window_goes_through_single_sampled_images() {
    // dEQP fbo.invalidate.sub.unbind_blit_msaa_color: a multisampled
    // object resolved onto the window, which is stored top row first.
    // Config 3 has depth and stencil.
    let mut g = Gl::current_es3_config(3, 16, 8);
    with_context(&mut g, |c, _| c.gl.set_window(Some(8))).unwrap();
    let f = gen_fbo(&mut g);
    bind(&mut g, GL_READ_FRAMEBUFFER, f);
    let color = rb(&mut g, 4, GL_RGBA8, 16, 8);
    attach_rb(&mut g, GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, color);
    let ds = rb(&mut g, 4, GL_DEPTH24_STENCIL8, 16, 8);
    attach_rb(&mut g, GL_READ_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, ds);
    let resolve_of = |g: &mut Gl, r: [i32; 4], mask, filter| {
        let from = g.dev.log().len();
        assert_eq!(blit(g, r, r, mask, filter), GL_NO_ERROR);
        let b = blits(&sent(g, from));
        assert_eq!(b.len(), 1, "{b:?}");
        // Same in GL coordinates, mirrored in storage: the window's
        // rectangle is at storage y, the object's is not.
        assert_eq!((b[0].src, b[0].dst, b[0].mask), (r, [r[0], 8 - r[1], r[2], 8 - r[3]], mask));
        assert!(b[0].valid(), "{b:?}");
        b[0].resolve
    };
    // Depth and stencil: one depth-stencil image, the part of the object
    // at or below the rectangle's far corner.
    let (depth, stencil) = (GL_DEPTH_BUFFER_BIT, GL_STENCIL_BUFFER_BIT);
    let d24s8 = tex::DEPTH24_STENCIL8;
    let want = BlitResolve { width: 16, height: 8, color: 0, depth: d24s8, stencil: d24s8 };
    assert_eq!(resolve_of(&mut g, [8, 0, 16, 8], depth | stencil, GL_NEAREST), want);
    let want = BlitResolve { width: 4, height: 3, color: GL_RGBA8, depth: 0, stencil: 0 };
    assert_eq!(resolve_of(&mut g, [4, 3, 1, 1], COLOR, GL_LINEAR), want);
    let want = BlitResolve { width: 16, height: 8, color: GL_RGBA8, depth: 0, stencil: d24s8 };
    assert_eq!(resolve_of(&mut g, [-4, -4, 40, 40], COLOR | stencil, GL_NEAREST), want);
    // Wholly outside the object: nothing is read, from one pixel.
    let want = BlitResolve { width: 1, height: 1, color: 0, depth: d24s8, stencil: 0 };
    assert_eq!(resolve_of(&mut g, [-8, -8, -4, -4], depth, GL_NEAREST), want);
    // Still refused: rectangles that differ in GL coordinates.
    assert_eq!(blit(&mut g, [0, 0, 4, 4], [0, 1, 4, 5], COLOR, GL_NEAREST), GL_INVALID_OPERATION);
    // The window is never multisampled, so reading it never resolves.
    bind(&mut g, GL_READ_FRAMEBUFFER, 0);
    let t = tex2d(&mut g, GL_RGBA8, 16, 8, GL_RGBA, GL_UNSIGNED_BYTE);
    let to = gen_fbo(&mut g);
    bind(&mut g, GL_DRAW_FRAMEBUFFER, to);
    attach_tex(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, t, 0);
    let from = g.dev.log().len();
    assert_eq!(blit(&mut g, [0, 0, 4, 4], [0, 0, 4, 4], COLOR, GL_NEAREST), GL_NO_ERROR);
    let b = blits(&sent(&mut g, from));
    assert_eq!((b[0].src, b[0].resolve), ([0, 8, 4, 4], BlitResolve::default()));
}

#[test]
fn blits_within_one_image_go_through_a_copy() {
    // WebGL 2 refuses a blit whose read and draw buffers are one image.
    // ES 3.0 defines it with the rectangles apart and leaves overlapping
    // ones undefined; both copy the whole read framebuffer first.
    let (mut g, _) = Gl::current_es3(4, 4);
    let t = tex2d(&mut g, GL_RGBA8, 32, 32, GL_RGBA, GL_UNSIGNED_BYTE);
    super::texture::generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    let (a, b) = (gen_fbo(&mut g), gen_fbo(&mut g));
    bind(&mut g, GL_FRAMEBUFFER, a);
    attach_tex(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, t, 0);
    let copy = BlitResolve { width: 32, height: 32, color: GL_RGBA8, depth: 0, stencil: 0 };
    let resolve_of = |g: &mut Gl, src, dst, filter| {
        let from = g.dev.log().len();
        assert_eq!(blit(g, src, dst, COLOR, filter), GL_NO_ERROR);
        let b = blits(&sent(g, from));
        assert_eq!(b.len(), 1);
        assert!(b[0].valid(), "{:?}", b[0]);
        b[0].resolve
    };
    assert_eq!(resolve_of(&mut g, [0, 0, 8, 8], [8, 0, 16, 8], GL_NEAREST), copy);
    assert_eq!(resolve_of(&mut g, [0, 0, 8, 8], [4, 4, 12, 12], GL_LINEAR), copy);
    // Another framebuffer with the same image is the same image.
    bind(&mut g, GL_DRAW_FRAMEBUFFER, b);
    attach_tex(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, t, 0);
    assert_eq!(resolve_of(&mut g, [0, 0, 8, 8], [4, 4, 12, 12], GL_NEAREST), copy);
    // Another level is another image: a direct blit.
    attach_tex(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, t, 1);
    assert_eq!(resolve_of(&mut g, [0, 0, 8, 8], [4, 4, 12, 12], GL_NEAREST), BlitResolve::default());
    // An integer image and a depth-stencil renderbuffer copy into their
    // own formats.
    let (mut g, _) = Gl::current_es3(4, 4);
    let f = gen_fbo(&mut g);
    bind(&mut g, GL_FRAMEBUFFER, f);
    let color = rb(&mut g, 0, GL_RGBA8UI, 16, 8);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, color);
    let ds = rb(&mut g, 0, GL_DEPTH24_STENCIL8, 16, 8);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, ds);
    let from = g.dev.log().len();
    let mask = COLOR | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT;
    assert_eq!(blit(&mut g, [0, 0, 4, 4], [8, 0, 12, 4], mask, GL_NEAREST), GL_NO_ERROR);
    let b = blits(&sent(&mut g, from));
    let want = BlitResolve {
        width: 16,
        height: 8,
        color: GL_RGBA8UI,
        depth: GL_DEPTH24_STENCIL8,
        stencil: GL_DEPTH24_STENCIL8,
    };
    assert_eq!((b.len(), b[0].resolve), (1, want));
    assert!(b[0].valid());
    assert!(diags().is_empty());
}

#[test]
fn invalidate_errors_and_records() {
    let mut g = es3_window();
    let one = |g: &mut Gl, target, a: GLenum| {
        unsafe { invalidate_framebuffer(g, target, 1, &a, None) };
        get_error(g)
    };
    // dEQP negative_api.buffer.invalidate_framebuffer and
    // invalidate_sub_framebuffer.
    let f = gen_fbo(&mut g);
    bind(&mut g, GL_FRAMEBUFFER, f);
    let color = rb(&mut g, 0, GL_RGBA8, 16, 8);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, color);
    let ds = rb(&mut g, 0, GL_DEPTH24_STENCIL8, 16, 8);
    attach_rb(&mut g, GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, ds);
    assert_eq!(one(&mut g, 0xFFFF_FFFF, GL_COLOR_ATTACHMENT0), GL_INVALID_ENUM);
    assert_eq!(one(&mut g, GL_BACK, GL_COLOR_ATTACHMENT0), GL_INVALID_ENUM);
    let past = GL_COLOR_ATTACHMENT0 + limits::MAX_COLOR_ATTACHMENTS as GLenum;
    assert_eq!(one(&mut g, GL_FRAMEBUFFER, past), GL_INVALID_OPERATION);
    let sub = [GL_COLOR_ATTACHMENT0];
    unsafe { invalidate_framebuffer(&mut g, GL_FRAMEBUFFER, 1, [past].as_ptr(), Some([0, 0, 16, 16])) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // Past Table 4.3's names (+ 32 is GL_DEPTH_ATTACHMENT), or the
    // default framebuffer's on an object.
    assert_eq!(one(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0 + 33), GL_INVALID_ENUM);
    assert_eq!(one(&mut g, GL_FRAMEBUFFER, GL_COLOR), GL_INVALID_ENUM);
    unsafe { invalidate_framebuffer(&mut g, GL_FRAMEBUFFER, -1, sub.as_ptr(), None) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { invalidate_framebuffer(&mut g, GL_FRAMEBUFFER, 1, sub.as_ptr(), Some([0, 0, -1, 1])) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);

    // The whole object: its color, depth and stencil points.
    let from = g.dev.log().len();
    let both = [GL_COLOR_ATTACHMENT0, GL_DEPTH_STENCIL_ATTACHMENT];
    unsafe { invalidate_framebuffer(&mut g, GL_FRAMEBUFFER, 2, both.as_ptr(), None) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let commands = sent(&mut g, from);
    let exec = created(&commands);
    let points = 1 << 0 | 1 << framebuffer::DEPTH_POINT | 1 << framebuffer::STENCIL_POINT;
    let whole = InvalidateFramebuffer { framebuffer: exec, attachments: points, x: 0, y: 0, w: 16, h: 8 };
    assert_eq!(invalidations(&commands), [whole]);
    // The window, read-bound, while the object is drawn to: at storage y.
    bind(&mut g, GL_READ_FRAMEBUFFER, 0);
    assert_eq!(one(&mut g, GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0), GL_INVALID_ENUM);
    let from = g.dev.log().len();
    let window = [GL_COLOR, GL_STENCIL];
    unsafe { invalidate_framebuffer(&mut g, GL_READ_FRAMEBUFFER, 2, window.as_ptr(), Some([1, 2, 3, 4])) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let want = InvalidateFramebuffer { framebuffer: 0, attachments: 0b101, x: 1, y: 2, w: 3, h: 4 };
    assert_eq!(invalidations(&sent(&mut g, from)), [want]);
    // An incomplete object has nothing to invalidate.
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, ds)).unwrap();
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_DEPTH24_STENCIL8, 4, 4);
    let from = g.dev.log().len();
    assert_eq!(one(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0), GL_NO_ERROR);
    assert_eq!(invalidations(&sent(&mut g, from)), []);
    // The records' attachment masks are the stream's.
    assert!(whole.valid() && want.valid());
}

#[test]
fn reads_flip_with_the_read_framebuffer() {
    // A read of the window while an object is drawn to is at the window's
    // storage y; a read of the object while the window is drawn to is not.
    let mut g = es3_window();
    let f = gen_fbo(&mut g);
    bind(&mut g, GL_DRAW_FRAMEBUFFER, f);
    let color = rb(&mut g, 0, GL_RGBA8, 16, 8);
    attach_rb(&mut g, GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, color);
    let read_y = |g: &mut Gl| {
        let mut out = [0u8; 4 * 2 * 2];
        unsafe { read_pixels(g, 0, 1, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast()) };
        assert_eq!(get_error(g), GL_NO_ERROR);
        let reads: Vec<Command> = g.submits().iter().flat_map(|(c, _)| c.clone())
            .filter(|c| matches!(c, Command::ReadPixels { .. })).collect();
        match reads.last() {
            Some(Command::ReadPixels { y, .. }) => *y,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(read_y(&mut g), 8 - (1 + 2));
    bind(&mut g, GL_READ_FRAMEBUFFER, f);
    bind(&mut g, GL_DRAW_FRAMEBUFFER, 0);
    assert_eq!(read_y(&mut g), 1);
}
