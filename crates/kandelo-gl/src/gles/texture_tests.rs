//! Textures and formats over `FakeDevice` (GLES 2.0.25 §3.6-§3.8): the
//! model's errors, the streams it encodes, and the upload bytes the
//! executor would read.

use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::{Call, FakeOp, KGPU_ACCESS_READ};
use kgpu_stream::{TexImage, TexSubImage, TextureCopy, TextureImage, TextureSubImage, tex};
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const FACES: [GLenum; 6] = [
    GL_TEXTURE_CUBE_MAP_POSITIVE_X,
    GL_TEXTURE_CUBE_MAP_NEGATIVE_X,
    GL_TEXTURE_CUBE_MAP_POSITIVE_Y,
    GL_TEXTURE_CUBE_MAP_NEGATIVE_Y,
    GL_TEXTURE_CUBE_MAP_POSITIVE_Z,
    GL_TEXTURE_CUBE_MAP_NEGATIVE_Z,
];

#[allow(clippy::too_many_arguments)]
fn image(g: &mut Gl, target: GLenum, level: i32, ifmt: GLenum, w: i32, h: i32, border: i32, format: GLenum, type_: GLenum, data: *const u8) {
    unsafe { tex_image_2d(g, target, level, ifmt as GLint, w, h, border, format, type_, data) }
}

