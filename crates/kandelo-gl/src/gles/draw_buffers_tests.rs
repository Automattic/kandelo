//! Draw and read buffers in OpenGL ES 3.0 contexts over `FakeDevice`
//! (ES 3.0.6 §4.2.1, §4.3.1): each framebuffer's own state, the errors,
//! the queries, and the draws, clears and reads that meet them.

use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, program, sent_since};
use super::es3::*;
use super::es3_state::{draw_buffers, read_buffer};
use super::tests::{Gl, diags, ints};
use super::*;
use std::vec::Vec;

fn draw(g: &mut Gl, bufs: &[GLenum]) -> GLenum {
    unsafe { draw_buffers(g, bufs.len() as GLsizei, bufs.as_ptr()) };
    get_error(g)
}

fn read(g: &mut Gl, src: GLenum) -> GLenum {
    read_buffer(g, src);
    get_error(g)
}

fn draw_state(g: &mut Gl) -> Vec<i32> {
    (0..4).map(|i| ints(g, GL_DRAW_BUFFER0 + i)[0]).collect()
}

const NONE: i32 = GL_NONE as i32;
const BACK: i32 = GL_BACK as i32;
const COLOR0: i32 = GL_COLOR_ATTACHMENT0 as i32;

/// A new framebuffer object, bound, with an RGBA4 color renderbuffer of
/// 4x4 at attachment 0: its name.
fn fbo(g: &mut Gl) -> GLuint {
    let (mut fb, mut rb) = (0, 0);
    unsafe { framebuffer::gen_framebuffers(g, 1, &mut fb) };
    state(g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fb)).unwrap();
    unsafe { gen_renderbuffers(g, 1, &mut rb) };
    state(g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
    renderbuffer_storage(g, GL_RENDERBUFFER, GL_RGBA4, 4, 4);
    framebuffer_renderbuffer(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    assert_eq!(get_error(g), GL_NO_ERROR);
    fb
}

#[test]
fn each_framebuffer_has_its_own_draw_and_read_buffers() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(draw_state(&mut g), [BACK, NONE, NONE, NONE]);
    assert_eq!(ints(&mut g, GL_READ_BUFFER), [BACK]);
    assert_eq!(draw(&mut g, &[GL_NONE]), GL_NO_ERROR);
    assert_eq!(read(&mut g, GL_NONE), GL_NO_ERROR);
    assert_eq!(draw_state(&mut g), [NONE; 4]);
    assert_eq!(ints(&mut g, GL_READ_BUFFER), [NONE]);
    // A framebuffer object starts with attachment 0 for both.
    let fb = fbo(&mut g);
    assert_eq!(draw_state(&mut g), [COLOR0, NONE, NONE, NONE]);
    assert_eq!(ints(&mut g, GL_READ_BUFFER), [COLOR0]);
    let all = [GL_COLOR_ATTACHMENT0, GL_NONE, GL_COLOR_ATTACHMENT2, GL_COLOR_ATTACHMENT3];
    assert_eq!(draw(&mut g, &all), GL_NO_ERROR);
    assert_eq!(read(&mut g, GL_COLOR_ATTACHMENT3), GL_NO_ERROR);
    assert_eq!(draw_state(&mut g), all.map(|b| b as i32));
    // Fragment colors past n are written nowhere; n = 0 is all NONE.
    assert_eq!(draw(&mut g, &[GL_COLOR_ATTACHMENT0]), GL_NO_ERROR);
    assert_eq!(draw_state(&mut g), [COLOR0, NONE, NONE, NONE]);
    assert_eq!(draw(&mut g, &[]), GL_NO_ERROR);
    assert_eq!(draw_state(&mut g), [NONE; 4]);
    // The default framebuffer kept its own.
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    assert_eq!(draw_state(&mut g), [NONE; 4]);
    assert_eq!(ints(&mut g, GL_READ_BUFFER), [NONE]);
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fb)).unwrap();
    assert_eq!(ints(&mut g, GL_READ_BUFFER), [GL_COLOR_ATTACHMENT3 as i32]);
    // GL_DRAW_BUFFERi past GL_MAX_DRAW_BUFFERS names no state.
    assert!(get(&mut g, GL_DRAW_BUFFER4).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert!(diags().is_empty());
}

