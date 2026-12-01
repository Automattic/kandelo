//! Renderbuffers and framebuffer objects over `FakeDevice` (GLES 2.0.25
//! §4.4, §4.3.1, §3.7.2, §6.1.3): completeness, attachments, deletes,
//! queries, and the clears, reads and copies that target a framebuffer
//! object, with the streams they encode.

use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::Call;
use kgpu_stream::{FramebufferAttach, fb, tex};
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const UNDEFINED_OES: GLenum = 0x8219;

fn error(g: &mut Gl) -> GLenum {
    get_error(g)
}

fn status(g: &mut Gl) -> GLenum {
    check_framebuffer_status(g, GL_FRAMEBUFFER)
}

/// A new renderbuffer, bound.
fn renderbuffer(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_renderbuffers(g, 1, &mut name) };
    assert_ne!(name, 0);
    state(g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
    name
}

/// A new renderbuffer with `format` storage of `w`x`h`.
fn rbo(g: &mut Gl, format: GLenum, w: i32, h: i32) -> GLuint {
    let name = renderbuffer(g);
    renderbuffer_storage(g, GL_RENDERBUFFER, format, w, h);
    assert_eq!(error(g), GL_NO_ERROR);
    name
}

/// A new framebuffer object, bound.
fn fbo(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_framebuffers(g, 1, &mut name) };
    bind_fb(g, name);
    name
}

fn bind_fb(g: &mut Gl, name: GLuint) {
    state(g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, name)).unwrap();
}

fn attach_rb(g: &mut Gl, attachment: GLenum, name: GLuint) {
    framebuffer_renderbuffer(g, GL_FRAMEBUFFER, attachment, GL_RENDERBUFFER, name);
}

fn attach_tex(g: &mut Gl, attachment: GLenum, target: GLenum, name: GLuint) {
    framebuffer_texture_2d(g, GL_FRAMEBUFFER, attachment, target, name, 0);
}

/// A new 2D texture (bound) with a level 0 image of `format`/`type_`.
fn texture(g: &mut Gl, format: GLenum, type_: GLenum, w: i32, h: i32) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(GL_TEXTURE_2D, name)).unwrap();
    unsafe { tex_image_2d(g, GL_TEXTURE_2D, 0, format as GLint, w, h, 0, format, type_, NULL) };
    assert_eq!(error(g), GL_NO_ERROR);
    name
}

fn attachment_param(g: &mut Gl, attachment: GLenum, pname: GLenum) -> Option<GLint> {
    get_framebuffer_attachment_parameter(g, GL_FRAMEBUFFER, attachment, pname)
}

fn rb_param(g: &mut Gl, pname: GLenum) -> Option<GLint> {
    get_renderbuffer_parameter(g, GL_RENDERBUFFER, pname)
}

/// The commands of every submission since `from` log entries.
fn commands_since(g: &Gl, from: usize) -> Vec<Command> {
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn read(g: &mut Gl, x: i32, y: i32, w: i32, h: i32, format: GLenum, type_: GLenum, out: &mut [u8]) {
    let ptr = if out.is_empty() { core::ptr::null_mut() } else { out.as_mut_ptr() };
    unsafe { read_pixels(g, x, y, w, h, format, type_, ptr) };
}

fn attach_cmd(framebuffer: u32, attachment: u32, kind: u32, name: u32, target: u32) -> Command {
    Command::FramebufferAttach(FramebufferAttach { framebuffer, attachment, kind, name, target, level: 0 })
}

#[test]
fn completeness_matrix_per_4_4_5() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE, "the default framebuffer");
    fbo(&mut g);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT, "nothing attached");
    // Each attachment point takes only its renderable formats (Table 4.5),
    // with a nonzero size.
    let rb_cases = [
        (GL_COLOR_ATTACHMENT0, GL_RGBA4, GL_FRAMEBUFFER_COMPLETE),
        (GL_COLOR_ATTACHMENT0, GL_RGB5_A1, GL_FRAMEBUFFER_COMPLETE),
        (GL_COLOR_ATTACHMENT0, GL_RGB565, GL_FRAMEBUFFER_COMPLETE),
        (GL_COLOR_ATTACHMENT0, GL_RGB8_OES, GL_FRAMEBUFFER_COMPLETE),
        (GL_COLOR_ATTACHMENT0, GL_RGBA8_OES, GL_FRAMEBUFFER_COMPLETE),
        (GL_DEPTH_ATTACHMENT, GL_RGBA8_OES, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_COLOR_ATTACHMENT0, GL_DEPTH_COMPONENT16, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_COLOR_ATTACHMENT0, GL_STENCIL_INDEX8, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_DEPTH_ATTACHMENT, GL_DEPTH_COMPONENT16, GL_FRAMEBUFFER_COMPLETE),
        (GL_DEPTH_ATTACHMENT, GL_RGBA4, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_DEPTH_ATTACHMENT, GL_STENCIL_INDEX8, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_STENCIL_ATTACHMENT, GL_STENCIL_INDEX8, GL_FRAMEBUFFER_COMPLETE),
        (GL_STENCIL_ATTACHMENT, GL_DEPTH_COMPONENT16, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_STENCIL_ATTACHMENT, GL_RGB565, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
    ];
    for (attachment, format, want) in rb_cases {
        let f = fbo(&mut g);
        let r = rbo(&mut g, format, 8, 8);
        attach_rb(&mut g, attachment, r);
        assert_eq!(error(&mut g), GL_NO_ERROR);
        assert_eq!(status(&mut g), want, "{attachment:#x} {format:#x}");
        assert_eq!(state(&mut g, |s| s.framebuffer_complete()).unwrap(), want == GL_FRAMEBUFFER_COMPLETE);
        // A zero-size image, or one with no storage yet, is incomplete.
        renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 0, 8);
        if want == GL_FRAMEBUFFER_COMPLETE {
            assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "0x8 {format:#x}");
        }
        let unstored = renderbuffer(&mut g);
        attach_rb(&mut g, attachment, unstored);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "no storage");
        unsafe { delete_framebuffers(&mut g, 1, &f) };
    }
    // Textures: the unsized formats of the color renderbuffer formats are
    // color-renderable (Khronos bug 7333, as dEQP takes it), RGBA and RGB
    // bytes with GL_OES_rgb8_rgba8; no other texture format is renderable
    // at any point.
    let tex_cases = [
        (GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, GL_FRAMEBUFFER_COMPLETE),
        (GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1, GL_FRAMEBUFFER_COMPLETE),
        (GL_RGB, GL_UNSIGNED_SHORT_5_6_5, GL_FRAMEBUFFER_COMPLETE),
        (GL_RGBA, GL_UNSIGNED_BYTE, GL_FRAMEBUFFER_COMPLETE),
        (GL_RGB, GL_UNSIGNED_BYTE, GL_FRAMEBUFFER_COMPLETE),
        (GL_LUMINANCE_ALPHA, GL_UNSIGNED_BYTE, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_LUMINANCE, GL_UNSIGNED_BYTE, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_ALPHA, GL_UNSIGNED_BYTE, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
    ];
    for (format, type_, want) in tex_cases {
        fbo(&mut g);
        let t = texture(&mut g, format, type_, 8, 8);
        attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
        assert_eq!(status(&mut g), want, "{format:#x} {type_:#x}");
        attach_tex(&mut g, GL_COLOR_ATTACHMENT0, 0, 0);
        attach_tex(&mut g, GL_DEPTH_ATTACHMENT, GL_TEXTURE_2D, t);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "no depth textures");
    }
    // A texture with no level 0 image, or a 0x0 one, is incomplete; and
    // re-specifying an attached image changes the status (§4.4.5).
    fbo(&mut g);
    let t = texture(&mut g, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, 8, 8);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGB as GLint, 0, 0, 0, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, NULL) };
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
    let mut empty = 0;
    unsafe { gen_textures(&mut g, 1, &mut empty) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, empty)).unwrap();
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, empty);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "no image");
    // A cube face is an image of its own.
    let mut cube = 0;
    unsafe { gen_textures(&mut g, 1, &mut cube) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_CUBE_MAP, cube)).unwrap();
    let face = GL_TEXTURE_CUBE_MAP_NEGATIVE_Y;
    unsafe { tex_image_2d(&mut g, face, 0, GL_RGBA as GLint, 8, 8, 0, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, NULL) };
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, face, cube);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_CUBE_MAP_POSITIVE_X, cube);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "that face has no image");
    // Attached images of different sizes.
    fbo(&mut g);
    let color = rbo(&mut g, GL_RGBA4, 64, 64);
    let depth = rbo(&mut g, GL_DEPTH_COMPONENT16, 128, 128);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, color);
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, depth);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_DIMENSIONS);
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, 64, 64);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    // The default framebuffer again; surfaceless it does not exist.
    bind_fb(&mut g, 0);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    let mut g = Gl::current_surfaceless();
    assert_eq!(status(&mut g), UNDEFINED_OES);
    // A surfaceless context's framebuffer object can be complete.
    fbo(&mut g);
    let r = rbo(&mut g, GL_RGB565, 2, 2);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    assert!(diags().is_empty());
}