fn rgba(g: &mut Gl, target: GLenum, level: i32, w: i32, h: i32) {
    image(g, target, level, GL_RGBA, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
}

#[allow(clippy::too_many_arguments)]
fn sub(g: &mut Gl, target: GLenum, level: i32, x: i32, y: i32, w: i32, h: i32, format: GLenum, type_: GLenum, data: *const u8) {
    unsafe { tex_sub_image_2d(g, target, level, x, y, w, h, format, type_, data) }
}

fn error(g: &mut Gl) -> GLenum {
    get_error(g)
}

fn gen_one(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    assert_ne!(name, 0);
    name
}

fn bind(g: &mut Gl, target: GLenum, name: GLuint) {
    state(g, |s| s.bind_texture(target, name)).unwrap();
}

/// The commands of every context submission since `from` log entries.
fn commands_since(g: &Gl, from: usize) -> Vec<Command> {
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

#[test]
fn tex_image_errors_per_3_7() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let max = kgpu_stream::limits::MAX_TEXTURE_SIZE;
    let ub = GL_UNSIGNED_BYTE;
    type Case = (&'static str, GLenum, i32, GLenum, i32, i32, i32, GLenum, GLenum, GLenum);
    let cases: &[Case] = &[
        // §2.5, §3.7.1: enums first.
        ("target", 0, 0, GL_RGB, 1, 1, 0, GL_RGB, ub, GL_INVALID_ENUM),
        ("target is the cube map itself", GL_TEXTURE_CUBE_MAP, 0, GL_RGB, 1, 1, 0, GL_RGB, ub, GL_INVALID_ENUM),
        ("format", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, 0, ub, GL_INVALID_ENUM),
        ("type", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, 0, GL_INVALID_ENUM),
        ("type FLOAT (no OES_texture_float)", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_FLOAT, GL_INVALID_ENUM),
        // Values.
        ("internalformat", GL_TEXTURE_2D, 0, 0, 1, 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("negative level", GL_TEXTURE_2D, -1, GL_RGB, 1, 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("level past log2(max)", GL_TEXTURE_2D, 13, GL_RGB, 1, 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("cube level past log2(max)", GL_TEXTURE_CUBE_MAP_POSITIVE_Y, 13, GL_RGB, 1, 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("negative width", GL_TEXTURE_2D, 0, GL_RGB, -1, 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("negative height", GL_TEXTURE_2D, 0, GL_RGB, 1, -1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("width above max", GL_TEXTURE_2D, 0, GL_RGB, max + 1, 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("height above max at level 1", GL_TEXTURE_2D, 1, GL_RGB, 1, max / 2 + 1, 0, GL_RGB, ub, GL_INVALID_VALUE),
        ("border 1", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 1, GL_RGB, ub, GL_INVALID_VALUE),
        ("border -1", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, -1, GL_RGB, ub, GL_INVALID_VALUE),
        ("non-square cube face", GL_TEXTURE_CUBE_MAP_NEGATIVE_Z, 0, GL_RGB, 1, 2, 0, GL_RGB, ub, GL_INVALID_VALUE),
        // Operations.
        ("internalformat != format", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGBA, ub, GL_INVALID_OPERATION),
        ("RGB with 4444", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_UNSIGNED_SHORT_4_4_4_4, GL_INVALID_OPERATION),
        ("RGB with 5551", GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_UNSIGNED_SHORT_5_5_5_1, GL_INVALID_OPERATION),
        ("RGBA with 565", GL_TEXTURE_2D, 0, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_SHORT_5_6_5, GL_INVALID_OPERATION),
        ("LUMINANCE with 565", GL_TEXTURE_2D, 0, GL_LUMINANCE, 1, 1, 0, GL_LUMINANCE, GL_UNSIGNED_SHORT_5_6_5, GL_INVALID_OPERATION),
    ];
    flush(&mut g);
    let calls = g.dev.calls();
    for &(what, target, level, ifmt, w, h, border, format, type_, want) in cases {
        image(&mut g, target, level, ifmt, w, h, border, format, type_, NULL);
        assert_eq!(error(&mut g), want, "{what}");
    }
    // A refused call changes nothing: no level was specified, nothing
    // was encoded.
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "refusals encode nothing");
    // Every valid pair, at the edges.
    for &(format, type_, _) in &tex::PIXEL_FORMATS {
        image(&mut g, GL_TEXTURE_2D, 0, format, max, 1, 0, format, type_, NULL);
        assert_eq!(error(&mut g), GL_NO_ERROR, "{format:#x}/{type_:#x}");
    }
    image(&mut g, GL_TEXTURE_2D, 12, GL_ALPHA, 1, 1, 0, GL_ALPHA, ub, NULL);
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 3, 5, 0, GL_RGB, ub, NULL);
    image(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, GL_RGB, 0, 0, 0, GL_RGB, ub, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);

    // TexSubImage2D (§3.7.2): the same enums and pairs; the region inside
    // a specified image; its format the image's.
    rgba(&mut g, GL_TEXTURE_2D, 0, 16, 16);
    type SubCase = (&'static str, GLenum, i32, i32, i32, i32, i32, GLenum, GLenum, GLenum);
    let sub_cases: &[SubCase] = &[
        ("target", 0, 0, 0, 0, 0, 0, GL_RGBA, ub, GL_INVALID_ENUM),
        ("format", GL_TEXTURE_2D, 0, 0, 0, 0, 0, 0, ub, GL_INVALID_ENUM),
        ("type", GL_TEXTURE_2D, 0, 0, 0, 0, 0, GL_RGB, 0, GL_INVALID_ENUM),
        ("negative level", GL_TEXTURE_2D, -1, 0, 0, 0, 0, GL_RGBA, ub, GL_INVALID_VALUE),
        ("level past log2(max)", GL_TEXTURE_2D, 13, 0, 0, 0, 0, GL_RGBA, ub, GL_INVALID_VALUE),
        ("negative x", GL_TEXTURE_2D, 0, -1, 0, 0, 0, GL_RGBA, ub, GL_INVALID_VALUE),
        ("negative y", GL_TEXTURE_2D, 0, 0, -1, 0, 0, GL_RGBA, ub, GL_INVALID_VALUE),
        ("x + w > width", GL_TEXTURE_2D, 0, 8, 4, 10, 10, GL_RGBA, ub, GL_INVALID_VALUE),
        ("y + h > height", GL_TEXTURE_2D, 0, 4, 8, 10, 10, GL_RGBA, ub, GL_INVALID_VALUE),
        ("negative width", GL_TEXTURE_2D, 0, 0, 0, -1, 0, GL_RGBA, ub, GL_INVALID_VALUE),
        ("RGBA with 565", GL_TEXTURE_2D, 0, 0, 0, 0, 0, GL_RGBA, GL_UNSIGNED_SHORT_5_6_5, GL_INVALID_OPERATION),
        ("RGB with 4444", GL_TEXTURE_2D, 0, 0, 0, 0, 0, GL_RGB, GL_UNSIGNED_SHORT_4_4_4_4, GL_INVALID_OPERATION),
        ("format != the image's", GL_TEXTURE_2D, 0, 0, 0, 0, 0, GL_RGB, ub, GL_INVALID_OPERATION),
        ("an unspecified level", GL_TEXTURE_2D, 1, 0, 0, 0, 0, GL_RGBA, ub, GL_INVALID_OPERATION),
    ];
    for &(what, target, level, x, y, w, h, format, type_, want) in sub_cases {
        sub(&mut g, target, level, x, y, w, h, format, type_, NULL);
        assert_eq!(error(&mut g), want, "sub: {what}");
    }
    sub(&mut g, GL_TEXTURE_2D, 0, 16, 16, 0, 0, GL_RGBA, ub, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR, "an empty region at the far corner");

    // Copies (§3.7.2) read the framebuffer; a framebuffer object has no
    // attachments yet, so it is incomplete.
    copy_tex_image_2d(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, GL_RGB, 0, 0, 16, 17, 0);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "non-square cube copy");
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 4, 4, 0);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "copy internalformat");
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 0, 0, 4, 4, 1);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "copy border");
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 8, 8, 0, 0, 10, 10);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "copy region outside");
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 5)).unwrap();
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 0, 0, 4, 4, 0);
    assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 0, 0);
    assert_eq!(error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();

    // §3.7.3: an ES 2.0 context offers no compressed formats, so every
    // compressed call names an unsupported internal format.
    unsafe {
        compressed_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 0, NULL);
        assert_eq!(error(&mut g), GL_INVALID_ENUM);
        compressed_tex_image_2d(&mut g, 0, -1, 0x83F0, -1, -1, 1, -1, NULL);
        assert_eq!(error(&mut g), GL_INVALID_ENUM);
        compressed_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 0x83F0, 0, NULL);
        assert_eq!(error(&mut g), GL_INVALID_ENUM);
    }
    // §2.5: negative counts.
    unsafe { gen_textures(&mut g, -1, core::ptr::null_mut()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    unsafe { delete_textures(&mut g, -1, core::ptr::null()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}

/// The bytes the device saw in the READ buffers of every submission, in
/// order.
fn uploads(g: &Gl) -> Vec<Vec<u8>> {
    g.dev.reads().to_vec()
}

#[test]
fn unpack_alignment_repacks_rows() {
    for (format, bpp) in [(GL_RGB, 3usize), (GL_LUMINANCE, 1)] {
        for alignment in [1usize, 2, 4, 8] {
            for width in [1usize, 3, 5] {
                let (mut g, _) = Gl::current_pbuffer(4, 4);
                state(&mut g, |s| s.pixel_store(GL_UNPACK_ALIGNMENT, alignment as i32)).unwrap();
                let height = 3;
                let row = width * bpp;
                let stride = row.next_multiple_of(alignment);
                // Row r, byte b is r * 16 + b; padding is 0xEE.
                let mut client = vec![0xEE_u8; stride * (height - 1) + row];
                for r in 0..height {
                    for b in 0..row {
                        client[r * stride + b] = (r * 16 + b) as u8;
                    }
                }
                let before = g.dev.reads().len();
                image(&mut g, GL_TEXTURE_2D, 0, format, width as i32, height as i32, 0, format, GL_UNSIGNED_BYTE, client.as_ptr());
                assert_eq!(error(&mut g), GL_NO_ERROR);
                flush(&mut g);
                let tight: Vec<u8> = (0..height).flat_map(|r| (0..row).map(move |b| (r * 16 + b) as u8)).collect();
                assert_eq!(uploads(&g)[before..], [tight.clone()], "{format:#x} align {alignment} width {width}");
                // TexSubImage2D repacks the same way.
                let before = g.dev.reads().len();
                sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, width as i32, height as i32, format, GL_UNSIGNED_BYTE, client.as_ptr());
                assert_eq!(error(&mut g), GL_NO_ERROR);
                flush(&mut g);
                assert_eq!(uploads(&g)[before..], [tight], "sub {format:#x} align {alignment} width {width}");
            }
        }
    }
}

#[test]
fn client_memory_overwritten_after_call_is_not_seen() {
    // Plan review focus 1: the application may reuse its pointer as soon
    // as the call returns, and the GPU reads the upload later.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut client = vec![7u8; 2 * 2 * 4];
    let client_addr = client.as_ptr() as u64;
    rgba(&mut g, GL_TEXTURE_2D, 0, 2, 2);
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, client.as_ptr());
    client.fill(0x55);
    sub(&mut g, GL_TEXTURE_2D, 0, 1, 1, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, client.as_ptr());
    client.fill(0x99);
    drop(client);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // Several flushes later (FakeDevice checks every unread stream and
    // upload at each), the device reads what each call saw.
    for _ in 0..3 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    assert_eq!(uploads(&g), [vec![7u8; 16], vec![0x55; 4]]);
    // The uploads were staged, not the caller's memory.
    let reads: Vec<Buffer> =
        g.submits().into_iter().flat_map(|(_, b)| b).filter(|b| b.access == KGPU_ACCESS_READ).collect();
    // Both in the submission's one staging arena entry (slice review S1).
    assert_eq!(reads.len(), 1);
    assert!(reads.iter().all(|b| b.addr != client_addr));
    // Staging copies are held until their submission retires.
    finish(&mut g);
    assert!(diags().is_empty());
}

#[test]
fn texture_streams_are_lowered_and_lazy() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    // The surface's own records go first.
    flush(&mut g);
    let from = g.dev.log().len();
    // dEQP's per-case reset: 0x0 images with no data and the initial
    // parameters on every unit's default textures. The executor's state
    // already equals that, so nothing is encoded.
    for unit in 0..state::TEXTURE_UNITS as GLenum {
        state(&mut g, |s| s.active_texture(GL_TEXTURE0 + unit)).unwrap();
        bind(&mut g, GL_TEXTURE_2D, 0);
        rgba(&mut g, GL_TEXTURE_2D, 0, 0, 0);
        for (pname, value) in [(GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_LINEAR), (GL_TEXTURE_MAG_FILTER, GL_LINEAR), (GL_TEXTURE_WRAP_S, GL_REPEAT), (GL_TEXTURE_WRAP_T, GL_REPEAT)] {
            tex_parameter_i(&mut g, GL_TEXTURE_2D, pname, value as GLint);
        }
        bind(&mut g, GL_TEXTURE_CUBE_MAP, 0);
        for face in FACES {
            rgba(&mut g, face, 0, 0, 0);
        }
        tex_parameter_i(&mut g, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_LINEAR as GLint);
    }
    state(&mut g, |s| s.active_texture(GL_TEXTURE0)).unwrap();
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(commands_since(&g, from), [], "the reset encodes nothing");

    // A real image creates the executor's texture (named by the driver,
    // not the GL name), sends the parameters that differ, and uploads.
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR as GLint);
    let data = [1u8, 2, 3, 4, 5, 6];
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 2, 1, 0, GL_RGB, GL_UNSIGNED_BYTE, data.as_ptr());
    image(&mut g, GL_TEXTURE_2D, 1, GL_RGB, 1, 1, 0, GL_RGB, GL_UNSIGNED_BYTE, NULL);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_MIRRORED_REPEAT as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_MIRRORED_REPEAT as GLint);
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 1, 0, 2, 3, 1, 1);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(error(&mut g), GL_NO_ERROR, "2 and 1 are powers of two");
    let from = g.dev.log().len();
    flush(&mut g);
    let rgb = |level, w, h, buffer| TextureImage {
        texture: 1, face: tex::TEXTURE_2D, level, internalformat: tex::RGB, width: w, height: h, format: tex::RGB,
        type_: tex::UNSIGNED_BYTE, buffer,
        buffer_offset: 0,
    };
    assert_eq!(commands_since(&g, from), [
        Command::TextureCreate { texture: 1, target: tex::TEXTURE_2D },
        Command::TextureParam { texture: 1, pname: tex::TEXTURE_WRAP_S, value: tex::CLAMP_TO_EDGE },
        Command::TextureImage(rgb(0, 2, 1, 0)),
        Command::TextureImage(rgb(1, 1, 1, tex::NO_BUFFER)),
        Command::TextureParam { texture: 1, pname: tex::TEXTURE_WRAP_T, value: tex::MIRRORED_REPEAT },
        Command::TextureCopySub(kgpu_stream::TextureCopySub {
            texture: 1, face: tex::TEXTURE_2D, level: 0, xoffset: 1, yoffset: 0, x: 2, y: 3, width: 1, height: 1,
            format: tex::RGB, type_: tex::UNSIGNED_BYTE, source_format: tex::RGBA, source_type: tex::UNSIGNED_BYTE, flip_y: false }),
        Command::GenerateMipmap { texture: 1 },
    ]);
    // A copy of the surface into a cube face, and a deletion.
    let cube = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, cube);
    copy_tex_image_2d(&mut g, GL_TEXTURE_CUBE_MAP_NEGATIVE_Y, 0, GL_LUMINANCE, 1, 1, 2, 2, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    unsafe { delete_textures(&mut g, 1, &cube) };
    let from = g.dev.log().len();
    flush(&mut g);
    assert_eq!(commands_since(&g, from), [
        Command::TextureCreate { texture: 2, target: tex::TEXTURE_CUBE_MAP },
        Command::TextureCopy(TextureCopy {
            texture: 2, face: GL_TEXTURE_CUBE_MAP_NEGATIVE_Y, level: 0, internalformat: tex::LUMINANCE, x: 1, y: 1, width: 2,
            height: 2, flip_y: false }),
        Command::TextureDestroy { texture: 2 },
    ]);
}

