//! Textures and formats over `FakeDevice` (GLES 2.0.25 §3.6-§3.8): the
//! model's errors, the streams it encodes, and the upload bytes the
//! executor would read.

use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::{Call, FakeOp, KGPU_ACCESS_READ};
use kgpu_stream::{TextureCopy, TextureImage, TextureSubImage, tex};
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
        ("NPOT above level 0", GL_TEXTURE_2D, 1, GL_RGB, 3, 4, 0, GL_RGB, ub, GL_INVALID_VALUE),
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

    // §3.7.3: no compressed formats, so every compressed call names an
    // unsupported internal format.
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
fn npot_generate_mipmap_invalid_operation() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, name);
    flush(&mut g);
    let from = g.dev.log().len();
    for (w, h) in [(256, 257), (257, 256), (257, 257), (3, 4)] {
        image(&mut g, GL_TEXTURE_2D, 0, GL_RGB, w, h, 0, GL_RGB, GL_UNSIGNED_BYTE, NULL);
        generate_mipmap_target(&mut g, GL_TEXTURE_2D);
        assert_eq!(error(&mut g), GL_INVALID_OPERATION, "{w}x{h}");
    }
    // No level 0 at all, or a zero-size one, has no power-of-two size.
    let empty = gen_one(&mut g);
    bind(&mut g, GL_TEXTURE_2D, empty);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    generate_mipmap_target(&mut g, 0);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // The refusals encoded nothing; only the images were.
    flush(&mut g);
    let encoded = commands_since(&g, from);
    assert!(!encoded.is_empty() && encoded.iter().all(|c| !matches!(c, Command::GenerateMipmap { .. })), "{encoded:?}");
    // §3.8.2: an NPOT texture samples only with CLAMP_TO_EDGE and a filter
    // that needs no mipmaps; it is incomplete otherwise (slice 4 uses this).
    bind(&mut g, GL_TEXTURE_2D, name);
    let t = |g: &mut Gl| state(g, |s| s.bound_texture(GL_TEXTURE_2D).clone()).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
    assert!(!t(&mut g).sampling_complete(), "REPEAT wrap");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE as GLint);
    assert!(t(&mut g).sampling_complete());
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR as GLint);
    assert!(!t(&mut g).sampling_complete(), "a mipmap filter");
    // A power-of-two texture generates its levels: a 4x2 has levels 1 (2x1)
    // and 2 (1x1), and GenerateMipmap is encoded.
    rgba(&mut g, GL_TEXTURE_2D, 0, 4, 2);
    let from = g.dev.log().len();
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let levels = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).levels(0)).unwrap();
    assert_eq!(levels, [(4, 2), (2, 1), (1, 1)]);
    flush(&mut g);
    assert!(commands_since(&g, from).contains(&Command::GenerateMipmap { texture: 1 }));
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
