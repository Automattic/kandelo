//! Copies into OpenGL ES 3.0 sized images over `FakeDevice` (ES 3.0.6
//! §3.8.5): Table 3.16's components, the color buffer's class and
//! encoding, the exact component sizes of its effective internal format,
//! and the records a valid copy sends, which WebGL 2 takes as one copy.

use super::es3::*;
use super::tests::{Gl, diags};
use super::*;
use kgpu_stream::{TexCopySub, TexImage, TextureCopy, TextureCopySub, tex};
use std::sync::Mutex;
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const IO: GLenum = GL_INVALID_OPERATION;
const OK: GLenum = GL_NO_ERROR;

/// A new framebuffer object, bound, whose color attachment 0 is a new
/// `format` renderbuffer of 4x4.
fn color_fbo(g: &mut Gl, format: GLenum) {
    let (mut rb, mut fb) = (0, 0);
    unsafe { gen_renderbuffers(g, 1, &mut rb) };
    state(g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
    renderbuffer_storage(g, GL_RENDERBUFFER, format, 4, 4);
    unsafe { gen_framebuffers(g, 1, &mut fb) };
    state(g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fb)).unwrap();
    framebuffer_renderbuffer(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    assert_eq!(get_error(g), OK, "{format:#x} renderbuffer");
    assert_eq!(check_framebuffer_status(g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE, "{format:#x}");
}

/// A new texture bound to `target`.
fn new_texture(g: &mut Gl, target: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(target, name)).unwrap();
    name
}

/// A 4x4 level 0 image of sized `internalformat`, by Table 3.2's first
/// pair for it.
fn sized_image_2d(g: &mut Gl, internalformat: GLenum) {
    let &(_, format, type_, _) = tex::SIZED_PAIRS.iter().find(|r| r.0 == internalformat).unwrap();
    unsafe { tex_image_2d(g, GL_TEXTURE_2D, 0, internalformat as GLint, 4, 4, 0, format, type_, NULL) };
    assert_eq!(get_error(g), OK, "{internalformat:#x} image");
}

fn exec_of(g: &mut Gl, target: GLenum) -> u32 {
    with_context(g, |c, _| c.gl.bound_texture(target).exec()).unwrap().expect("an executor texture")
}

/// The commands submitted since `from` log entries, flushing first.
fn sent_since(g: &mut Gl, from: usize) -> Vec<Command> {
    super::draw_tests::sent_since(g, from)
}

/// For each color buffer format, the sized internal formats a copy from
/// it gives and the ones it does not, with each one's error: every
/// combination is decided by the driver, as WebGL 2 would fault the
/// context for any it refuses.
const MATRIX: &[(GLenum, &[(GLenum, GLenum)])] = &[
    (GL_RGBA8, &[
        (GL_RGBA8, OK), (GL_RGB8, OK), (GL_RG8, OK), (GL_R8, OK),
        // Sizes that differ from 8 bits.
        (GL_RGB565, IO), (GL_RGBA4, IO), (GL_RGB5_A1, IO), (GL_RGB10_A2, IO),
        // A linear buffer into an sRGB format.
        (GL_SRGB8_ALPHA8, IO), (GL_SRGB8, IO),
        // Fixed point into integers, floats and signed normalized.
        (GL_RGBA8UI, IO), (GL_RGBA8I, IO), (GL_R16F, IO), (GL_RGBA8_SNORM, IO), (GL_R8_SNORM, IO),
        // Table 3.16's depth columns, and RGB9_E5.
        (GL_DEPTH_COMPONENT16, IO), (GL_DEPTH24_STENCIL8, IO), (GL_RGB9_E5, IO),
    ]),
    (GL_RGB565, &[
        (GL_RGB565, OK),
        // Table 3.16: no alpha to give.
        (GL_RGBA8, IO), (GL_RGB5_A1, IO),
        (GL_RGB8, IO), (GL_R8, IO), (GL_RG8, IO),
    ]),
    (GL_RGBA4, &[(GL_RGBA4, OK), (GL_RGBA8, IO), (GL_RGB5_A1, IO), (GL_RGB565, IO)]),
    (GL_RGB5_A1, &[(GL_RGB5_A1, OK), (GL_RGBA4, IO), (GL_RGBA8, IO)]),
    (GL_R8, &[(GL_R8, OK), (GL_RG8, IO), (GL_RGB8, IO), (GL_RGBA8, IO)]),
    (GL_RG8, &[(GL_RG8, OK), (GL_R8, OK), (GL_RGB8, IO)]),
    (GL_RGB10_A2, &[(GL_RGB10_A2, OK), (GL_RGBA8, IO), (GL_RGB8, IO), (GL_RGB10_A2UI, IO)]),
    (GL_SRGB8_ALPHA8, &[(GL_SRGB8_ALPHA8, OK), (GL_SRGB8, OK), (GL_RGBA8, IO), (GL_RGB8, IO)]),
    (GL_RGBA8UI, &[
        (GL_RGBA8UI, OK), (GL_RGB8UI, OK), (GL_RG8UI, OK), (GL_R8UI, OK),
        // Signed into unsigned, other sizes, and fixed point.
        (GL_RGBA8I, IO), (GL_RGBA16UI, IO), (GL_R32UI, IO), (GL_RGBA8, IO), (GL_RGB10_A2UI, IO),
    ]),
    (GL_RGBA8I, &[(GL_RGBA8I, OK), (GL_R8I, OK), (GL_RGBA8UI, IO), (GL_RGBA16I, IO), (GL_RGBA8, IO)]),
    (GL_RG32I, &[(GL_RG32I, OK), (GL_R32I, OK), (GL_RGB32I, IO), (GL_RG16I, IO)]),
    (GL_RGB10_A2UI, &[(GL_RGB10_A2UI, OK), (GL_RGBA8UI, IO), (GL_RGB10_A2, IO)]),
    // GL_EXT_color_buffer_float gives these buffers an effective format.
    (GL_RGBA16F, &[(GL_RGBA16F, OK), (GL_RGB16F, OK), (GL_R16F, OK), (GL_RGBA32F, IO), (GL_RGBA8, IO)]),
    (GL_RGBA32F, &[(GL_RGBA32F, OK), (GL_RG32F, OK), (GL_RGBA16F, IO), (GL_RGB9_E5, IO)]),
    (GL_R11F_G11F_B10F, &[(GL_R11F_G11F_B10F, OK), (GL_RGB16F, IO), (GL_R16F, IO)]),
];

#[test]
fn sized_copy_tex_image_2d_follows_es3_3_8_5() {
    let (mut g, _) = Gl::current_es3(4, 4);
    new_texture(&mut g, GL_TEXTURE_2D);
    for &(buffer, dests) in MATRIX {
        color_fbo(&mut g, buffer);
        for &(internalformat, want) in dests {
            copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, internalformat, 0, 0, 2, 2, 0);
            assert_eq!(get_error(&mut g), want, "{internalformat:#x} from {buffer:#x}");
            if want == OK {
                let level = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap();
                assert_eq!(level.and_then(|l| l.sized()).map(|s| s.internalformat), Some(internalformat));
            }
        }
    }
    assert!(diags().is_empty());
}