#[test]
fn sub_image_of_another_type_is_converted() {
    // GLES 2.0 lets TexSubImage2D use any type matching the format;
    // WebGL 2 takes only the image's own, so the driver converts.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    rgba(&mut g, GL_TEXTURE_2D, 0, 2, 1);
    // 4444: 0xF00F is red 15, green 0, blue 0, alpha 15; 0x8421 is 8, 4, 2, 1.
    let packed: [u16; 2] = [0xF00F, 0x8421];
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 2, 1, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, packed.as_ptr().cast());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let x = |v: u32| ((v * 255 + 7) / 15) as u8;
    assert_eq!(uploads(&g), [vec![255, 0, 0, 255, x(8), x(4), x(2), x(1)]]);
    let subs: Vec<TextureSubImage> = g.submits().iter().flat_map(|(c, _)| c.clone()).filter_map(|c| match c {
        Command::TextureSubImage(s) => Some(s),
        _ => None,
    }).collect();
    assert_eq!(subs[0].type_, tex::UNSIGNED_BYTE);
    // And bytes into a 565 image.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, NULL);
    let bytes = [255u8, 128, 0];
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_RGB, GL_UNSIGNED_BYTE, bytes.as_ptr());
    flush(&mut g);
    // 255 -> 31, 128 -> round(128 * 63 / 255) = 32, 0 -> 0.
    let value: u16 = (31 << 11) | (32 << 5);
    assert_eq!(uploads(&g), [value.to_le_bytes().to_vec()]);
}

#[test]
fn cube_completeness() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let cube = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, cube);
    let texture = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_CUBE_MAP).clone()).unwrap();
    assert!(!texture(&mut g).cube_complete(), "no faces");
    for face in &FACES[..5] {
        rgba(&mut g, *face, 0, 16, 16);
    }
    assert!(!texture(&mut g).cube_complete(), "five faces");
    image(&mut g, FACES[5], 0, GL_RGB, 16, 16, 0, GL_RGB, GL_UNSIGNED_BYTE, NULL);
    assert!(!texture(&mut g).cube_complete(), "a face of another format");
    rgba(&mut g, FACES[5], 0, 32, 32);
    assert!(!texture(&mut g).cube_complete(), "a face of another size");
    generate_mipmap_target(&mut g, GL_TEXTURE_CUBE_MAP);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION, "§3.7.11: not cube complete");
    image(&mut g, FACES[5], 0, GL_RGBA, 16, 16, 0, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, NULL);
    assert!(!texture(&mut g).cube_complete(), "a face of another type");
    rgba(&mut g, FACES[5], 0, 16, 16);
    let t = texture(&mut g);
    assert!(t.cube_complete());
    // The default filter needs mipmaps, which the faces lack.
    assert!(!t.mipmap_cube_complete());
    assert!(!t.sampling_complete());
    generate_mipmap_target(&mut g, GL_TEXTURE_CUBE_MAP);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let t = texture(&mut g);
    assert!(t.mipmap_cube_complete() && t.sampling_complete());
    // A 2D texture: complete with all levels, or with a non-mipmap filter.
    let flat = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, flat);
    rgba(&mut g, GL_TEXTURE_2D, 0, 4, 2);
    rgba(&mut g, GL_TEXTURE_2D, 1, 2, 1);
    let t2 = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_2D).clone()).unwrap();
    assert!(!t2(&mut g).sampling_complete(), "level 2 missing");
    rgba(&mut g, GL_TEXTURE_2D, 2, 1, 1);
    assert!(t2(&mut g).sampling_complete());
    rgba(&mut g, GL_TEXTURE_2D, 2, 2, 2);
    assert!(!t2(&mut g).sampling_complete(), "level 2 the wrong size");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
    assert!(t2(&mut g).sampling_complete(), "only level 0 is used");
    rgba(&mut g, GL_TEXTURE_2D, 0, 0, 0);
    assert!(!t2(&mut g).sampling_complete(), "§3.7.10: a zero-size level 0");
}

#[test]
fn oes_texture_npot_lifts_es2_power_of_two_rules() {
    // GL_OES_texture_npot (Rust GPU slice 7 Task 7): LÖVE allocates every
    // level of a mipmapped image with glTexImage2D, halving each size and
    // flooring at 1 (OpenGL::rawTexStorage), even for an NPOT image, and
    // BYTEPATH's assets are NPOT. ES 2.0 alone refused level 1 of a 300 x
    // 200 image with GL_INVALID_VALUE, and LÖVE failed the image.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let extensions = get_string(&mut g, GL_EXTENSIONS).expect("extensions").to_str().unwrap();
    assert!(extensions.split(' ').any(|e| e == "GL_OES_texture_npot"), "{extensions}");
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    let (mut w, mut h) = (300, 200);
    let mut want = Vec::new();
    for level in 0..9 {
        image(&mut g, GL_TEXTURE_2D, level, GL_RGBA, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
        assert_eq!(error(&mut g), GL_NO_ERROR, "level {level}: {w}x{h}");
        want.push((w, h));
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
    }
    let t = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_2D).clone()).unwrap();
    assert_eq!(t(&mut g).levels(0), want);
    // Sampling needs no clamp and allows mipmap filters: the initial REPEAT
    // wraps and NEAREST_MIPMAP_LINEAR filter make it complete.
    assert!(t(&mut g).sampling_complete(), "mipmapped NPOT with REPEAT");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_MIRRORED_REPEAT as GLint);
    assert!(t(&mut g).sampling_complete(), "MIRRORED_REPEAT");
    // A level of the wrong size still breaks the chain (§3.7.10).
    image(&mut g, GL_TEXTURE_2D, 3, GL_RGBA, 38, 25, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(!t(&mut g).sampling_complete(), "level 3 the wrong size");

    // GenerateMipmap takes an NPOT level 0 and makes floor(size / 2^i).
    let from = g.dev.log().len();
    for (w, h, levels) in [
        (257, 256, vec![(257, 256), (128, 128), (64, 64), (32, 32), (16, 16), (8, 8), (4, 4), (2, 2), (1, 1)]),
        (3, 5, vec![(3, 5), (1, 2), (1, 1)]),
        (4, 2, vec![(4, 2), (2, 1), (1, 1)]),
    ] {
        // A fresh texture each: levels past the chain a later base makes
        // keep their images (§3.7.11 replaces levels 1 to q only).
        let fresh = gen_one(&mut g);
        bind(&mut g, GL_TEXTURE_2D, fresh);
        image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, w, h, 0, GL_RGB, GL_UNSIGNED_BYTE, NULL);
        generate_mipmap_target(&mut g, GL_TEXTURE_2D);
        assert_eq!(error(&mut g), GL_NO_ERROR, "{w}x{h}");
        assert_eq!(t(&mut g).levels(0), levels, "{w}x{h}");
    }
    flush(&mut g);
    assert!(commands_since(&g, from).iter().any(|c| matches!(c, Command::GenerateMipmap { .. })));
    // No level 0 at all, or a zero-size one, still has nothing to generate.
    let empty = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, empty);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    rgba(&mut g, GL_TEXTURE_2D, 0, 0, 0);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    generate_mipmap_target(&mut g, 0);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
}

#[test]
fn oes_texture_npot_copy_and_cube_levels() {
    // The other image paths GL_OES_texture_npot opens (Tasks 6b-8 review
    // M1): glCopyTexImage2D at an NPOT level above 0 (the shared size
    // check), and cube maps, whose faces stay square but may be NPOT.
    let (mut g, _) = Gl::current_pbuffer(8, 8);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    rgba(&mut g, GL_TEXTURE_2D, 0, 6, 3);
    super::texture::copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA, 0, 0, 3, 1, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR, "copy into NPOT level 1");
    super::texture::copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 2, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR, "copy into level 2");
    let t = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_2D).clone()).unwrap();
    assert_eq!(t(&mut g).levels(0), [(6, 3), (3, 1), (1, 1)]);
    assert!(t(&mut g).sampling_complete(), "copied NPOT chain with REPEAT and mipmaps");
    // A copied level of the wrong size breaks the chain, as an upload does.
    super::texture::copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA, 0, 0, 2, 1, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(!t(&mut g).sampling_complete(), "level 1 the wrong size");

    // Cube faces: NPOT levels upload, GenerateMipmap makes floor(size / 2^i)
    // on every face, and a mipmapped NPOT cube with REPEAT is complete.
    let cube = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, cube);
    let faces = (0..6).map(|i| GL_TEXTURE_CUBE_MAP_POSITIVE_X + i);
    for face in faces.clone() {
        image(&mut g, face, 0, GL_RGBA, 6, 6, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
        image(&mut g, face, 1, GL_RGBA, 3, 3, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
        assert_eq!(error(&mut g), GL_NO_ERROR, "face {face:#x}");
    }
    let c = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_CUBE_MAP).clone()).unwrap();
    assert!(!c(&mut g).sampling_complete(), "level 2 missing");
    for face in faces.clone() {
        image(&mut g, face, 2, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    }
    assert!(c(&mut g).mipmap_cube_complete() && c(&mut g).sampling_complete(), "NPOT cube, all levels");
    // A face still has to be square (§3.7.1), NPOT or not.
    image(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, GL_RGBA, 6, 5, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "a non-square face");
    let fresh = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, fresh);
    for face in faces.clone() {
        image(&mut g, face, 0, GL_RGBA, 5, 5, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    }
    generate_mipmap_target(&mut g, GL_TEXTURE_CUBE_MAP);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    for face in 0..6 {
        assert_eq!(c(&mut g).levels(face), [(5, 5), (2, 2), (1, 1)], "face {face}");
    }
    assert!(c(&mut g).sampling_complete(), "generated NPOT cube");
}