#[test]
fn unsupported_combinations_report_unsupported() {
    // WebGL 2 makes a framebuffer with depth and stencil attachments that
    // are different images FRAMEBUFFER_UNSUPPORTED, and no GLES 2.0 format
    // is both depth- and stencil-renderable, so every such framebuffer is
    // unsupported here (§4.4.5 allows it) rather than faulting the
    // executor. Nothing about it reaches the device.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    fbo(&mut g);
    let color = rbo(&mut g, GL_RGB565, 16, 16);
    let depth = rbo(&mut g, GL_DEPTH_COMPONENT16, 16, 16);
    let stencil = rbo(&mut g, GL_STENCIL_INDEX8, 16, 16);
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, depth);
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, stencil);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_UNSUPPORTED, "depth and stencil only");
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, color);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_UNSUPPORTED, "with color");
    flush(&mut g);
    let calls = g.dev.calls();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "an unsupported framebuffer is never used");
    // Either one alone is supported.
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, 0);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, stencil);
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, 0);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    // The same renderbuffer at both points is not stencil- and
    // depth-renderable at once: an incomplete attachment.
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, stencil);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
    assert!(diags().is_empty());
}

#[test]
fn delete_attached_detaches_from_bound_only() {
    // §4.4.3: deleting an attached texture or renderbuffer detaches it from
    // the bound framebuffer only. ES 2.0.25 Appendix C.1.3: the object
    // stays in use while another framebuffer attaches it, so that
    // framebuffer keeps naming and rendering into it; a new object under
    // the name is another object. The executor object goes when the last
    // attachment lets go.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let a = fbo(&mut g);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 4);
    let r = rbo(&mut g, GL_STENCIL_INDEX8, 4, 4);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, r);
    let b = fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, r);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    // Use both, so the executor holds them, then delete them with a bound.
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    bind_fb(&mut g, a);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    let from = g.dev.log().len();
    unsafe { delete_textures(&mut g, 1, &t) };
    unsafe { delete_renderbuffers(&mut g, 1, &r) };
    assert_eq!(ints(&mut g, GL_RENDERBUFFER_BINDING), [0], "the bound renderbuffer was deleted");
    for attachment in [GL_COLOR_ATTACHMENT0, GL_STENCIL_ATTACHMENT] {
        assert_eq!(attachment_param(&mut g, attachment, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), Some(GL_NONE as GLint));
    }
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
    bind_fb(&mut g, b);
    let ty = |g: &mut Gl, a| attachment_param(g, a, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE);
    let name = |g: &mut Gl, a| attachment_param(g, a, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME);
    assert_eq!((ty(&mut g, GL_COLOR_ATTACHMENT0), name(&mut g, GL_COLOR_ATTACHMENT0)), (Some(GL_TEXTURE as GLint), Some(t as GLint)));
    assert_eq!((ty(&mut g, GL_STENCIL_ATTACHMENT), name(&mut g, GL_STENCIL_ATTACHMENT)), (Some(GL_RENDERBUFFER as GLint), Some(r as GLint)));
    // b still holds both objects: complete, and it renders into them.
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    clear(&mut g, GL_COLOR_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // A new object under the old name is another object: a 2x2 image in
    // it leaves b's 4x4 color image (and so its completeness) alone.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, NULL) };
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    flush(&mut g);
    let held = commands_since(&g, from);
    assert!(!held.iter().any(|c| matches!(c, Command::TextureDestroy { .. } | Command::RenderbufferDestroy { .. })), "{held:?}");
    // Attaching the new one lets go of the old texture: destroyed now. The
    // new image is 2x2 against the 4x4 stencil: incomplete dimensions.
    let from = g.dev.log().len();
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_DIMENSIONS);
    flush(&mut g);
    let commands = commands_since(&g, from);
    assert!(commands.contains(&Command::TextureDestroy { texture: 1 }), "{commands:?}");
    assert!(!commands.iter().any(|c| matches!(c, Command::RenderbufferDestroy { .. })), "{commands:?}");
    // Deleting the bound framebuffer binds 0; its executor object goes,
    // then the renderbuffer only it held.
    let from = g.dev.log().len();
    unsafe { delete_framebuffers(&mut g, 1, &b) };
    assert_eq!(ints(&mut g, GL_FRAMEBUFFER_BINDING), [0]);
    flush(&mut g);
    let commands = commands_since(&g, from);
    let at = |want: Command| commands.iter().position(|c| *c == want).unwrap_or_else(|| panic!("{want:?} in {commands:?}"));
    assert!(at(Command::FramebufferDestroy { framebuffer: 1 }) < at(Command::RenderbufferDestroy { renderbuffer: 1 }));
    assert!(diags().is_empty());
}