#[test]
fn sized_sub_copies_follow_es3_3_8_5() {
    // A sub-copy checks its image's internal format as CopyTexImage2D
    // checks its argument (ES 3.0.6 §3.8.5).
    let (mut g, _) = Gl::current_es3(4, 4);
    for &(buffer, dests) in MATRIX {
        for &(internalformat, want) in dests {
            // A depth image is a 2D texture's too.
            new_texture(&mut g, GL_TEXTURE_2D);
            sized_image_2d(&mut g, internalformat);
            color_fbo(&mut g, buffer);
            copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 1, 1, 0, 0, 2, 2);
            assert_eq!(get_error(&mut g), want, "into {internalformat:#x} from {buffer:#x}");
        }
    }
    // And into a layer of a 3D or 2D array image.
    for (buffer, internalformat, want) in
        [(GL_RGBA8, GL_RGBA8, OK), (GL_RGBA4, GL_RGBA8, IO), (GL_RGBA8UI, GL_R8UI, OK), (GL_RGBA8UI, GL_R8I, IO)]
    {
        new_texture(&mut g, GL_TEXTURE_2D_ARRAY);
        let &(_, format, type_, _) = tex::SIZED_PAIRS.iter().find(|r| r.0 == internalformat).unwrap();
        let ifmt = internalformat as GLint;
        unsafe { tex_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, ifmt, 4, 4, 2, 0, format, type_, NULL) };
        color_fbo(&mut g, buffer);
        copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 1, 0, 0, 2, 2);
        assert_eq!(get_error(&mut g), want, "into an array of {internalformat:#x} from {buffer:#x}");
    }
    assert!(diags().is_empty());
}