#[test]
fn tex_parameter_queries() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let get = |g: &mut Gl, target: GLenum, pname: GLenum| -> (Vec<i32>, Vec<f32>) {
        let v = get_tex_parameter(g, target, pname).expect("a value");
        let (i, n) = v.integers();
        let (f, m) = v.floats();
        (i[..n].to_vec(), f[..m].to_vec())
    };
    for target in [GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP] {
        // §3.7.12's initial values.
        for (pname, initial) in [
            (GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_LINEAR),
            (GL_TEXTURE_MAG_FILTER, GL_LINEAR),
            (GL_TEXTURE_WRAP_S, GL_REPEAT),
            (GL_TEXTURE_WRAP_T, GL_REPEAT),
        ] {
            assert_eq!(get(&mut g, target, pname), (vec![initial as i32], vec![initial as f32]));
        }
        // Each form sets each legal value.
        for (pname, values) in [
            (GL_TEXTURE_MIN_FILTER, &[GL_NEAREST, GL_LINEAR, GL_NEAREST_MIPMAP_NEAREST, GL_LINEAR_MIPMAP_NEAREST, GL_NEAREST_MIPMAP_LINEAR, GL_LINEAR_MIPMAP_LINEAR][..]),
            (GL_TEXTURE_MAG_FILTER, &[GL_NEAREST, GL_LINEAR][..]),
            (GL_TEXTURE_WRAP_S, &[GL_CLAMP_TO_EDGE, GL_MIRRORED_REPEAT, GL_REPEAT][..]),
            (GL_TEXTURE_WRAP_T, &[GL_CLAMP_TO_EDGE, GL_MIRRORED_REPEAT, GL_REPEAT][..]),
        ] {
            for &v in values {
                tex_parameter_i(&mut g, target, pname, v as GLint);
                assert_eq!(get(&mut g, target, pname).0, [v as i32]);
                tex_parameter_f(&mut g, target, pname, v as GLfloat);
                assert_eq!(get(&mut g, target, pname).0, [v as i32]);
            }
        }
        assert_eq!(error(&mut g), GL_NO_ERROR);
    }
    // Errors: target, pname, value, a fractional float; none changes state.
    let before = get(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER);
    for (target, pname, value) in [
        (0, GL_TEXTURE_MIN_FILTER, GL_LINEAR as f32),
        (GL_TEXTURE_CUBE_MAP_POSITIVE_X, GL_TEXTURE_MIN_FILTER, GL_LINEAR as f32),
        (GL_TEXTURE_2D, 0, GL_LINEAR as f32),
        (GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, 0.0),
        (GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_REPEAT as f32),
        (GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_NEAREST as f32),
        (GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR as f32 + 0.5),
    ] {
        tex_parameter_f(&mut g, target, pname, value);
        assert_eq!(error(&mut g), GL_INVALID_ENUM, "{target:#x} {pname:#x} {value}");
    }
    assert_eq!(get(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER), before);
    assert!(get_tex_parameter(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BINDING_2D).is_none());
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert!(get_tex_parameter(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, GL_TEXTURE_WRAP_S).is_none());
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // Parameters belong to the bound object: a named texture starts at the
    // initial values, and the default texture keeps its own.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE as GLint);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    assert_eq!(get(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S).0, [GL_REPEAT as i32]);
    bind(&mut g, GL_TEXTURE_2D, 0);
    assert_eq!(get(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S).0, [GL_CLAMP_TO_EDGE as i32]);
}

#[test]
fn delete_bound_texture_unbinds_all_units() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut names = [0; 3];
    unsafe { gen_textures(&mut g, 3, names.as_mut_ptr()) };
    let [a, b, c] = names;
    assert!(a != b && b != c && a != c && a != 0);
    // A generated name is not a texture until bound (§3.7.13, §6.1.4).
    assert_eq!(is_texture(&mut g, a), GL_FALSE);
    for unit in [0, 3, 31] {
        state(&mut g, |s| s.active_texture(GL_TEXTURE0 + unit)).unwrap();
        bind(&mut g, GL_TEXTURE_2D, a);
        bind(&mut g, GL_TEXTURE_CUBE_MAP, b);
    }
    assert_eq!((is_texture(&mut g, a), is_texture(&mut g, b), is_texture(&mut g, c)), (GL_TRUE, GL_TRUE, GL_FALSE));
    let deleted = [a, 0, 12345, b];
    unsafe { delete_textures(&mut g, 4, deleted.as_ptr()) };
    assert_eq!(error(&mut g), GL_NO_ERROR, "0 and unused names are ignored");
    for unit in [0, 3, 31, 5] {
        state(&mut g, |s| s.active_texture(GL_TEXTURE0 + unit)).unwrap();
        assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_2D), [0], "unit {unit}");
        assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_CUBE_MAP), [0], "unit {unit}");
    }
    assert_eq!((is_texture(&mut g, a), is_texture(&mut g, b)), (GL_FALSE, GL_FALSE));
    // Their names are unused again: a later bind creates a fresh texture,
    // of either target.
    bind(&mut g, GL_TEXTURE_CUBE_MAP, a);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // GenTextures never returns a name in use, nor one it reserved.
    let mut more = [0; 4];
    unsafe { gen_textures(&mut g, 4, more.as_mut_ptr()) };
    assert!(!more.contains(&a) && !more.contains(&c));
    // A reserved name deleted before any bind is released too.
    unsafe { delete_textures(&mut g, 1, &c) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

#[test]
fn queries_make_no_device_calls() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    rgba(&mut g, GL_TEXTURE_2D, 0, 4, 4);
    flush(&mut g);
    let calls = g.dev.calls();
    let mut more = [0; 8];
    unsafe { gen_textures(&mut g, 8, more.as_mut_ptr()) };
    let _ = is_texture(&mut g, name);
    let _ = is_texture(&mut g, more[0]);
    for pname in [GL_TEXTURE_MIN_FILTER, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_WRAP_S, GL_TEXTURE_WRAP_T] {
        let _ = get_tex_parameter(&mut g, GL_TEXTURE_2D, pname);
        let _ = get_tex_parameter(&mut g, GL_TEXTURE_CUBE_MAP, pname);
    }
    let _ = ints(&mut g, GL_TEXTURE_BINDING_2D);
    // Errors, and calls that change nothing the executor holds, make none.
    rgba(&mut g, 0, 0, 1, 1);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_REPEAT as GLint);
    let _ = error(&mut g);
    assert_eq!(g.dev.calls(), calls);
}

#[test]
fn a_lost_context_uploads_nothing() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    g.dev.fail_next(FakeOp::Submit, -5);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    let _ = diags();
    let calls = g.dev.calls();
    let data = [0u8; 4];
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, data.as_ptr());
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls);
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

// Framebuffer object names and completeness, only as far as texture
// copies need them (dEQP's copy*_incomplete_framebuffer cases): objects
// have no attachments until the framebuffer task models them.