#[test]
fn clear_and_read_through_fbo_texture() {
    // A texture-backed framebuffer object: its executor framebuffer is
    // made, attached and bound only when a clear or read uses it, and the
    // default framebuffer is bound again by name 0.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 4);
    let f = fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    flush(&mut g);
    let from = g.dev.log().len();
    clear_color(&mut g, 0.2, 0.4, 0.6, 1.0);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fill_reads([51, 102, 153, 255]);
    let mut px = [0u8; 4 * 16];
    read(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(px.chunks(4).all(|p| p == [51, 102, 153, 255]));
    let commands = commands_since(&g, from);
    let at = commands.iter().position(|c| matches!(c, Command::FramebufferCreate { .. })).expect("{commands:?}");
    assert_eq!(
        commands[at..],
        [
            Command::FramebufferCreate { framebuffer: 1 },
            attach_cmd(1, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 1, tex::TEXTURE_2D),
            Command::FramebufferBind { framebuffer: 1 },
            Command::Clear { mask: GL_COLOR_BUFFER_BIT },
            Command::ReadPixels { x: 0, y: 0, w: 4, h: 4, type_: 0x1401, buffer: 0 },
        ]
    );
    // Used again, nothing is re-sent; the default framebuffer is name 0.
    let from = g.dev.log().len();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    bind_fb(&mut g, 0);
    read(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    bind_fb(&mut g, f);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    assert_eq!(
        commands_since(&g, from),
        [
            Command::Clear { mask: GL_COLOR_BUFFER_BIT },
            Command::FramebufferBind { framebuffer: 0 },
            Command::ReadPixels { x: 0, y: 0, w: 4, h: 4, type_: 0x1401, buffer: 0 },
            Command::FramebufferBind { framebuffer: 1 },
            Command::Clear { mask: GL_COLOR_BUFFER_BIT },
        ]
    );
    // A read outside the framebuffer object's 4x4 is clipped to it, not to
    // the surface.
    let (mut g, _) = Gl::current_pbuffer(16, 16);
    let t = texture(&mut g, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, 2, 2);
    fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    let mut px = [0u8; 4 * 16];
    read(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    let (commands, _) = g.submits().pop().unwrap();
    assert_eq!(commands.last(), Some(&Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: 0x1401, buffer: 0 }));
    // Surfaceless, a framebuffer object is the only target there is.
    let mut g = Gl::current_surfaceless();
    let t = texture(&mut g, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, 2, 2);
    fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    viewport(&mut g, 0, 0, 2, 2);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    read(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let all: Vec<Command> = g.submits().into_iter().flat_map(|(c, _)| c).collect();
    assert!(all.contains(&Command::Viewport { x: 0, y: 0, w: 2, h: 2 }), "{all:?}");
    assert!(all.contains(&Command::FramebufferBind { framebuffer: 1 }));
    assert!(diags().is_empty());
}

#[test]
fn incomplete_fbo_clear_invalid_framebuffer_operation() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let t = texture(&mut g, GL_LUMINANCE, GL_UNSIGNED_BYTE, 4, 4);
    fbo(&mut g);
    flush(&mut g);
    let calls = g.dev.calls();
    let mut px = [0u8; 4];
    for attach in [false, true] {
        if attach {
            // Attached but not color-renderable.
            attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
        }
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
        read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
        assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 1, 1, 0);
        assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
        copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
        assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    }
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls);
    // A complete framebuffer with no color attachment has nothing to read
    // or copy from (WebGL 2 refuses both; ES 3.0 says
    // GL_INVALID_OPERATION, which the driver answers), but clears.
    fbo(&mut g);
    let d = rbo(&mut g, GL_DEPTH_COMPONENT16, 4, 4);
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, d);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    clear(&mut g, GL_DEPTH_BUFFER_BIT);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn read_pixels_pack_alignment_odd_widths() {
    // Through a framebuffer object the implementation read pair follows
    // its color format (§4.3.1). The executor reads RGBA8, which the
    // driver packs into the requested pair and the caller's rows.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    fbo(&mut g);
    let r = rbo(&mut g, GL_RGB565, 5, 3);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [GL_RGB as i32]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_SHORT_5_6_5 as i32]);
    g.dev.fill_reads([255, 0, 255, 255]);
    let magenta = 0xF81Fu16.to_le_bytes();
    for (alignment, stride) in [(1, 6), (2, 6), (4, 8), (8, 8)] {
        state(&mut g, |s| s.pixel_store(GL_PACK_ALIGNMENT, alignment)).unwrap();
        let mut px = vec![0xAB_u8; stride + 6];
        read(&mut g, 0, 0, 3, 2, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, &mut px);
        assert_eq!(error(&mut g), GL_NO_ERROR);
        let mut want = vec![0xAB_u8; stride + 6];
        for row in 0..2 {
            for col in 0..3 {
                want[row * stride + col * 2..row * stride + col * 2 + 2].copy_from_slice(&magenta);
            }
        }
        assert_eq!(px, want, "alignment {alignment}");
        // RGBA bytes, three to a row: 12 bytes, padded to 16 at 8.
        let stride = if alignment == 8 { 16 } else { 12 };
        let mut px = vec![0xAB_u8; stride + 12];
        read(&mut g, 0, 0, 3, 2, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
        let mut want = vec![0xAB_u8; stride + 12];
        for row in 0..2 {
            for col in 0..3 {
                want[row * stride + col * 4..row * stride + col * 4 + 4].copy_from_slice(&[255, 0, 255, 255]);
            }
        }
        assert_eq!(px, want, "RGBA alignment {alignment}");
    }
    // The executor always reads RGBA8, in tight rows.
    let (commands, buffers) = g.submits().pop().unwrap();
    assert_eq!(commands.last(), Some(&Command::ReadPixels { x: 0, y: 0, w: 3, h: 2, type_: 0x1401, buffer: 0 }));
    assert_eq!(buffers[0].len, 3 * 2 * 4);
    // Another framebuffer's pair is unsupported here; 4444 through a
    // 4444 texture rounds back exactly.
    let mut px = [0u8; 2];
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, &mut px);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 3, 3);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, 0);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_SHORT_4_4_4_4 as i32]);
    g.dev.fill_reads([3 * 17, 6 * 17, 9 * 17, 255]);
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, &mut px);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert_eq!(u16::from_le_bytes(px), 0x369F);
    // The default framebuffer is RGBA8: its pair is RGBA/UNSIGNED_BYTE.
    bind_fb(&mut g, 0);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [GL_RGBA as i32]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_BYTE as i32]);
    assert!(diags().is_empty());
}