#[test]
fn a_sized_copy_sends_the_sized_format() {
    let (mut g, _) = Gl::current_es3(4, 4);
    new_texture(&mut g, GL_TEXTURE_2D);
    color_fbo(&mut g, GL_RGBA8UI);
    let from = g.dev.log().len();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_R8UI, 1, 0, 3, 2, 0);
    assert_eq!(get_error(&mut g), OK);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let copies: Vec<Command> =
        sent_since(&mut g, from).into_iter().filter(|c| matches!(c, Command::TextureCopy(_))).collect();
    assert_eq!(copies, [Command::TextureCopy(TextureCopy {
        texture: exec, face: GL_TEXTURE_2D, level: 0, internalformat: GL_R8UI, x: 1, y: 0, width: 3, height: 2,
        flip_y: false,
    })]);
    // The model holds the sized image with Table 3.2's pair for it.
    let level = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    assert_eq!((level.width, level.height, level.internalformat), (3, 2, GL_R8UI));
    assert_eq!((level.format, level.type_), (GL_RED_INTEGER, GL_UNSIGNED_BYTE));
    // From the pbuffer, an RGBA8 surface: an RGB8 image.
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    let from = g.dev.log().len();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGB8, 0, 0, 2, 2, 0);
    assert_eq!(get_error(&mut g), OK);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::TextureCopy(TextureCopy {
        texture: exec, face: GL_TEXTURE_2D, level: 1, internalformat: GL_RGB8, x: 0, y: 0, width: 2, height: 2,
        flip_y: false,
    })), "{sent:?}");
    // A sized format the surface's sizes do not match sends nothing.
    let from = g.dev.log().len();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGB565, 0, 0, 2, 2, 0);
    assert_eq!(get_error(&mut g), IO);
    assert!(sent_since(&mut g, from).is_empty());
    assert!(diags().is_empty());
}