#[test]
fn framebuffer_names_and_status() {
    const FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
    const MISSING_ATTACHMENT: GLenum = 0x8CD7;
    const UNDEFINED_OES: GLenum = 0x8219;
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut fbos = [0; 2];
    unsafe { gen_framebuffers(&mut g, 2, fbos.as_mut_ptr()) };
    assert!(fbos[0] != 0 && fbos[1] != 0 && fbos[0] != fbos[1]);
    assert_eq!(is_framebuffer(&mut g, fbos[0]), GL_FALSE, "not one until bound");
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), FRAMEBUFFER_COMPLETE, "the default one");
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbos[0])).unwrap();
    assert_eq!(is_framebuffer(&mut g, fbos[0]), GL_TRUE);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), MISSING_ATTACHMENT);
    assert_eq!(check_framebuffer_status(&mut g, GL_RENDERBUFFER), 0);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // Deleting the bound one binds 0 (§4.4.1); 0 and unused names are
    // ignored.
    let deleted = [0, fbos[0], 999];
    unsafe { delete_framebuffers(&mut g, 3, deleted.as_ptr()) };
    assert_eq!(ints(&mut g, GL_FRAMEBUFFER_BINDING), [0]);
    assert_eq!(is_framebuffer(&mut g, fbos[0]), GL_FALSE);
    unsafe { gen_framebuffers(&mut g, -1, core::ptr::null_mut()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    unsafe { delete_framebuffers(&mut g, -1, core::ptr::null()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    let mut more = [0; 3];
    unsafe { gen_framebuffers(&mut g, 3, more.as_mut_ptr()) };
    assert!(!more.contains(&fbos[1]), "a reserved name is not returned again");
    // Surfaceless, the default framebuffer does not exist
    // (GL_OES_surfaceless_context).
    let mut g = Gl::current_surfaceless();
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), UNDEFINED_OES);
    assert!(diags().is_empty());
}

#[test]
fn executor_texture_limit_is_out_of_memory() {
    // The executor holds at most tex::MAX_TEXTURES textures per context and
    // faults a stream that creates more; the driver answers
    // GL_OUT_OF_MEMORY instead, and changes nothing.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let max = kgpu_stream::tex::MAX_TEXTURES;
    state(&mut g, |s| s.exec_textures_mut().set_live(max - 1)).unwrap();
    let a = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, a);
    rgba(&mut g, GL_TEXTURE_2D, 0, 1, 1);
    assert_eq!(error(&mut g), GL_NO_ERROR, "the last one fits");
    let b = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, b);
    flush(&mut g);
    let calls = g.dev.calls();
    rgba(&mut g, GL_TEXTURE_2D, 0, 1, 1);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap(), None);
    // A 0x0 image needs no executor texture, so it is still specified.
    rgba(&mut g, GL_TEXTURE_2D, 0, 0, 0);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "nothing encoded");
    // Deleting one with an executor texture makes room.
    unsafe { delete_textures(&mut g, 1, &a) };
    rgba(&mut g, GL_TEXTURE_2D, 0, 1, 1);
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

// ---- GL_EXT_texture_format_BGRA8888, GL_EXT_unpack_subimage and ----
// ---- GL_OES_EGL_image_external (slice 7 Task 1, ruling J3) ----

/// The (internalformat, format, type) of every image record in `commands`,
/// and the (format, type) of every sub-image record, as the executor gets
/// them.
fn image_records(commands: &[Command]) -> Vec<(GLenum, GLenum, GLenum)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::TextureImage(TextureImage { internalformat, format, type_, .. }) => Some((*internalformat, *format, *type_)),
            Command::TextureSubImage(TextureSubImage { format, type_, .. }) => Some((0, *format, *type_)),
            _ => None,
        })
        .collect()
}

/// BGRA pixels as the stream carries them: each one's blue and red swapped.
fn swizzled(bgra: &[u8]) -> Vec<u8> {
    bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()
}

#[test]
fn bgra_upload_swizzles_in_staging() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    flush(&mut g);
    // A 3x2 image, 12-byte rows (already 4-aligned): pixel i is
    // (B, G, R, A) = (4i, 4i+1, 4i+2, 4i+3).
    let client: Vec<u8> = (0..24).collect();
    let (calls, reads, from) = (g.dev.calls(), g.dev.reads().len(), g.dev.log().len());
    image(&mut g, GL_TEXTURE_2D, 0, GL_BGRA_EXT, 3, 2, 0, GL_BGRA_EXT, GL_UNSIGNED_BYTE, client.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert_eq!(g.dev.calls(), calls, "a BGRA upload makes no kgpu call before a flush");
    flush(&mut g);
    assert_eq!(uploads(&g)[reads..], [swizzled(&client)]);
    // The executor's image is RGBA bytes: WebGL 2 has no BGRA.
    let rgba = (GL_RGBA, GL_RGBA, GL_UNSIGNED_BYTE);
    assert_eq!(image_records(&commands_since(&g, from)), [rgba]);
    // A sub-image of the BGRA image is swizzled the same way.
    let px: [u8; 8] = [10, 20, 30, 40, 50, 60, 70, 80];
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    sub(&mut g, GL_TEXTURE_2D, 0, 1, 1, 2, 1, GL_BGRA_EXT, GL_UNSIGNED_BYTE, px.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(uploads(&g)[reads..], [vec![30, 20, 10, 40, 70, 60, 50, 80]]);
    assert_eq!(image_records(&commands_since(&g, from)), [(0, GL_RGBA, GL_UNSIGNED_BYTE)]);
    // Revision 1.4's sized internal format names the same image.
    image(&mut g, GL_TEXTURE_2D, 0, GL_BGRA8_EXT, 1, 1, 0, GL_BGRA_EXT, GL_UNSIGNED_BYTE, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // The extension adds one pair: BGRA bytes. Its errors are §3.7.1's.
    let cases: &[(&str, GLenum, GLenum, GLenum, GLenum)] = &[
        ("BGRA with a packed type", GL_BGRA_EXT, GL_BGRA_EXT, GL_UNSIGNED_SHORT_4_4_4_4, GL_INVALID_OPERATION),
        ("BGRA with half floats", GL_BGRA_EXT, GL_BGRA_EXT, GL_HALF_FLOAT_OES, GL_INVALID_OPERATION),
        ("RGBA internal format, BGRA data", GL_RGBA, GL_BGRA_EXT, GL_UNSIGNED_BYTE, GL_INVALID_OPERATION),
        ("BGRA internal format, RGBA data", GL_BGRA_EXT, GL_RGBA, GL_UNSIGNED_BYTE, GL_INVALID_OPERATION),
        ("BGRA8 is no format", GL_BGRA8_EXT, GL_BGRA8_EXT, GL_UNSIGNED_BYTE, GL_INVALID_ENUM),
    ];
    for &(what, ifmt, format, type_, want) in cases {
        image(&mut g, GL_TEXTURE_2D, 0, ifmt, 1, 1, 0, format, type_, NULL);
        assert_eq!(error(&mut g), want, "{what}");
    }
    // A BGRA image takes only BGRA sub-images (§3.7.2: the format must be
    // the image's).
    image(&mut g, GL_TEXTURE_2D, 0, GL_BGRA_EXT, 2, 2, 0, GL_BGRA_EXT, GL_UNSIGNED_BYTE, NULL);
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // Re-specified as RGBA it is a new image, which takes no BGRA.
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_BGRA_EXT, GL_UNSIGNED_BYTE, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // The extension names TexImage2D only: a copy cannot make BGRA.
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_BGRA_EXT, 0, 0, 1, 1, 0);
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}

#[test]
fn bgra_texture_is_color_renderable() {
    // Revision 1.3 of GL_EXT_texture_format_BGRA8888 adds BGRA_EXT to
    // ES 2.0's Table 4.5 as color-renderable; wlroots reads a BGRA
    // texture back through a framebuffer it attaches it to
    // (render/gles2/texture.c `gles2_texture_bind`). The storage is RGBA8,
    // so copies see RGBA bytes; the pair the driver prefers for reads is
    // the image's own, BGRA (glamor refuses a driver that answers another).
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    image(&mut g, GL_TEXTURE_2D, 0, GL_BGRA_EXT, 4, 4, 0, GL_BGRA_EXT, GL_UNSIGNED_BYTE, NULL);
    let mut fbo = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, name, 0);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [GL_BGRA_EXT as i32]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_BYTE as i32]);
    assert_eq!(ints(&mut g, GL_ALPHA_BITS), [8]);
    // So are its renderbuffers, stored as RGBA8.
    let mut rb = 0;
    unsafe { gen_renderbuffers(&mut g, 1, &mut rb) };
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
    for format in [GL_BGRA_EXT, GL_BGRA8_EXT] {
        let from = g.dev.log().len();
        renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 4, 4);
        framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
        assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
        assert_eq!(get_renderbuffer_parameter(&mut g, GL_RENDERBUFFER, GL_RENDERBUFFER_INTERNAL_FORMAT), Some(format as GLint));
        flush(&mut g);
        let stored: Vec<GLenum> = commands_since(&g, from)
            .iter()
            .filter_map(|c| match c {
                Command::RenderbufferStorage { internalformat, .. } => Some(*internalformat),
                _ => None,
            })
            .collect();
        assert_eq!(stored, [GL_RGBA8_OES]);
    }
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