#[test]
fn read_pixels_luminance_formats_are_unsupported() {
    // Ruling S14: LUMINANCE and LUMINANCE_ALPHA are Table 3.4 formats, so
    // they are allowable enums; ReadPixels never accepts them (§4.3.1):
    // GL_INVALID_OPERATION, as dEQP's negative_api.buffer.read_pixels says.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut px = [0u8; 4];
    for (format, type_) in [
        (GL_LUMINANCE, GL_UNSIGNED_BYTE),
        (GL_LUMINANCE_ALPHA, GL_UNSIGNED_BYTE),
        (GL_LUMINANCE_ALPHA, GL_UNSIGNED_SHORT_4_4_4_4),
    ] {
        read(&mut g, 0, 0, 1, 1, format, type_, &mut px);
        assert_eq!(error(&mut g), GL_INVALID_OPERATION, "{format:#x} {type_:#x}");
    }
}

#[test]
fn renderbuffer_errors_and_queries_per_4_4_3() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let max = kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
    // Zero bound: every renderbuffer call on the target is an error.
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA4, 1, 1);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_WIDTH), None);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    let r = renderbuffer(&mut g);
    assert_eq!(is_renderbuffer(&mut g, r), GL_TRUE);
    // Table 6.23's initial state.
    let initial = [
        (GL_RENDERBUFFER_WIDTH, 0), (GL_RENDERBUFFER_HEIGHT, 0), (GL_RENDERBUFFER_INTERNAL_FORMAT, GL_RGBA4 as i32),
        (GL_RENDERBUFFER_RED_SIZE, 0), (GL_RENDERBUFFER_GREEN_SIZE, 0), (GL_RENDERBUFFER_BLUE_SIZE, 0),
        (GL_RENDERBUFFER_ALPHA_SIZE, 0), (GL_RENDERBUFFER_DEPTH_SIZE, 0), (GL_RENDERBUFFER_STENCIL_SIZE, 0),
    ];
    for (pname, want) in initial {
        assert_eq!(rb_param(&mut g, pname), Some(want), "{pname:#x}");
    }
    for (target, format, w, h, want) in [
        (0xFFFF_FFFF, GL_RGBA4, 1, 1, GL_INVALID_ENUM),
        (GL_FRAMEBUFFER, GL_RGBA4, 1, 1, GL_INVALID_ENUM),
        (GL_RENDERBUFFER, 0xFFFF_FFFF, 1, 1, GL_INVALID_ENUM),
        (GL_RENDERBUFFER, GL_RGBA, 1, 1, GL_INVALID_ENUM),
        (GL_RENDERBUFFER, 0x1902, 1, 1, GL_INVALID_ENUM),
        (GL_RENDERBUFFER, GL_RGBA4, -1, 1, GL_INVALID_VALUE),
        (GL_RENDERBUFFER, GL_RGBA4, 1, -1, GL_INVALID_VALUE),
        (GL_RENDERBUFFER, GL_RGBA4, max + 1, 1, GL_INVALID_VALUE),
        (GL_RENDERBUFFER, GL_RGBA4, 1, max + 1, GL_INVALID_VALUE),
    ] {
        renderbuffer_storage(&mut g, target, format, w, h);
        assert_eq!(error(&mut g), want, "{target:#x} {format:#x} {w} {h}");
    }
    for (format, sizes) in [
        (GL_RGBA4, [4, 4, 4, 4, 0, 0]),
        (GL_RGB5_A1, [5, 5, 5, 1, 0, 0]),
        (GL_RGB565, [5, 6, 5, 0, 0, 0]),
        (GL_DEPTH_COMPONENT16, [0, 0, 0, 0, 16, 0]),
        (GL_STENCIL_INDEX8, [0, 0, 0, 0, 0, 8]),
    ] {
        renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 3, 7);
        assert_eq!(error(&mut g), GL_NO_ERROR);
        assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_INTERNAL_FORMAT), Some(format as i32));
        assert_eq!((rb_param(&mut g, GL_RENDERBUFFER_WIDTH), rb_param(&mut g, GL_RENDERBUFFER_HEIGHT)), (Some(3), Some(7)));
        let pnames = [
            GL_RENDERBUFFER_RED_SIZE, GL_RENDERBUFFER_GREEN_SIZE, GL_RENDERBUFFER_BLUE_SIZE,
            GL_RENDERBUFFER_ALPHA_SIZE, GL_RENDERBUFFER_DEPTH_SIZE, GL_RENDERBUFFER_STENCIL_SIZE,
        ];
        let got: Vec<i32> = pnames.iter().map(|&p| rb_param(&mut g, p).unwrap()).collect();
        assert_eq!(got, sizes, "{format:#x}");
    }
    assert_eq!(get_renderbuffer_parameter(&mut g, GL_FRAMEBUFFER, GL_RENDERBUFFER_WIDTH), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_BINDING), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // Names (§4.4.3): reserved until bound, freed by a delete.
    let mut names = [0; 2];
    unsafe { gen_renderbuffers(&mut g, 2, names.as_mut_ptr()) };
    assert!(!names.contains(&r) && names[0] != names[1]);
    assert_eq!(is_renderbuffer(&mut g, names[0]), GL_FALSE);
    unsafe { gen_renderbuffers(&mut g, -1, core::ptr::null_mut()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    unsafe { delete_renderbuffers(&mut g, -1, core::ptr::null()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    let deleted = [0, r, 999];
    unsafe { delete_renderbuffers(&mut g, 3, deleted.as_ptr()) };
    assert_eq!((is_renderbuffer(&mut g, r), error(&mut g)), (GL_FALSE, GL_NO_ERROR));
    state(&mut g, |s| s.bind_renderbuffer(0x1234, 0)).unwrap();
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert!(diags().is_empty());
}

#[test]
fn attachment_errors_and_queries_per_4_4_3_and_6_1_3() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // The default framebuffer takes no attachments and answers no
    // attachment query.
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 4);
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 0);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, 0);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), None);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    fbo(&mut g);
    let r = renderbuffer(&mut g);
    let mut reserved = 0;
    unsafe { gen_textures(&mut g, 1, &mut reserved) };
    let mut cube = 0;
    unsafe { gen_textures(&mut g, 1, &mut cube) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_CUBE_MAP, cube)).unwrap();
    let cases: [(&dyn Fn(&mut Gl), GLenum); 14] = [
        (&|g| framebuffer_renderbuffer(g, 0xFFFF_FFFF, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, 0), GL_INVALID_ENUM),
        (&|g| framebuffer_renderbuffer(g, GL_FRAMEBUFFER, 0xFFFF_FFFF, GL_RENDERBUFFER, 0), GL_INVALID_ENUM),
        (&|g| framebuffer_renderbuffer(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, 0xFFFF_FFFF, r), GL_INVALID_ENUM),
        (&|g| framebuffer_renderbuffer(g, GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_FRAMEBUFFER, r), GL_INVALID_ENUM),
        (&|g| framebuffer_renderbuffer(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, 0xFFFF_FFFF), GL_INVALID_OPERATION),
        (&|g| framebuffer_texture_2d(g, 0xFFFF_FFFF, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, 0, 0), GL_INVALID_ENUM),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, 0xFFFF_FFFF, t, 0), GL_INVALID_ENUM),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, 0xFFFF_FFFF, GL_TEXTURE_2D, 0, 0), GL_INVALID_ENUM),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 3), GL_INVALID_VALUE),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, -1), GL_INVALID_VALUE),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, 0xFFFF_FFFF, 0), GL_INVALID_OPERATION),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_CUBE_MAP_POSITIVE_X, t, 0), GL_INVALID_OPERATION),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, cube, 0), GL_INVALID_OPERATION),
        (&|g| framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, reserved, 0), GL_INVALID_OPERATION),
    ];
    for (i, (call, want)) in cases.iter().enumerate() {
        call(&mut g);
        assert_eq!(error(&mut g), *want, "case {i}");
        assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), Some(0), "case {i} changed nothing");
    }
    // With texture 0 the target and level are ignored.
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, 0xFFFF_FFFF, 0, 7);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // An empty point answers its type and nothing else (§6.1.3).
    for pname in [
        GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME,
        GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL,
        GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE,
    ] {
        assert_eq!(attachment_param(&mut g, GL_DEPTH_ATTACHMENT, pname), None);
        assert_eq!(error(&mut g), GL_INVALID_ENUM);
    }
    assert_eq!(get_framebuffer_attachment_parameter(&mut g, GL_RENDERBUFFER, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert_eq!(attachment_param(&mut g, 0x8CE1, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, 0x8CD4), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // A renderbuffer: type and name; no level or face.
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, r);
    assert_eq!(attachment_param(&mut g, GL_STENCIL_ATTACHMENT, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), Some(GL_RENDERBUFFER as i32));
    assert_eq!(attachment_param(&mut g, GL_STENCIL_ATTACHMENT, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME), Some(r as i32));
    assert_eq!(attachment_param(&mut g, GL_STENCIL_ATTACHMENT, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // A 2D texture's face is 0; a cube map's is the face attached.
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), Some(GL_TEXTURE as i32));
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME), Some(t as i32));
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL), Some(0));
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE), Some(0));
    attach_tex(&mut g, GL_DEPTH_ATTACHMENT, GL_TEXTURE_CUBE_MAP_NEGATIVE_Y, cube);
    assert_eq!(attachment_param(&mut g, GL_DEPTH_ATTACHMENT, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE), Some(GL_TEXTURE_CUBE_MAP_NEGATIVE_Y as i32));
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn copies_from_a_framebuffer_object_follow_its_format() {
    // §3.7.2: a copy's components must be a subset of the source's (Table
    // 3.9), and the copied image's type follows the source, as WebGL 2's
    // effective internal format does for an unsized one.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    fbo(&mut g);
    let r = rbo(&mut g, GL_RGB565, 4, 4);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r);
    let mut dst = 0;
    unsafe { gen_textures(&mut g, 1, &mut dst) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, dst)).unwrap();
    for format in [GL_RGBA, GL_ALPHA, GL_LUMINANCE_ALPHA] {
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, format, 0, 0, 2, 2, 0);
        assert_eq!(error(&mut g), GL_INVALID_OPERATION, "{format:#x} from RGB");
    }
    let level = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 0, 0, 2, 2, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert_eq!((level(&mut g).format, level(&mut g).type_), (GL_RGB, GL_UNSIGNED_SHORT_5_6_5));
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_LUMINANCE, 0, 0, 2, 2, 0);
    assert_eq!((level(&mut g).format, level(&mut g).type_), (GL_LUMINANCE, GL_UNSIGNED_BYTE));
    // A sub-copy into an image needing alpha from an RGB source.
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_BYTE, 2, 2);
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // RGBA4 and RGB5_A1 sources give their own types; RGB from either is
    // RGB565, as WebGL 2 chooses.
    for (format, rgba_type) in [(GL_RGBA4, GL_UNSIGNED_SHORT_4_4_4_4), (GL_RGB5_A1, GL_UNSIGNED_SHORT_5_5_5_1)] {
        renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 4, 4);
        state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
        assert_eq!((level(&mut g).format, level(&mut g).type_), (GL_RGBA, rgba_type));
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 0, 0, 2, 2, 0);
        assert_eq!((level(&mut g).format, level(&mut g).type_), (GL_RGB, GL_UNSIGNED_SHORT_5_6_5));
    }
    // From the default framebuffer (RGBA8) every copy is bytes.
    bind_fb(&mut g, 0);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 0, 0, 2, 2, 0);
    assert_eq!((level(&mut g).format, level(&mut g).type_), (GL_RGB, GL_UNSIGNED_BYTE));
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn a_copy_into_the_attached_image_reads_nothing() {
    // §4.4.4: copying into the image the read framebuffer has attached
    // leaves its texels undefined. WebGL 2 refuses that feedback loop, so
    // the driver re-specifies the image without contents (CopyTexImage2D)
    // or leaves it (CopyTexSubImage2D) instead of faulting the context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 4);
    fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    flush(&mut g);
    let from = g.dev.log().len();
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let commands = commands_since(&g, from);
    assert!(!commands.iter().any(|c| matches!(c, Command::TextureCopy(_) | Command::TextureCopySub(_))), "{commands:?}");
    assert!(commands.iter().any(|c| matches!(c, Command::TextureImage(i) if (i.width, i.height, i.buffer) == (2, 2, tex::NO_BUFFER))));
    assert!(diags().is_empty());
}