#[test]
fn sized_sub_copies_send_pairs_of_equal_sizes() {
    // Each is one WebGL 2 copy: the record's pairs compare equal in size
    // (`tex::copy_converts`), a GLES 2.0 pair where one holds the sizes and
    // Table 3.15's pair for the class otherwise.
    let ub = GL_UNSIGNED_BYTE;
    let int = (GL_RGBA_INTEGER, GL_INT);
    let uint = (GL_RGBA_INTEGER, GL_UNSIGNED_INT);
    let ten = (GL_RGBA, GL_UNSIGNED_INT_2_10_10_10_REV);
    let float = (GL_RGBA, GL_FLOAT);
    for (buffer, internalformat, dest, source) in [
        (GL_RGBA8, GL_R8, (GL_RED_EXT, ub), (GL_RGBA, ub)),
        (GL_RGBA8, GL_RGB8, (GL_RGB, ub), (GL_RGBA, ub)),
        (GL_RGB565, GL_RGB565, (GL_RGB, GL_UNSIGNED_SHORT_5_6_5), (GL_RGB, GL_UNSIGNED_SHORT_5_6_5)),
        (GL_SRGB8_ALPHA8, GL_SRGB8, (GL_RGB, ub), (GL_RGBA, ub)),
        (GL_RGB10_A2, GL_RGB10_A2, ten, ten),
        (GL_RGBA8I, GL_RG8I, int, int),
        (GL_RGBA8UI, GL_RGBA8UI, uint, uint),
        (GL_RGB10_A2UI, GL_RGB10_A2UI, uint, uint),
        (GL_RGBA32F, GL_R32F, float, float),
        (GL_RGBA16F, GL_RGBA16F, float, float),
    ] {
        let (mut g, _) = Gl::current_es3(4, 4);
        new_texture(&mut g, GL_TEXTURE_2D);
        sized_image_2d(&mut g, internalformat);
        color_fbo(&mut g, buffer);
        let from = g.dev.log().len();
        copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 1, 2, 0, 1, 3, 2);
        assert_eq!(get_error(&mut g), OK, "into {internalformat:#x} from {buffer:#x}");
        let exec = exec_of(&mut g, GL_TEXTURE_2D);
        let copies: Vec<Command> =
            sent_since(&mut g, from).into_iter().filter(|c| matches!(c, Command::TextureCopySub(_))).collect();
        assert_eq!(copies, [Command::TextureCopySub(TextureCopySub {
            texture: exec, face: GL_TEXTURE_2D, level: 0, xoffset: 1, yoffset: 2, x: 0, y: 1, width: 3, height: 2,
            format: dest.0, type_: dest.1, source_format: source.0, source_type: source.1, flip_y: false,
        })], "into {internalformat:#x} from {buffer:#x}");
        assert!(!tex::copy_converts(source, dest), "{internalformat:#x} from {buffer:#x}");
    }

    // A layer of a 3D image, of floats from a float buffer.
    let (mut g, _) = Gl::current_es3(4, 4);
    new_texture(&mut g, GL_TEXTURE_3D);
    unsafe { tex_image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA32F as GLint, 4, 4, 4, 0, GL_RGBA, GL_FLOAT, NULL) };
    color_fbo(&mut g, GL_RGBA32F);
    let from = g.dev.log().len();
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_3D, 0, 0, 1, 3, 1, 0, 2, 2);
    assert_eq!(get_error(&mut g), OK);
    let exec = exec_of(&mut g, GL_TEXTURE_3D);
    let copies: Vec<Command> =
        sent_since(&mut g, from).into_iter().filter(|c| matches!(c, Command::TexCopySub(_))).collect();
    assert_eq!(copies, [Command::TexCopySub(TexCopySub {
        texture: exec, target: GL_TEXTURE_3D, level: 0, xoffset: 0, yoffset: 1, zoffset: 3, x: 1, y: 0, width: 2,
        height: 2, format: GL_RGBA, type_: GL_FLOAT, source_format: GL_RGBA, source_type: GL_FLOAT, flip_y: false,
    })]);
    // A 2D array of RGBA8 from the pbuffer.
    new_texture(&mut g, GL_TEXTURE_2D_ARRAY);
    unsafe {
        tex_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA8 as GLint, 4, 4, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL)
    };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    let from = g.dev.log().len();
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 1, 0, 0, 4, 4);
    assert_eq!(get_error(&mut g), OK);
    let copies: Vec<Command> =
        sent_since(&mut g, from).into_iter().filter(|c| matches!(c, Command::TexCopySub(_))).collect();
    assert!(matches!(copies[..], [Command::TexCopySub(TexCopySub {
        target: GL_TEXTURE_2D_ARRAY, zoffset: 1, format: GL_RGBA, type_: GL_UNSIGNED_BYTE, source_format: GL_RGBA,
        source_type: GL_UNSIGNED_BYTE, ..
    })]), "{copies:?}");
    assert!(diags().is_empty());
}