/// The client bytes of `rows` rows of `stride` bytes: row r, byte b is
/// r * 32 + b inside the first `used` bytes of a row, and 0xEE after.
fn client_rows(rows: usize, stride: usize, used: usize) -> Vec<u8> {
    let mut client = vec![0xEE_u8; rows * stride];
    for r in 0..rows {
        for b in 0..used {
            client[r * stride + b] = (r * 32 + b) as u8;
        }
    }
    client
}

#[test]
fn unpack_subimage_repacks_rows() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    flush(&mut g);
    // Setting and querying the three makes no kgpu call (model state).
    let calls = g.dev.calls();
    for (pname, value) in [(GL_UNPACK_ROW_LENGTH_EXT, 7), (GL_UNPACK_SKIP_ROWS_EXT, 1), (GL_UNPACK_SKIP_PIXELS_EXT, 2)] {
        assert_eq!(ints(&mut g, pname), [0], "{pname:#x} starts at 0");
        state(&mut g, |s| s.pixel_store(pname, value)).unwrap();
        assert_eq!(ints(&mut g, pname), [value], "{pname:#x}");
        // Its Table 3.1 range is [0, ∞).
        state(&mut g, |s| s.pixel_store(pname, -1)).unwrap();
        assert_eq!(error(&mut g), GL_INVALID_VALUE);
        assert_eq!(ints(&mut g, pname), [value], "a refused value changes nothing");
    }
    assert_eq!(g.dev.calls(), calls, "pixel store is model state");
    // With row length 7, skip rows 1 and skip pixels 2, a 3x2 upload
    // stages exactly the texels it selects, tightly packed, under the
    // default UNPACK_ALIGNMENT of 4: RGBA (28-byte rows) and RGB (21
    // bytes, padded to 24).
    for (format, bpp) in [(GL_RGBA, 4usize), (GL_RGB, 3)] {
        let stride = (7 * bpp).next_multiple_of(4);
        let client = client_rows(3, stride, 7 * bpp);
        let want: Vec<u8> = (1..3).flat_map(|r| client[r * stride + 2 * bpp..r * stride + 5 * bpp].to_vec()).collect();
        let reads = g.dev.reads().len();
        image(&mut g, GL_TEXTURE_2D, 0, format, 3, 2, 0, format, GL_UNSIGNED_BYTE, client.as_ptr());
        assert_eq!(error(&mut g), GL_NO_ERROR);
        sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 3, 2, format, GL_UNSIGNED_BYTE, client.as_ptr());
        assert_eq!(error(&mut g), GL_NO_ERROR);
        flush(&mut g);
        assert_eq!(uploads(&g)[reads..], [want.clone(), want], "{format:#x}");
    }
    // 3-byte pixels at UNPACK_ALIGNMENT 4, as wlroots uploads BGR888 shm
    // buffers (ROW_LENGTH = stride / 3): row length 5 is 15 bytes, read
    // at a 16-byte stride; a 1-wide RGB image is a 3-byte row at a
    // 4-byte stride.
    for (row_length, skip_rows, skip_pixels, width) in [(5, 1, 1, 3usize), (0, 0, 0, 1)] {
        state(&mut g, |s| {
            s.pixel_store(GL_UNPACK_ROW_LENGTH_EXT, row_length);
            s.pixel_store(GL_UNPACK_SKIP_ROWS_EXT, skip_rows);
            s.pixel_store(GL_UNPACK_SKIP_PIXELS_EXT, skip_pixels);
        })
        .unwrap();
        let groups = if row_length > 0 { row_length as usize } else { width };
        let stride = (groups * 3).next_multiple_of(4);
        let rows = skip_rows as usize + 2;
        let client = client_rows(rows, stride, groups * 3);
        let at = |r: usize| (skip_rows as usize + r) * stride + skip_pixels as usize * 3;
        let want: Vec<u8> = (0..2).flat_map(|r| client[at(r)..at(r) + width * 3].to_vec()).collect();
        let reads = g.dev.reads().len();
        image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, width as i32, 2, 0, GL_RGB, GL_UNSIGNED_BYTE, client.as_ptr());
        assert_eq!(error(&mut g), GL_NO_ERROR);
        flush(&mut g);
        assert_eq!(uploads(&g)[reads..], [want], "row length {row_length} width {width}");
    }
    // wlroots' damage upload: BGRA with all three set selects and
    // swizzles in one staging copy.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH_EXT, 4);
        s.pixel_store(GL_UNPACK_SKIP_ROWS_EXT, 1);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS_EXT, 1);
    })
    .unwrap();
    image(&mut g, GL_TEXTURE_2D, 0, GL_BGRA_EXT, 4, 3, 0, GL_BGRA_EXT, GL_UNSIGNED_BYTE, NULL);
    let client = client_rows(3, 16, 16);
    let reads = g.dev.reads().len();
    sub(&mut g, GL_TEXTURE_2D, 0, 1, 1, 2, 2, GL_BGRA_EXT, GL_UNSIGNED_BYTE, client.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let selected: Vec<u8> = (1..3).flat_map(|r| client[r * 16 + 4..r * 16 + 12].to_vec()).collect();
    assert_eq!(uploads(&g)[reads..], [swizzled(&selected)]);
    // Reset to 0, as wlroots does after each upload, uploads are tight
    // again.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH_EXT, 0);
        s.pixel_store(GL_UNPACK_SKIP_ROWS_EXT, 0);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS_EXT, 0);
    })
    .unwrap();
    let reads = g.dev.reads().len();
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_BGRA_EXT, GL_UNSIGNED_BYTE, client.as_ptr());
    flush(&mut g);
    assert_eq!(uploads(&g)[reads..], [swizzled(&client[..4])]);
    assert!(diags().is_empty());
}

#[test]
fn external_texture_target_rules() {
    // GL_OES_EGL_image_external §3.7.14 and its changes to §3.7.4,
    // §3.7.11, §3.7.13 and §6.1.3.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    flush(&mut g);
    let calls = g.dev.calls();
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_EXTERNAL_OES, name);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_EXTERNAL_OES), [name as i32]);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_2D), [0], "a third binding of the unit");
    // It is and remains an external texture.
    bind(&mut g, GL_TEXTURE_2D, name);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // Its initial state: LINEAR filters, CLAMP_TO_EDGE wraps, one unit.
    let param = |g: &mut Gl, target, pname| get_tex_parameter(g, target, pname).unwrap().integers().0[0] as GLenum;
    let ext = GL_TEXTURE_EXTERNAL_OES;
    assert_eq!(param(&mut g, ext, GL_TEXTURE_MIN_FILTER), GL_LINEAR);
    assert_eq!(param(&mut g, ext, GL_TEXTURE_MAG_FILTER), GL_LINEAR);
    assert_eq!(param(&mut g, ext, GL_TEXTURE_WRAP_S), GL_CLAMP_TO_EDGE);
    assert_eq!(param(&mut g, ext, GL_TEXTURE_WRAP_T), GL_CLAMP_TO_EDGE);
    assert_eq!(param(&mut g, ext, GL_REQUIRED_TEXTURE_IMAGE_UNITS_OES), 1);
    assert_eq!(param(&mut g, GL_TEXTURE_2D, GL_REQUIRED_TEXTURE_IMAGE_UNITS_OES), 1);
    // Only NEAREST or LINEAR minification, only CLAMP_TO_EDGE wraps.
    for (pname, value, want) in [
        (GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR, GL_INVALID_ENUM),
        (GL_TEXTURE_WRAP_S, GL_REPEAT, GL_INVALID_ENUM),
        (GL_TEXTURE_WRAP_T, GL_MIRRORED_REPEAT, GL_INVALID_ENUM),
        (GL_TEXTURE_MIN_FILTER, GL_NEAREST, GL_NO_ERROR),
        (GL_TEXTURE_MAG_FILTER, GL_NEAREST, GL_NO_ERROR),
        (GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE, GL_NO_ERROR),
    ] {
        tex_parameter_i(&mut g, ext, pname, value as GLint);
        assert_eq!(error(&mut g), want, "{pname:#x} = {value:#x}");
    }
    assert_eq!(param(&mut g, ext, GL_TEXTURE_MIN_FILTER), GL_NEAREST);
    // No image call takes it, and GenerateMipmap refuses it.
    image(&mut g, ext, 0, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    let px = [0u8; 4];
    sub(&mut g, ext, 0, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    copy_tex_image_2d(&mut g, ext, 0, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    copy_tex_sub_image_2d(&mut g, ext, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    generate_mipmap_target(&mut g, ext);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // Nor can a framebuffer attach it.
    let mut fbo = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, ext, name, 0);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, name, 0);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // Deleting it unbinds it.
    unsafe { delete_textures(&mut g, 1, &name) };
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_EXTERNAL_OES), [0]);
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "an external texture without an image has nothing to send");
    assert!(diags().is_empty());
}