#[test]
fn executor_renderbuffer_limit_is_out_of_memory() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let r = renderbuffer(&mut g);
    state(&mut g, |s| s.exec_renderbuffers_mut().set_live(fb::MAX_RENDERBUFFERS)).unwrap();
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA4, 2, 2);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_WIDTH), Some(0), "unchanged");
    // A storage without an area needs no executor renderbuffer.
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA4, 0, 2);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let _ = r;
}

#[test]
fn queries_make_no_device_calls() {
    // Names, bindings, attachments, statuses and every query: no kgpu call
    // (plan constraint). Storage with an area encodes; attaching does not.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 4);
    let r = renderbuffer(&mut g);
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, 4, 4);
    flush(&mut g);
    let calls = g.dev.calls();
    let f = fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, r);
    for _ in 0..2 {
        let _ = (is_framebuffer(&mut g, f), is_renderbuffer(&mut g, r), status(&mut g));
        for pname in [GL_RENDERBUFFER_WIDTH, GL_RENDERBUFFER_INTERNAL_FORMAT, GL_RENDERBUFFER_DEPTH_SIZE] {
            let _ = rb_param(&mut g, pname);
        }
        for pname in [GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME] {
            let _ = attachment_param(&mut g, GL_COLOR_ATTACHMENT0, pname);
        }
        for pname in [
            GL_RED_BITS, GL_ALPHA_BITS, GL_DEPTH_BITS, GL_STENCIL_BITS, GL_IMPLEMENTATION_COLOR_READ_FORMAT,
            GL_IMPLEMENTATION_COLOR_READ_TYPE, GL_FRAMEBUFFER_BINDING, GL_RENDERBUFFER_BINDING,
        ] {
            let _ = ints(&mut g, pname);
        }
        let _ = get_error(&mut g);
    }
    assert_eq!(ints(&mut g, GL_RED_BITS), [4]);
    assert_eq!(ints(&mut g, GL_DEPTH_BITS), [16]);
    assert_eq!(ints(&mut g, GL_STENCIL_BITS), [0]);
    let mut more = [0; 2];
    unsafe { gen_renderbuffers(&mut g, 2, more.as_mut_ptr()) };
    unsafe { delete_renderbuffers(&mut g, 2, more.as_ptr()) };
    assert_eq!(g.dev.calls(), calls);
    assert!(diags().is_empty());
}