#[test]
fn a_sized_copy_from_its_own_image_reads_nothing() {
    // §4.4.4 leaves the texels undefined, and WebGL 2 refuses the copy:
    // CopyTexImage2D re-specifies the image without contents, of its
    // sized format, and a sub-copy leaves it.
    let (mut g, _) = Gl::current_es3(4, 4);
    let t = new_texture(&mut g, GL_TEXTURE_2D);
    sized_image_2d(&mut g, GL_RGBA8);
    let mut fb = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fb) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fb)).unwrap();
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 0);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
    let from = g.dev.log().len();
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(get_error(&mut g), OK);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA8, 0, 0, 2, 2, 0);
    assert_eq!(get_error(&mut g), OK);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::TextureCopy(_) | Command::TextureCopySub(_))), "{sent:?}");
    assert!(sent.contains(&Command::TexImage(TexImage {
        texture: exec, target: GL_TEXTURE_2D, level: 0, internalformat: GL_RGBA8, width: 2, height: 2, depth: 1,
        format: GL_RGBA, type_: GL_UNSIGNED_BYTE, buffer: tex::NO_BUFFER, buffer_offset: 0,
    })), "{sent:?}");

    // A layer of an array image attached: a copy into that layer is left,
    // one into another layer is made.
    let a = new_texture(&mut g, GL_TEXTURE_2D_ARRAY);
    unsafe {
        tex_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA8 as GLint, 4, 4, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL)
    };
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, a, 0, 1);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
    let from = g.dev.log().len();
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 1, 0, 0, 2, 2);
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(get_error(&mut g), OK);
    let layers: Vec<i32> = sent_since(&mut g, from)
        .iter()
        .filter_map(|c| match c {
            Command::TexCopySub(t) => Some(t.zoffset),
            _ => None,
        })
        .collect();
    assert_eq!(layers, [0]);
    assert!(diags().is_empty());
}

#[test]
fn immutable_textures_take_no_sized_copy() {
    let (mut g, _) = Gl::current_es3(4, 4);
    new_texture(&mut g, GL_TEXTURE_2D);
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, 4, 4);
    assert_eq!(get_error(&mut g), OK);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA8, 0, 0, 4, 4, 0);
    assert_eq!(get_error(&mut g), IO);
    // Its images take sub-copies.
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 4, 4);
    assert_eq!(get_error(&mut g), OK);
    assert!(diags().is_empty());
}

#[test]
fn unsized_copies_from_es3_buffers_follow_es3_3_8_5() {
    // sRGB and integer buffers copy into no unsized format (ES 3.0.6
    // §3.8.5): an sRGB buffer only into an sRGB format, an integer one
    // only into integers.
    let (mut g, _) = Gl::current_es3(4, 4);
    new_texture(&mut g, GL_TEXTURE_2D);
    for buffer in [GL_SRGB8_ALPHA8, GL_RGBA8UI, GL_RGBA8I] {
        color_fbo(&mut g, buffer);
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
        assert_eq!(get_error(&mut g), IO, "RGBA from {buffer:#x}");
    }
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL) };
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(get_error(&mut g), IO);
    // Unsized depth and integer formats have no copy (Table 3.16).
    for format in [tex::DEPTH_COMPONENT, GL_RGBA_INTEGER] {
        copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, format, 0, 0, 2, 2, 0);
        assert_eq!(get_error(&mut g), IO, "{format:#x}");
    }
    // An incomplete framebuffer fails a sized copy first.
    let mut fb = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fb) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fb)).unwrap();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA8, 0, 0, 0, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    assert!(diags().is_empty());
    // An RGB10_A2 buffer into an unsized image: ES 3.0.6 §3.8.5 makes it
    // an image of other sizes, which the executor's copy steps cannot.
    color_fbo(&mut g, GL_RGB10_A2);
    diags();
    let shared = Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        copy_tex_image_2d(&mut *g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 2, 2, 0);
    }));
    assert!(r.is_err(), "the copy answered");
    assert_eq!(
        diags(),
        ["kandelo-gl: glCopyTexImage2D: a copy from an RGB10_A2 color buffer into an unsized image not implemented\n"]
    );
}

#[test]
fn an_es2_context_takes_no_sized_copy() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    new_texture(&mut g, GL_TEXTURE_2D);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA8, 0, 0, 2, 2, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}