#[test]
fn draw_and_read_buffer_errors() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let n = |g: &mut Gl, n: GLsizei| {
        let bufs = [GL_NONE; 5];
        unsafe { draw_buffers(g, n, bufs.as_ptr()) };
        get_error(g)
    };
    assert_eq!(n(&mut g, -1), GL_INVALID_VALUE);
    assert_eq!(n(&mut g, 5), GL_INVALID_VALUE);
    // Default framebuffer: one value, BACK or NONE.
    assert_eq!(draw(&mut g, &[GL_BACK, GL_NONE]), GL_INVALID_OPERATION);
    assert_eq!(draw(&mut g, &[GL_COLOR_ATTACHMENT0]), GL_INVALID_OPERATION);
    assert_eq!(draw(&mut g, &[]), GL_INVALID_OPERATION);
    assert_eq!(draw(&mut g, &[GL_DEPTH_ATTACHMENT]), GL_INVALID_ENUM);
    assert_eq!(draw(&mut g, &[GL_FRONT]), GL_INVALID_ENUM);
    assert_eq!(read(&mut g, GL_COLOR_ATTACHMENT0), GL_INVALID_OPERATION);
    assert_eq!(read(&mut g, GL_FRONT), GL_INVALID_ENUM);
    assert_eq!(read(&mut g, GL_DEPTH_ATTACHMENT), GL_INVALID_ENUM);
    // A framebuffer object: COLOR_ATTACHMENTi in place i, or NONE.
    fbo(&mut g);
    assert_eq!(draw(&mut g, &[GL_COLOR_ATTACHMENT0, GL_DEPTH_ATTACHMENT]), GL_INVALID_ENUM);
    assert_eq!(draw(&mut g, &[GL_BACK]), GL_INVALID_OPERATION);
    assert_eq!(draw(&mut g, &[GL_COLOR_ATTACHMENT1]), GL_INVALID_OPERATION);
    assert_eq!(draw(&mut g, &[GL_NONE, GL_COLOR_ATTACHMENT0]), GL_INVALID_OPERATION);
    // Attachments past GL_MAX_COLOR_ATTACHMENTS are in no table here.
    assert_eq!(draw(&mut g, &[GL_NONE, GL_NONE, GL_NONE, GL_COLOR_ATTACHMENT4]), GL_INVALID_ENUM);
    assert_eq!(read(&mut g, GL_BACK), GL_INVALID_OPERATION);
    assert_eq!(read(&mut g, GL_COLOR_ATTACHMENT4), GL_INVALID_OPERATION);
    assert_eq!(read(&mut g, GL_COLOR_ATTACHMENT31), GL_INVALID_OPERATION);
    // A refused call changes nothing.
    assert_eq!(draw_state(&mut g), [COLOR0, NONE, NONE, NONE]);
    assert_eq!(ints(&mut g, GL_READ_BUFFER), [COLOR0]);
    assert!(diags().is_empty());
    // ES 2.0 refuses both calls and has neither query.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(draw(&mut g2, &[GL_BACK]), GL_INVALID_OPERATION);
    assert_eq!(read(&mut g2, GL_BACK), GL_INVALID_OPERATION);
    for pname in [GL_READ_BUFFER, GL_DRAW_BUFFER0] {
        assert!(get(&mut g2, pname).is_none());
        assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
    }
}

#[test]
fn draws_need_no_image_at_every_draw_buffer() {
    // ES 3.0.6 §4.2.1: a draw buffer naming a point with no image is
    // written nowhere, as GL_NONE is.
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    fbo(&mut g);
    assert_eq!(draw(&mut g, &[GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT1]), GL_NO_ERROR);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::Draw { .. })), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::Clear { .. })), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::FramebufferBuffers { draw: 0b11, .. })), "{sent:?}");
    // Back to the initial ones.
    assert_eq!(draw(&mut g, &[GL_COLOR_ATTACHMENT0]), GL_NO_ERROR);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::FramebufferBuffers { draw: 1, .. })), "{sent:?}");
    assert!(diags().is_empty());
}

#[test]
fn reads_need_an_image_in_the_read_buffer() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut pixel = [0u8; 4];
    let read_pixel = |g: &mut Gl, pixel: &mut [u8; 4]| {
        unsafe { read_pixels(g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel.as_mut_ptr()) };
        get_error(g)
    };
    assert_eq!(read_pixel(&mut g, &mut pixel), GL_NO_ERROR);
    assert_eq!(read(&mut g, GL_NONE), GL_NO_ERROR);
    assert_eq!(read_pixel(&mut g, &mut pixel), GL_INVALID_OPERATION);
    // ES 3.0.6 §4.3.2: the implementation's read pair needs an image too.
    assert!(get(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // §3.8.5: so does a copy into a texture.
    let mut t = 0;
    unsafe { gen_textures(&mut g, 1, &mut t) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(read(&mut g, GL_BACK), GL_NO_ERROR);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // A framebuffer object's attachment 1 holds no image: only color
    // attachment point 0 exists.
    fbo(&mut g);
    assert_eq!(read_pixel(&mut g, &mut pixel), GL_NO_ERROR);
    assert_eq!(read(&mut g, GL_COLOR_ATTACHMENT1), GL_NO_ERROR);
    assert_eq!(read_pixel(&mut g, &mut pixel), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}