#[test]
fn oes_rgb8_rgba8_formats_render_read_and_report_their_bits() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // Table 6.23 for the extension's two renderbuffer formats.
    for (format, sizes) in [(GL_RGB8_OES, [8, 8, 8, 0]), (GL_RGBA8_OES, [8, 8, 8, 8])] {
        fbo(&mut g);
        let r = rbo(&mut g, format, 3, 2);
        assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_INTERNAL_FORMAT), Some(format as GLint));
        let got = [GL_RENDERBUFFER_RED_SIZE, GL_RENDERBUFFER_GREEN_SIZE, GL_RENDERBUFFER_BLUE_SIZE, GL_RENDERBUFFER_ALPHA_SIZE]
            .map(|p| rb_param(&mut g, p).unwrap());
        assert_eq!(got, sizes, "{format:#x}");
        attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
        // §4.4.6 and §4.3.1: the bits and the read pair follow the image.
        let bits = [GL_RED_BITS, GL_GREEN_BITS, GL_BLUE_BITS, GL_ALPHA_BITS].map(|p| ints(&mut g, p)[0]);
        assert_eq!(bits, sizes);
        let read_format = if format == GL_RGB8_OES { GL_RGB } else { GL_RGBA };
        assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [read_format as i32]);
        // The image reaches the executor in its own format, and reads in
        // the read pair: RGB bytes are the executor's RGBA8 pixel packed to
        // three bytes, each row padded to PACK_ALIGNMENT 4.
        let mut out = [0xeeu8; 8 + 6];
        read(&mut g, 0, 0, 2, 2, read_format, GL_UNSIGNED_BYTE, &mut out);
        assert_eq!(error(&mut g), GL_NO_ERROR);
        let stored = commands_since(&g, 0)
            .into_iter()
            .any(|c| matches!(c, Command::RenderbufferStorage { internalformat, width: 3, height: 2, .. } if internalformat == format));
        assert!(stored, "{format:#x} storage reaches the executor");
    }
    // Textures of RGBA and RGB bytes attach as color, with 8-bit channels.
    for (format, alpha) in [(GL_RGBA, 8), (GL_RGB, 0)] {
        fbo(&mut g);
        let t = texture(&mut g, format, GL_UNSIGNED_BYTE, 4, 4);
        attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
        assert_eq!(ints(&mut g, GL_RED_BITS), [8]);
        assert_eq!(ints(&mut g, GL_ALPHA_BITS), [alpha]);
        assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [format as i32]);
        assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_BYTE as i32]);
    }
}

#[test]
fn sub_copies_carry_both_pairs_and_clip_to_the_source() {
    // Ruling S17: the executor needs the image's pair and the color
    // buffer's to copy between component sizes; texels whose source lies
    // outside the buffer are left (§4.3.1 leaves them undefined).
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let t = texture(&mut g, GL_LUMINANCE_ALPHA, GL_UNSIGNED_BYTE, 8, 8);
    let f = fbo(&mut g);
    let src = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 2);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, src);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    let from = g.dev.log().len();
    // From (-1, 1), 6x3 at (2, 3): only x 0..4, y 1..2 of the 4x2 source.
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 2, 3, -1, 1, 6, 3);
    // Wholly outside: nothing to copy.
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 4, 0, 2, 2);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let copies: Vec<_> = commands_since(&g, from)
        .into_iter()
        .filter_map(|c| match c {
            Command::TextureCopySub(t) => Some(t),
            _ => None,
        })
        .collect();
    let exec = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).exec()).unwrap().unwrap();
    assert_eq!(
        copies,
        [kgpu_stream::TextureCopySub {
            texture: exec, face: GL_TEXTURE_2D, level: 0, xoffset: 3, yoffset: 3, x: 0, y: 1, width: 4, height: 1,
            format: GL_LUMINANCE_ALPHA, type_: GL_UNSIGNED_BYTE, source_format: GL_RGBA,
            source_type: GL_UNSIGNED_SHORT_4_4_4_4, flip_y: false }]
    );
    unsafe { delete_framebuffers(&mut g, 1, &f) };
}