#[test]
fn unpack_ranges_past_the_address_space_are_invalid_value() {
    // GL_EXT_unpack_subimage's values are only bounded below, so
    // ROW_LENGTH and the skips can name a client range no address space
    // holds (review M3). The driver forms no pointer to it: such an
    // upload is GL_INVALID_VALUE, as a read whose range no wasm32 buffer
    // can have is, and stages and encodes nothing.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    flush(&mut g);
    let px = [0u8; 16];
    let max = i32::MAX;
    for (pname, value, height) in [
        (GL_UNPACK_SKIP_ROWS_EXT, max, 1),
        (GL_UNPACK_SKIP_PIXELS_EXT, max, 1),
        (GL_UNPACK_ROW_LENGTH_EXT, max, 2),
    ] {
        // ROW_LENGTH alone overflows only once a second row is read.
        state(&mut g, |s| {
            s.pixel_store(GL_UNPACK_ROW_LENGTH_EXT, 0);
            s.pixel_store(GL_UNPACK_SKIP_ROWS_EXT, 0);
            s.pixel_store(GL_UNPACK_SKIP_PIXELS_EXT, 0);
            s.pixel_store(GL_UNPACK_ALIGNMENT, 8);
            s.pixel_store(pname, value);
            if pname == GL_UNPACK_ROW_LENGTH_EXT {
                s.pixel_store(GL_UNPACK_SKIP_ROWS_EXT, max);
            }
        })
        .unwrap();
        let (calls, reads) = (g.dev.calls(), g.dev.reads().len());
        sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 2, height, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr());
        assert_eq!(error(&mut g), GL_INVALID_VALUE, "{pname:#x} = {value}");
        image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 2, height, 0, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr());
        assert_eq!(error(&mut g), GL_INVALID_VALUE, "{pname:#x} = {value}");
        flush(&mut g);
        assert_eq!((g.dev.calls(), g.dev.reads().len()), (calls, reads), "nothing staged or sent");
    }
    // The refused TexImage2D left the image as it was.
    with_context(&mut g, |c, _| {
        assert_eq!(c.gl.bound_texture(GL_TEXTURE_2D).level(0, 0).map(|l| (l.width, l.height)), Some((2, 2)));
    });
    assert!(diags().is_empty());
}

#[test]
fn es3_texture_enums_abort_instead_of_answering_an_es2_error() {
    // Each would answer an error ES 3.0 does not raise; an ES 3.0 context
    // says the value is not implemented instead, and an ES 2.0 one keeps
    // its error. (ES 3.0's texture targets and parameters are modeled:
    // es3_texture_tests.)
    use super::es3;
    use std::sync::Mutex;
    // A compressed format is no copy's internal format that the model
    // decides yet (copies into sized formats are: sized_copy_tests).
    let etc2 = es3::GL_COMPRESSED_RGB8_ETC2;
    let copy = |g: &mut &Mutex<Gl>| copy_tex_image_2d(g, GL_TEXTURE_2D, 0, etc2, 0, 0, 1, 1, 0);
    let calls: [(&str, GLenum, &dyn Fn(&mut &Mutex<Gl>)); 1] = [("glCopyTexImage2D", etc2, &copy)];
    for (name, value, call) in calls {
        let (g, _) = Gl::current_es3(4, 4);
        let shared = Mutex::new(g);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(&mut &shared)));
        assert!(r.is_err(), "{name} answered");
        assert_eq!(diags(), [std::format!("kandelo-gl: OpenGL ES 3.0 enum {value:#06x} not implemented\n")], "{name}");
        let (g, _) = Gl::current_pbuffer(4, 4);
        let shared = Mutex::new(g);
        call(&mut &shared);
        let mut g = shared.into_inner().unwrap();
        assert_eq!(get_error(&mut g), GL_INVALID_VALUE, "{name} on ES 2.0");
        assert!(diags().is_empty());
    }
}

/// The texture records of `commands`, without the buffer entries the
/// staging arena chose.
fn texture_records(commands: &[Command]) -> Vec<Command> {
    commands
        .iter()
        .filter_map(|c| match *c {
            Command::TextureImage(t) => Some(Command::TextureImage(TextureImage { buffer_offset: 0, ..t })),
            Command::TextureSubImage(t) => Some(Command::TextureSubImage(TextureSubImage { buffer_offset: 0, ..t })),
            Command::TexImage(t) => Some(Command::TexImage(TexImage { buffer_offset: 0, ..t })),
            Command::TexSubImage(t) => Some(Command::TexSubImage(TexSubImage { buffer_offset: 0, ..t })),
            Command::TextureCreate { .. } => Some(c.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn es3_unsized_images_encode_as_es2_does() {
    // An OpenGL ES 3.0 context keeps GLES 2.0's records for every unsized
    // image (ES 3.0.6 Table 3.3 and the extensions' pairs), byte for byte.
    let run = |mut g: Gl| {
        flush(&mut g);
        let from = g.dev.log().len();
        let reads = g.dev.reads().len();
        let name = gen_one(&mut g);
        bind(&mut g, GL_TEXTURE_2D, name);
        let px = [9u8; 16];
        image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr());
        sub(&mut g, GL_TEXTURE_2D, 0, 1, 1, 1, 1, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, px.as_ptr());
        image(&mut g, GL_TEXTURE_2D, 1, GL_LUMINANCE, 1, 1, 0, GL_LUMINANCE, GL_UNSIGNED_BYTE, NULL);
        image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_HALF_FLOAT_OES, px.as_ptr());
        image(&mut g, GL_TEXTURE_2D, 0, GL_BGRA8_EXT, 1, 1, 0, GL_BGRA_EXT, GL_UNSIGNED_BYTE, px.as_ptr());
        assert_eq!(error(&mut g), GL_NO_ERROR);
        flush(&mut g);
        (commands_since(&g, from), g.dev.reads()[reads..].to_vec())
    };
    let es2 = run(Gl::current_pbuffer(4, 4).0);
    let es3 = run(Gl::current_es3(4, 4).0);
    assert_eq!(es2.0.iter().filter(|c| matches!(c, Command::TextureImage(_))).count(), 4);
    assert_eq!(es3, es2);
    assert!(diags().is_empty());
}

#[test]
fn es3_sized_images_reach_the_executor_as_named() {
    // Each of ES 3.0.6 Table 3.2's rows is a TexImage of the call's own
    // internal format, format and type, its pixels in tight rows; a
    // sub-image of the same pair is a TexSubImage.
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.pixel_store(GL_UNPACK_ALIGNMENT, 1)).unwrap();
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, name);
    let face = GL_TEXTURE_CUBE_MAP_NEGATIVE_Y;
    for (i, &(internalformat, format, type_, bpp)) in tex::SIZED_PAIRS.iter().enumerate() {
        let bpp = bpp as usize;
        let px: Vec<u8> = (0..2 * 2 * bpp).map(|b| (i * 7 + b) as u8).collect();
        // FLOAT_32_UNSIGNED_INT_24_8_REV texels for a face wait until
        // every face of its cube map is alike (`depth_stencil_upload_tests`),
        // which the one face here never is, so it gets none.
        let data = tex::webgl_takes_data(type_);
        let from = g.dev.log().len();
        let reads = g.dev.reads().len();
        image(&mut g, face, 0, internalformat, 2, 2, 0, format, type_, if data { px.as_ptr() } else { NULL });
        if data {
            sub(&mut g, face, 0, 1, 0, 1, 2, format, type_, px.as_ptr());
        }
        assert_eq!(error(&mut g), GL_NO_ERROR, "{internalformat:#x} {format:#x} {type_:#x}");
        flush(&mut g);
        let level = state(&mut g, |s| s.bound_texture(GL_TEXTURE_CUBE_MAP).level(3, 0)).unwrap().unwrap();
        assert_eq!(level.sized().map(|s| s.internalformat), Some(internalformat));
        let buffer = if data { 0 } else { tex::NO_BUFFER };
        let mut want = Vec::new();
        if i == 0 {
            want.push(Command::TextureCreate { texture: 1, target: tex::TEXTURE_CUBE_MAP });
        }
        want.push(Command::TexImage(TexImage {
            texture: 1, target: face, level: 0, internalformat, width: 2, height: 2, depth: 1, format, type_, buffer,
            buffer_offset: 0,
        }));
        if data {
            want.push(Command::TexSubImage(TexSubImage {
                texture: 1, target: face, level: 0, x: 1, y: 0, z: 0, width: 1, height: 2, depth: 1, format, type_,
                buffer: 0, buffer_offset: 0,
            }));
        }
        assert_eq!(texture_records(&commands_since(&g, from)), want, "{internalformat:#x} {format:#x} {type_:#x}");
        // The sub-image reads the client's first two rows of one pixel.
        let sent: Vec<Vec<u8>> = if data { vec![px.clone(), px[..2 * bpp].to_vec()] } else { Vec::new() };
        assert_eq!(g.dev.reads()[reads..], sent, "{internalformat:#x} {format:#x} {type_:#x}");
    }
    assert!(diags().is_empty());
}