#[test]
fn executor_framebuffer_limit_is_out_of_memory() {
    // The executor holds at most fb::MAX_FRAMEBUFFERS framebuffer objects
    // per context, and the driver mirrors that: the clear, read or copy
    // that would need one more is GL_OUT_OF_MEMORY (`State::sync_target`)
    // and encodes nothing. One that already has its executor framebuffer
    // still works.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let used = fbo(&mut g);
    let r = rbo(&mut g, GL_RGBA4, 4, 4);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, 4, 4);
    let f = fbo(&mut g);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    state(&mut g, |s| s.exec_framebuffers_mut().set_live(fb::MAX_FRAMEBUFFERS)).unwrap();
    flush(&mut g);
    let from = g.dev.log().len();
    let mut px = [0u8; 4];
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY, "glClear");
    read(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY, "glReadPixels");
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY, "glCopyTexSubImage2D");
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY, "glCopyTexImage2D");
    assert_eq!(state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0).map(|l| l.width)).unwrap(), Some(4), "unchanged");
    flush(&mut g);
    let commands = commands_since(&g, from);
    assert!(
        !commands.iter().any(|c| matches!(c, Command::FramebufferCreate { .. } | Command::Clear { .. }
            | Command::ReadPixels { .. } | Command::TextureCopy(_) | Command::TextureCopySub(_))),
        "{commands:?}"
    );
    // The framebuffer the executor already holds is still a target.
    bind_fb(&mut g, used);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let _ = f;
}

// GL_EXT_color_buffer_half_float (Rust GPU slice 6, stream version 21).

#[test]
fn half_float_color_buffers_per_ext_color_buffer_half_float() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // Table 4.5's two new renderbuffer formats (RG16F and R16F come with
    // GL_EXT_texture_rg: `texture_rg_formats_per_ext_texture_rg`).
    let rgba16f = rbo(&mut g, GL_RGBA16F_EXT, 4, 4);
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_RED_SIZE), Some(16));
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_ALPHA_SIZE), Some(16));
    let rgb16f = rbo(&mut g, GL_RGB16F_EXT, 4, 4);
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_INTERNAL_FORMAT), Some(GL_RGB16F_EXT as GLint));
    assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_ALPHA_SIZE), Some(0));
    // WebGL 2 has no RGB16F storage it renders to: the executor stores it
    // as RGBA16F, and a framebuffer with it is unsupported.
    flush(&mut g);
    let stored: Vec<_> = commands_of(&g)
        .into_iter()
        .filter_map(|c| match c {
            Command::RenderbufferStorage { internalformat, .. } => Some(internalformat),
            _ => None,
        })
        .collect();
    assert_eq!(stored, [fb::RGBA16F, fb::RGBA16F]);
    fbo(&mut g);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, rgba16f);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    assert_eq!(ints(&mut g, GL_RED_BITS), [16]);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, rgb16f);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_UNSUPPORTED);
    // Half-float textures: only RGBA is color-renderable (the extension
    // names "RGBA, RGBA, HALF_FLOAT_OES" textures alone; review I2).
    for (format, want) in [
        (GL_RGBA, GL_FRAMEBUFFER_COMPLETE),
        (GL_RGB, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_LUMINANCE, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (GL_ALPHA, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
    ] {
        let t = texture(&mut g, format, GL_HALF_FLOAT_OES, 4, 4);
        attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
        assert_eq!(status(&mut g), want, "{format:#x}");
    }
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

// GL_EXT_texture_rg (Rust GPU slice 6 Task 4, stream version 22).

#[test]
fn texture_rg_formats_per_ext_texture_rg() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // R8 and RG8, and with GL_EXT_color_buffer_half_float R16F and RG16F:
    // each a color-renderable renderbuffer of its components' sizes,
    // stored as named. dEQP's fbo.completeness.renderable cases expect
    // them complete at the color attachment and incomplete elsewhere.
    for (format, sizes) in [
        (GL_R8_EXT, [8, 0]),
        (GL_RG8_EXT, [8, 8]),
        (GL_R16F_EXT, [16, 0]),
        (GL_RG16F_EXT, [16, 16]),
    ] {
        let rb = rbo(&mut g, format, 4, 4);
        assert_eq!(error(&mut g), GL_NO_ERROR, "{format:#x}");
        assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_RED_SIZE), Some(sizes[0]));
        assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_GREEN_SIZE), Some(sizes[1]));
        assert_eq!(rb_param(&mut g, GL_RENDERBUFFER_BLUE_SIZE), Some(0));
        fbo(&mut g);
        attach_rb(&mut g, GL_COLOR_ATTACHMENT0, rb);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE, "{format:#x}");
        fbo(&mut g);
        attach_rb(&mut g, GL_DEPTH_ATTACHMENT, rb);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "{format:#x} as depth");
        fbo(&mut g);
        attach_rb(&mut g, GL_STENCIL_ATTACHMENT, rb);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT, "{format:#x} as stencil");
    }
    flush(&mut g);
    let stored: Vec<_> = commands_of(&g)
        .into_iter()
        .filter_map(|c| match c {
            Command::RenderbufferStorage { internalformat, .. } => Some(internalformat),
            _ => None,
        })
        .collect();
    assert_eq!(stored, [fb::R8, fb::RG8, fb::R16F, fb::RG16F]);
    // RED and RG textures of bytes and half floats are color-renderable,
    // and the color buffer reads back as its own pair.
    for (format, type_) in [
        (GL_RED_EXT, GL_UNSIGNED_BYTE),
        (GL_RG_EXT, GL_UNSIGNED_BYTE),
        (GL_RED_EXT, GL_HALF_FLOAT_OES),
        (GL_RG_EXT, GL_HALF_FLOAT_OES),
    ] {
        let t = texture(&mut g, format, type_, 4, 4);
        assert_eq!(error(&mut g), GL_NO_ERROR, "{format:#x} {type_:#x}");
        fbo(&mut g);
        attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE, "{format:#x} {type_:#x}");
        assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [format as GLint]);
    }
    // Table 3.9 with the extension's rows: from an R8 color buffer only
    // luminance and red copies; from RGBA8 red and red-green too.
    let r8 = rbo(&mut g, GL_R8_EXT, 4, 4);
    fbo(&mut g);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, r8);
    let t = texture(&mut g, GL_RGBA, GL_UNSIGNED_BYTE, 4, 4);
    let _ = t;
    for (format, want) in [
        (GL_LUMINANCE, GL_NO_ERROR),
        (GL_RED_EXT, GL_NO_ERROR),
        (GL_RG_EXT, GL_INVALID_OPERATION),
        (GL_RGB, GL_INVALID_OPERATION),
        (GL_ALPHA, GL_INVALID_OPERATION),
    ] {
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, format, 0, 0, 2, 2, 0);
        assert_eq!(error(&mut g), want, "{format:#x} from R8");
    }
    let rgba = rbo(&mut g, GL_RGBA8_OES, 4, 4);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, rgba);
    for format in [GL_RED_EXT, GL_RG_EXT, GL_RGB, GL_ALPHA] {
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, format, 0, 0, 2, 2, 0);
        assert_eq!(error(&mut g), GL_NO_ERROR, "{format:#x} from RGBA8");
    }
}

/// Every command the driver has submitted.
fn commands_of(g: &Gl) -> Vec<Command> {
    commands_since(g, 0)
}

#[test]
fn attachment_component_type_query() {
    const COMPONENT_TYPE: GLenum = GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT;
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let half = rbo(&mut g, GL_RGBA16F_EXT, 4, 4);
    let bytes = rbo(&mut g, GL_RGBA8_OES, 4, 4);
    let depth = rbo(&mut g, GL_DEPTH_COMPONENT16, 4, 4);
    let stencil = rbo(&mut g, GL_STENCIL_INDEX8, 4, 4);
    fbo(&mut g);
    // NONE answers its type and nothing else (§6.1.3).
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, COMPONENT_TYPE), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, half);
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, COMPONENT_TYPE), Some(GL_FLOAT as GLint));
    attach_rb(&mut g, GL_COLOR_ATTACHMENT0, bytes);
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, COMPONENT_TYPE), Some(GL_UNSIGNED_NORMALIZED_EXT as GLint));
    attach_rb(&mut g, GL_DEPTH_ATTACHMENT, depth);
    assert_eq!(attachment_param(&mut g, GL_DEPTH_ATTACHMENT, COMPONENT_TYPE), Some(GL_UNSIGNED_NORMALIZED_EXT as GLint));
    attach_rb(&mut g, GL_STENCIL_ATTACHMENT, stencil);
    assert_eq!(attachment_param(&mut g, GL_STENCIL_ATTACHMENT, COMPONENT_TYPE), Some(GL_UNSIGNED_INT as GLint));
    let t = texture(&mut g, GL_LUMINANCE, GL_HALF_FLOAT_OES, 4, 4);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    assert_eq!(attachment_param(&mut g, GL_COLOR_ATTACHMENT0, COMPONENT_TYPE), Some(GL_FLOAT as GLint));
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

#[test]
fn float_color_buffers_read_as_floats_and_halves() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let t = texture(&mut g, GL_RGBA, GL_HALF_FLOAT_OES, 2, 2);
    fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t);
    // §4.3.1: RGBA floats first, then the buffer's own pair.
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [GL_RGBA as i32]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_HALF_FLOAT_OES as i32]);
    let mut bytes = [0u8; 16];
    read(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, &mut bytes);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION, "bytes are a fixed-point buffer's pair");
    // The executor reads RGBA floats; each component reads 1.5 here.
    g.dev.fill_reads(1.5f32.to_le_bytes());
    let from = g.dev.log().len();
    let mut floats = [0u8; 2 * 2 * 16];
    read(&mut g, 0, 0, 2, 2, GL_RGBA, GL_FLOAT, &mut floats);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(floats.chunks(4).all(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]) == 1.5));
    assert!(
        commands_since(&g, from).iter().any(|c| matches!(c, Command::ReadPixels { w: 2, h: 2, type_: 0x1406, .. })),
        "{:?}",
        commands_since(&g, from)
    );
    // Halves are rounded from the floats, unclamped.
    let mut halves = [0u8; 2 * 2 * 8];
    read(&mut g, 0, 0, 2, 2, GL_RGBA, GL_HALF_FLOAT_OES, &mut halves);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(halves.chunks(2).all(|h| u16::from_le_bytes([h[0], h[1]]) == 0x3e00));
    // A fixed-point buffer is never read as floats.
    let t8 = texture(&mut g, GL_RGBA, GL_UNSIGNED_BYTE, 2, 2);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t8);
    read(&mut g, 0, 0, 2, 2, GL_RGBA, GL_FLOAT, &mut floats);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn half_float_copies_are_refused() {
    // A Known gap (EXT_color_buffer_half_float Issue 9 supports them):
    // CopyTexImage2D and CopyTexSubImage2D from a floating-point buffer or
    // into a half-float image are refused, never half done.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let half = texture(&mut g, GL_RGBA, GL_HALF_FLOAT_OES, 4, 4);
    let target = texture(&mut g, GL_RGBA, GL_UNSIGNED_BYTE, 4, 4);
    fbo(&mut g);
    attach_tex(&mut g, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, half);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, target)).unwrap();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // From a fixed-point buffer into a half-float image.
    bind_fb(&mut g, 0);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, half)).unwrap();
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn half_float_images_reach_the_executor_as_rgba() {
    // WebGL 2 has no unsized half-float formats and no luminance or alpha
    // float ones, so every half-float image is RGBA in the executor; the
    // model keeps the image's own format.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let from = g.dev.log().len();
    texture(&mut g, GL_LUMINANCE_ALPHA, GL_HALF_FLOAT_OES, 2, 1);
    let (l, a) = (tex::f32_to_half(0.5).to_le_bytes(), tex::f32_to_half(0.25).to_le_bytes());
    let px = [l, a, l, a].concat();
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 2, 1, GL_LUMINANCE_ALPHA, GL_HALF_FLOAT_OES, px.as_ptr()) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let images: Vec<_> = commands_since(&g, from)
        .into_iter()
        .filter_map(|c| match c {
            Command::TextureImage(i) => Some((i.internalformat, i.format, i.type_)),
            Command::TextureSubImage(i) => Some((i.format, i.format, i.type_)),
            _ => None,
        })
        .collect();
    assert_eq!(images, [(GL_RGBA, GL_RGBA, GL_HALF_FLOAT_OES); 2]);
    // The sub-image's bytes are RGBA halves: luminance in red, green and
    // blue, and its alpha.
    let want = [l, l, l, a, l, l, l, a].concat();
    assert!(g.dev.reads().iter().any(|r| r == &want), "{:?}", g.dev.reads());
}