#[test]
fn es3_image_errors_follow_tables_3_2_to_3_5() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let ub = GL_UNSIGNED_BYTE;
    let cases: &[(&str, GLenum, GLenum, GLenum, i32, i32, GLenum)] = &[
        ("a format no table names", tex::RGBA8, 0, ub, 1, 0, GL_INVALID_ENUM),
        ("a type no table names", tex::RGBA8, GL_RGBA, 0, 1, 0, GL_INVALID_ENUM),
        ("an internal format no table names", 0, GL_RGBA, ub, 1, 0, GL_INVALID_VALUE),
        ("a sized format's wrong type", tex::RGBA8, GL_RGBA, GL_FLOAT, 1, 0, GL_INVALID_OPERATION),
        ("a sized format's wrong format", tex::RGBA8, GL_RGB, ub, 1, 0, GL_INVALID_OPERATION),
        ("an integer format of normalized data", tex::RGBA8UI, GL_RGBA, ub, 1, 0, GL_INVALID_OPERATION),
        ("an unsized format of an ES 3.0 type", GL_RGBA, GL_RGBA, GL_FLOAT, 1, 0, GL_INVALID_OPERATION),
        ("an unsized format of an ES 3.0 format", GL_RGBA, tex::RGBA_INTEGER, ub, 1, 0, GL_INVALID_OPERATION),
        ("a border", tex::RGBA8, GL_RGBA, ub, 1, 1, GL_INVALID_VALUE),
        ("a negative size", tex::RGBA8, GL_RGBA, ub, -1, 0, GL_INVALID_VALUE),
    ];
    // The surface's own records go first.
    flush(&mut g);
    for &(what, internalformat, format, type_, width, border, want) in cases {
        let (calls, reads) = (g.dev.calls(), g.dev.reads().len());
        image(&mut g, GL_TEXTURE_2D, 0, internalformat, width, 1, border, format, type_, NULL);
        assert_eq!(error(&mut g), want, "{what}");
        flush(&mut g);
        assert_eq!((g.dev.calls(), g.dev.reads().len()), (calls, reads), "{what}: nothing sent");
    }
    // A cube face is square.
    image(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, tex::RGBA8, 2, 1, 0, GL_RGBA, ub, NULL);
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    // A sub-image takes its image's rows only (ES 3.0.6 §3.8.5).
    let px = [0u8; 64];
    image(&mut g, GL_TEXTURE_2D, 0, tex::RGBA8, 2, 2, 0, GL_RGBA, ub, NULL);
    for (format, type_) in [(GL_RGBA, GL_FLOAT), (GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4), (GL_RGB, ub)] {
        sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, format, type_, px.as_ptr());
        assert_eq!(error(&mut g), GL_INVALID_OPERATION, "{format:#x} {type_:#x} into RGBA8");
    }
    sub(&mut g, GL_TEXTURE_2D, 0, 1, 1, 2, 1, GL_RGBA, ub, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "past the image");
    image(&mut g, GL_TEXTURE_2D, 0, tex::RGBA4, 2, 2, 0, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, NULL);
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_RGBA, ub, px.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR, "RGBA4 takes bytes");
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, ub, NULL);
    for (format, type_) in [(GL_RGBA, GL_FLOAT), (tex::RGBA_INTEGER, ub)] {
        sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, format, type_, px.as_ptr());
        assert_eq!(error(&mut g), GL_INVALID_OPERATION, "{format:#x} {type_:#x} into an unsized image");
    }
    // A GLES 2.0 context names none of ES 3.0's formats and types.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 1, 1, 0, tex::RGBA_INTEGER, ub, NULL);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    image(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 1, 1, 0, GL_RGBA, tex::HALF_FLOAT, NULL);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    rgba(&mut g, GL_TEXTURE_2D, 0, 1, 1);
    sub(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_RGBA, tex::UNSIGNED_INT, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert!(diags().is_empty());
}

#[test]
fn es3_sized_images_sample_and_attach_by_their_format() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    let complete = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_2D).sampling_complete()).unwrap();
    // ES 3.0.6 §3.8.13: a format Table 3.13 does not call filterable
    // samples only with NEAREST filters.
    image(&mut g, GL_TEXTURE_2D, 0, tex::R32F, 2, 2, 0, tex::RED, GL_FLOAT, NULL);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    assert!(!complete(&mut g), "LINEAR magnification");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST as GLint);
    assert!(complete(&mut g));
    image(&mut g, GL_TEXTURE_2D, 0, tex::RGBA8UI, 2, 2, 0, tex::RGBA_INTEGER, GL_UNSIGNED_BYTE, NULL);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
    assert!(!complete(&mut g), "an integer image does not filter");
    // Levels match by effective internal format: unsized RGBA bytes are
    // RGBA8 (Table 3.12), RGBA4 is not.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR as GLint);
    image(&mut g, GL_TEXTURE_2D, 0, tex::RGBA8, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    image(&mut g, GL_TEXTURE_2D, 1, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    assert!(complete(&mut g));
    image(&mut g, GL_TEXTURE_2D, 1, tex::RGBA4, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    assert!(!complete(&mut g));
    // A sized image WebGL 2 stores as a GLES 2.0 pair attaches as that
    // pair; R32F is color-renderable by GL_EXT_color_buffer_float; one
    // renderable nowhere is incomplete, RGB16F among them in an ES 3.0
    // context, which does not list GL_EXT_color_buffer_half_float.
    let mut fbo = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    let cases = [
        (tex::RGBA4, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, GL_FRAMEBUFFER_COMPLETE),
        (tex::RGB16F, GL_RGB, tex::HALF_FLOAT, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
        (tex::R32F, tex::RED, GL_FLOAT, GL_FRAMEBUFFER_COMPLETE),
        (tex::RGB9_E5, GL_RGB, GL_FLOAT, GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT),
    ];
    for (internalformat, format, type_, status) in cases {
        let color = gen_one(&mut g);
        bind(&mut g, GL_TEXTURE_2D, color);
        image(&mut g, GL_TEXTURE_2D, 0, internalformat, 4, 4, 0, format, type_, NULL);
        framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, color, 0);
        assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), status, "{internalformat:#x}");
    }
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, 0, 0);
    // ES 3.0.6 §3.8.11: mipmaps of a sized base need a color-renderable,
    // filterable format (R16F, RG16F and RGBA16F by
    // GL_EXT_color_buffer_float; RGB16F is not color-renderable).
    for (internalformat, format, type_, want) in [
        (tex::RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, GL_NO_ERROR),
        (tex::RGBA16F, GL_RGBA, tex::HALF_FLOAT, GL_NO_ERROR),
        (tex::RGB16F, GL_RGB, tex::HALF_FLOAT, GL_INVALID_OPERATION),
        (tex::R32F, tex::RED, GL_FLOAT, GL_INVALID_OPERATION),
        (tex::RGBA8UI, tex::RGBA_INTEGER, GL_UNSIGNED_BYTE, GL_INVALID_OPERATION),
        (tex::RGBA8_SNORM, GL_RGBA, tex::BYTE, GL_INVALID_OPERATION),
    ] {
        let t = gen_one(&mut g);
        bind(&mut g, GL_TEXTURE_2D, t);
        image(&mut g, GL_TEXTURE_2D, 0, internalformat, 4, 4, 0, format, type_, NULL);
        generate_mipmap_target(&mut g, GL_TEXTURE_2D);
        assert_eq!(error(&mut g), want, "{internalformat:#x}");
    }
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn es3_texels_for_a_differing_cube_face_are_kept_not_refused() {
    // ES 3.0 lets a face of a cube map whose faces differ take
    // FLOAT_32_UNSIGNED_INT_24_8_REV texels, which the executor can draw
    // only into an attachable face: the driver keeps them until the faces
    // are alike (`depth_stencil_upload_tests`), and the call succeeds.
    let px = [0u8; 64];
    let f32_248 = tex::FLOAT_32_UNSIGNED_INT_24_8_REV;
    let ds = tex::DEPTH_STENCIL;
    let px_face = GL_TEXTURE_CUBE_MAP_POSITIVE_X;
    let (mut g, _) = Gl::current_es3(4, 4);
    // One face before its siblings exist.
    let t = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, t);
    image(&mut g, px_face, 0, tex::DEPTH32F_STENCIL8, 2, 2, 0, ds, f32_248, px.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // A sub-image while one face has another size.
    let t = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_CUBE_MAP, t);
    for i in 0..6 {
        let size = if i == 3 { 1 } else { 2 };
        image(&mut g, px_face + i, 0, tex::DEPTH32F_STENCIL8, size, size, 0, ds, f32_248, NULL);
    }
    sub(&mut g, px_face, 0, 0, 0, 1, 1, ds, f32_248, px.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}
