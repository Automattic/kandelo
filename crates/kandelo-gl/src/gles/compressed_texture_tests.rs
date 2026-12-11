//! OpenGL ES 3.0's ETC2 and EAC compressed textures over `FakeDevice`
//! (ES 3.0.6 §3.8.6, Table 3.19): the formats an ES 3.0 context offers,
//! the errors of the compressed calls as dEQP's negative API tests
//! expect them, the decoded images the executor receives from client
//! memory and from a pixel unpack buffer, immutable storage, cube faces,
//! 2D arrays, slabs, and the calls a compressed image refuses. The
//! decoder's own output is checked against dEQP's in `etc`.

use super::buffer_es3_tests::{bind, buffer_with, contents};
use super::draw_tests::sent_since;
use super::es3::*;
use super::etc;
use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::Call;
use kgpu_stream::{TexImage, TexStorage, TexSubImage, tex};
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const RGB8: GLenum = GL_COMPRESSED_RGB8_ETC2;
const RGBA8: GLenum = GL_COMPRESSED_RGBA8_ETC2_EAC;
const FACES: core::ops::RangeInclusive<GLenum> = GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z;

fn format(f: GLenum) -> &'static etc::Format {
    etc::lookup(f).expect("an ETC2 or EAC format")
}

/// The bytes of a `w`x`h`x`d` image of `f` (dEQP's `etc2DataSize` and
/// `etc2EacDataSize`).
fn bytes(f: GLenum, (w, h, d): (i32, i32, i32)) -> GLsizei {
    format(f).image_bytes(w, h, d).expect("a size") as GLsizei
}

/// `len` bytes of blocks that reach every mode of every format, from
/// `seed`.
fn blocks(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .collect()
}

/// What the executor should receive for rows `rows` of a `w`x`h`x`d`
/// image of `f` held in `src`, from the decoder `etc` checks.
fn decoded(f: GLenum, src: &[u8], (w, h, d): (usize, usize, usize), rows: core::ops::Range<usize>) -> Vec<u8> {
    format(f).decode_region(src, (w, h), 0..d, rows).expect("memory")
}

fn image(g: &mut Gl, target: GLenum, level: i32, f: GLenum, (w, h): (i32, i32), size: GLsizei, data: *const u8) {
    unsafe { compressed_tex_image_2d(g, target, level, f, w, h, 0, size, data) }
}

/// `image` from `src`, sized to it.
fn image_of(g: &mut Gl, target: GLenum, f: GLenum, (w, h): (i32, i32), src: &[u8]) {
    image(g, target, 0, f, (w, h), src.len() as GLsizei, src.as_ptr());
}

#[allow(clippy::too_many_arguments)]
fn sub(
    g: &mut Gl,
    target: GLenum,
    level: i32,
    (x, y): (i32, i32),
    (w, h): (i32, i32),
    f: GLenum,
    size: GLsizei,
    data: *const u8,
) {
    unsafe { compressed_tex_sub_image_2d(g, target, level, x, y, w, h, f, size, data) }
}

fn image3(g: &mut Gl, target: GLenum, level: i32, f: GLenum, (w, h, d): (i32, i32, i32), border: i32, size: GLsizei) {
    unsafe { compressed_tex_image_3d(g, target, level, f, w, h, d, border, size, NULL) }
}

#[allow(clippy::too_many_arguments)]
fn sub3(
    g: &mut Gl,
    target: GLenum,
    level: i32,
    at: (i32, i32, i32),
    (w, h, d): (i32, i32, i32),
    f: GLenum,
    size: GLsizei,
    data: *const u8,
) {
    unsafe { compressed_tex_sub_image_3d(g, target, level, at.0, at.1, at.2, w, h, d, f, size, data) }
}

fn bind_new(g: &mut Gl, target: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(target, name)).unwrap();
    name
}

fn tex_images(commands: &[Command]) -> Vec<TexImage> {
    commands.iter().filter_map(|c| if let Command::TexImage(t) = c { Some(*t) } else { None }).collect()
}

fn tex_sub_images(commands: &[Command]) -> Vec<TexSubImage> {
    commands.iter().filter_map(|c| if let Command::TexSubImage(t) = c { Some(*t) } else { None }).collect()
}

fn exec_of(g: &mut Gl, target: GLenum) -> u32 {
    with_context(g, |c, _| c.gl.bound_texture(target).exec()).unwrap().expect("an executor texture")
}

fn level_of(g: &mut Gl, target: GLenum, face: usize, level: usize) -> Option<texture::Level> {
    state(g, |s| s.bound_texture(target).level(face, level)).unwrap()
}

fn waits_since(g: &Gl, from: usize) -> usize {
    g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Wait { .. })).count()
}

#[test]
fn an_es3_context_offers_the_ten_formats() {
    // dEQP's state_query.integers.compressed_texture_formats wants at
    // least the ten of ES 3.0.6 Table 3.19, which an ES 3.0 context must
    // support (§3.8.6).
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(ints(&mut g, GL_NUM_COMPRESSED_TEXTURE_FORMATS), [10]);
    let all: Vec<i32> = (0x9270..=0x9279).collect();
    assert_eq!(ints(&mut g, GL_COMPRESSED_TEXTURE_FORMATS), all);
    // An ES 2.0 context offers none, and takes none.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(ints(&mut g, GL_NUM_COMPRESSED_TEXTURE_FORMATS), [0]);
    assert_eq!(ints(&mut g, GL_COMPRESSED_TEXTURE_FORMATS), [0i32; 0]);
    let src = blocks(8, 1);
    image_of(&mut g, GL_TEXTURE_2D, RGB8, (4, 4), &src);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    sub(&mut g, GL_TEXTURE_2D, 0, (0, 0), (4, 4), RGB8, 8, src.as_ptr());
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // Nor has it the 3D calls.
    image3(&mut g, GL_TEXTURE_2D_ARRAY, 0, RGB8, (4, 4, 1), 0, 8);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    sub3(&mut g, GL_TEXTURE_2D_ARRAY, 0, (0, 0, 0), (4, 4, 1), RGB8, 8, src.as_ptr());
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn image_2d_errors_follow_deqp() {
    // dEQP-GLES3.functional.negative_api.texture.compressedteximage2d_*.
    let (mut g, _) = Gl::current_es3(4, 4);
    let max = ints(&mut g, GL_MAX_TEXTURE_SIZE)[0];
    let max_cube = ints(&mut g, GL_MAX_CUBE_MAP_TEXTURE_SIZE)[0];
    let check = |g: &mut Gl, target, level, f, size: (i32, i32), image_size, want, what: &str| {
        image(g, target, level, f, size, image_size, NULL);
        assert_eq!(get_error(g), want, "{what}: target {target:#x} level {level} format {f:#x} {size:?}");
    };
    // The target, then the format, are GL_INVALID_ENUM.
    check(&mut g, 0, 0, RGBA8, (0, 0), 0, GL_INVALID_ENUM, "target");
    check(&mut g, GL_TEXTURE_CUBE_MAP, 0, RGBA8, (0, 0), 0, GL_INVALID_ENUM, "target");
    for target in core::iter::once(GL_TEXTURE_2D).chain(FACES) {
        for f in [0, GL_RGBA, tex::RGBA32F] {
            check(&mut g, target, 0, f, (0, 0), 0, GL_INVALID_ENUM, "format");
        }
    }
    // Levels and sizes, the border and the byte count are
    // GL_INVALID_VALUE.
    let log2 = |size: i32| 31 - size.leading_zeros() as i32;
    check(&mut g, GL_TEXTURE_2D, log2(max) + 1, RGB8, (16, 16), bytes(RGB8, (16, 16, 1)), GL_INVALID_VALUE, "level");
    let (over, over_cube) = (max + 1, max_cube + 1);
    for target in core::iter::once(GL_TEXTURE_2D).chain(FACES) {
        let (limit, too_big) = if target == GL_TEXTURE_2D { (max, over) } else { (max_cube, over_cube) };
        check(&mut g, target, -1, RGBA8, (0, 0), 0, GL_INVALID_VALUE, "level");
        let at_max = bytes(RGBA8, (16, 16, 1));
        if target != GL_TEXTURE_2D {
            check(&mut g, target, log2(limit) + 1, RGBA8, (16, 16), at_max, GL_INVALID_VALUE, "level");
        }
        for size in [(-1, 0), (0, -1), (-1, -1)] {
            check(&mut g, target, 0, RGBA8, size, 0, GL_INVALID_VALUE, "size");
        }
        for size in [(too_big, 1), (1, too_big), (too_big, too_big)] {
            check(&mut g, target, 0, RGBA8, size, bytes(RGBA8, (size.0, size.1, 1)), GL_INVALID_VALUE, "size");
        }
        for border in [1, -1] {
            unsafe { compressed_tex_image_2d(&mut g, target, 0, RGBA8, 0, 0, border, 0, NULL) };
            assert_eq!(get_error(&mut g), GL_INVALID_VALUE, "border {border}");
        }
    }
    check(&mut g, GL_TEXTURE_2D, 0, RGBA8, (0, 0), -1, GL_INVALID_VALUE, "byte count");
    check(&mut g, GL_TEXTURE_2D, 0, RGBA8, (16, 16), 4 * 4 * 8, GL_INVALID_VALUE, "byte count");
    check(&mut g, GL_TEXTURE_2D, 0, RGB8, (16, 16), 4 * 4 * 16, GL_INVALID_VALUE, "byte count");
    check(&mut g, GL_TEXTURE_2D, 0, GL_COMPRESSED_SIGNED_R11_EAC, (16, 16), 4 * 4 * 16, GL_INVALID_VALUE, "byte count");
    // A cube map face is square.
    check(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, RGB8, (8, 4), bytes(RGB8, (8, 4, 1)), GL_INVALID_VALUE, "square");
    // From a mapped pixel unpack buffer, or past its end:
    // GL_INVALID_OPERATION.
    let buffer = buffer_with(&mut g, GL_PIXEL_UNPACK_BUFFER, &[0; 64]);
    assert!(!map_buffer_range(&mut g, GL_PIXEL_UNPACK_BUFFER, 0, 32, GL_MAP_WRITE_BIT).is_null());
    check(&mut g, GL_TEXTURE_2D, 0, RGB8, (4, 4), bytes(RGB8, (4, 4, 1)), GL_INVALID_OPERATION, "mapped");
    assert_eq!(unmap_buffer(&mut g, GL_PIXEL_UNPACK_BUFFER), GL_TRUE);
    check(&mut g, GL_TEXTURE_2D, 0, RGB8, (16, 16), bytes(RGB8, (16, 16, 1)), GL_INVALID_OPERATION, "past");
    // No error specified any image.
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, 0);
    let _ = buffer;
    assert_eq!(level_of(&mut g, GL_TEXTURE_2D, 0, 0), None);
    // An immutable texture takes no image.
    bind_new(&mut g, GL_TEXTURE_2D);
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 1, RGB8, 4, 4);
    check(&mut g, GL_TEXTURE_2D, 0, RGB8, (4, 4), 8, GL_INVALID_OPERATION, "immutable");
    assert!(diags().is_empty());
}

#[test]
fn sub_image_2d_errors_follow_deqp() {
    // dEQP-GLES3.functional.negative_api.texture.compressedtexsubimage2d*.
    let (mut g, _) = Gl::current_es3(4, 4);
    let max = ints(&mut g, GL_MAX_TEXTURE_SIZE)[0];
    let check = |g: &mut Gl, target, level, at, size, f, image_size, want, what: &str| {
        sub(g, target, level, at, size, f, image_size, NULL);
        assert_eq!(get_error(g), want, "{what}: target {target:#x} level {level} at {at:?} size {size:?}");
    };
    check(&mut g, 0, 0, (0, 0), (0, 0), RGB8, 0, GL_INVALID_ENUM, "target");
    bind_new(&mut g, GL_TEXTURE_2D);
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (18, 18), bytes(RGBA8, (18, 18, 1)), NULL);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    bind_new(&mut g, GL_TEXTURE_CUBE_MAP);
    for face in FACES {
        image(&mut g, face, 0, RGBA8, (18, 18), bytes(RGBA8, (18, 18, 1)), NULL);
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Another format, even with no texels: GL_INVALID_OPERATION.
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (0, 0), RGB8, 0, GL_INVALID_OPERATION, "format");
    // Not whole blocks, short of the image's edge, or at an offset
    // between blocks: GL_INVALID_OPERATION.
    let block = bytes(RGBA8, (4, 4, 1));
    check(&mut g, GL_TEXTURE_2D, 0, (4, 0), (10, 4), RGBA8, bytes(RGBA8, (10, 4, 1)), GL_INVALID_OPERATION, "blocks");
    check(&mut g, GL_TEXTURE_2D, 0, (0, 4), (4, 10), RGBA8, bytes(RGBA8, (4, 10, 1)), GL_INVALID_OPERATION, "blocks");
    for at in [(0, 1), (1, 0), (1, 1)] {
        check(&mut g, GL_TEXTURE_2D, 0, at, (4, 4), RGBA8, block, GL_INVALID_OPERATION, "offset");
    }
    // Levels: GL_INVALID_VALUE.
    for target in core::iter::once(GL_TEXTURE_2D).chain(FACES) {
        check(&mut g, target, -1, (0, 0), (0, 0), RGBA8, 0, GL_INVALID_VALUE, "level");
        check(&mut g, target, 13, (0, 0), (0, 0), RGBA8, 0, GL_INVALID_VALUE, "level");
    }
    assert_eq!(31 - max.leading_zeros(), 12, "level 13 is past the last");
    // A level with no image: GL_INVALID_OPERATION.
    check(&mut g, GL_TEXTURE_2D, 1, (0, 0), (4, 4), RGBA8, block, GL_INVALID_OPERATION, "no image");
    // Negative offsets and sizes, and a region past the image (dEQP
    // takes GL_INVALID_VALUE or GL_INVALID_OPERATION): GL_INVALID_VALUE.
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (16, 16), bytes(RGBA8, (16, 16, 1)), NULL);
    for at in [(-4, 0), (0, -4), (-4, -4)] {
        check(&mut g, GL_TEXTURE_2D, 0, at, (0, 0), RGBA8, 0, GL_INVALID_VALUE, "negative offset");
    }
    for size in [(-4, 0), (0, -4), (-4, -4)] {
        check(&mut g, GL_TEXTURE_2D, 0, (0, 0), size, RGBA8, 0, GL_INVALID_VALUE, "negative size");
    }
    for (at, size) in [((12, 0), (8, 4)), ((0, 12), (4, 8)), ((12, 12), (8, 8))] {
        let n = bytes(RGBA8, (size.0, size.1, 1));
        check(&mut g, GL_TEXTURE_2D, 0, at, size, RGBA8, n, GL_INVALID_VALUE, "past the image");
    }
    // The byte count: GL_INVALID_VALUE.
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (0, 0), RGBA8, -1, GL_INVALID_VALUE, "byte count");
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (16, 16), RGBA8, 4 * 4 * 16 - 1, GL_INVALID_VALUE, "byte count");
    // NULL client memory with texels to read: GL_INVALID_VALUE, as for
    // glTexSubImage2D.
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (4, 4), RGBA8, block, GL_INVALID_VALUE, "NULL");
    // An uncompressed image takes no compressed sub-image.
    let rgba = bind_new(&mut g, GL_TEXTURE_2D);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL) };
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (4, 4), RGBA8, block, GL_INVALID_OPERATION, "uncompressed");
    let _ = rgba;
    // A mapped pixel unpack buffer, or a range past its end:
    // GL_INVALID_OPERATION.
    bind_new(&mut g, GL_TEXTURE_2D);
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (16, 16), bytes(RGBA8, (16, 16, 1)), NULL);
    buffer_with(&mut g, GL_PIXEL_UNPACK_BUFFER, &[0; 128]);
    assert!(!map_buffer_range(&mut g, GL_PIXEL_UNPACK_BUFFER, 0, 128, GL_MAP_WRITE_BIT).is_null());
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (4, 4), RGBA8, block, GL_INVALID_OPERATION, "mapped");
    assert_eq!(unmap_buffer(&mut g, GL_PIXEL_UNPACK_BUFFER), GL_TRUE);
    check(&mut g, GL_TEXTURE_2D, 0, (0, 0), (16, 16), RGBA8, bytes(RGBA8, (16, 16, 1)), GL_INVALID_OPERATION, "past");
    assert!(diags().is_empty());
}

#[test]
fn volume_errors_follow_deqp() {
    // dEQP-GLES3.functional.negative_api.texture.compressedteximage3d*
    // and compressedtexsubimage3d*.
    let (mut g, _) = Gl::current_es3(4, 4);
    let max = ints(&mut g, GL_MAX_TEXTURE_SIZE)[0];
    let layers = ints(&mut g, GL_MAX_ARRAY_TEXTURE_LAYERS)[0];
    let array = GL_TEXTURE_2D_ARRAY;
    let check = |g: &mut Gl, target, level, f, size, border, image_size, want, what: &str| {
        image3(g, target, level, f, size, border, image_size);
        assert_eq!(get_error(g), want, "{what}: target {target:#x} level {level} format {f:#x} {size:?}");
    };
    check(&mut g, 0, 0, RGBA8, (0, 0, 0), 0, 0, GL_INVALID_ENUM, "target");
    check(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, RGBA8, (0, 0, 0), 0, 0, GL_INVALID_ENUM, "target");
    check(&mut g, array, 0, 0, (0, 0, 0), 0, 0, GL_INVALID_ENUM, "format");
    check(&mut g, array, 0, tex::RGBA8, (0, 0, 0), 0, 0, GL_INVALID_ENUM, "format");
    check(&mut g, array, -1, RGBA8, (0, 0, 0), 0, 0, GL_INVALID_VALUE, "level");
    check(&mut g, array, 13, RGBA8, (0, 0, 0), 0, 0, GL_INVALID_VALUE, "level");
    for size in [(-1, 0, 0), (0, -1, 0), (0, 0, -1), (-1, -1, -1)] {
        check(&mut g, array, 0, RGBA8, size, 0, 0, GL_INVALID_VALUE, "size");
    }
    for size in [(max + 1, 0, 0), (0, max + 1, 0), (0, 0, layers + 1), (max + 1, max + 1, layers + 1)] {
        check(&mut g, array, 0, RGBA8, size, 0, 0, GL_INVALID_VALUE, "size");
    }
    for border in [-1, 1] {
        check(&mut g, array, 0, RGBA8, (0, 0, 0), border, 0, GL_INVALID_VALUE, "border");
    }
    check(&mut g, array, 0, RGBA8, (0, 0, 0), 0, -1, GL_INVALID_VALUE, "byte count");
    check(&mut g, array, 0, RGBA8, (16, 16, 1), 0, 4 * 4 * 8, GL_INVALID_VALUE, "byte count");
    check(&mut g, array, 0, RGB8, (16, 16, 1), 0, 4 * 4 * 16, GL_INVALID_VALUE, "byte count");
    check(&mut g, array, 0, GL_COMPRESSED_SIGNED_R11_EAC, (16, 16, 1), 0, 4 * 4 * 16, GL_INVALID_VALUE, "byte count");
    // These formats have no 3D images (ES 3.0.6 §3.8.6).
    check(&mut g, GL_TEXTURE_3D, 0, RGB8, (4, 4, 1), 0, 8, GL_INVALID_OPERATION, "3D");
    // A mapped pixel unpack buffer, or a range past its end.
    let buffer = buffer_with(&mut g, GL_PIXEL_UNPACK_BUFFER, &[0; 64]);
    assert!(!map_buffer_range(&mut g, GL_PIXEL_UNPACK_BUFFER, 0, 64, GL_MAP_WRITE_BIT).is_null());
    check(&mut g, array, 0, RGB8, (4, 4, 1), 0, 8, GL_INVALID_OPERATION, "mapped");
    assert_eq!(unmap_buffer(&mut g, GL_PIXEL_UNPACK_BUFFER), GL_TRUE);
    check(&mut g, array, 0, RGB8, (16, 16, 1), 0, bytes(RGB8, (16, 16, 1)), GL_INVALID_OPERATION, "past");
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, 0);

    let check_sub = |g: &mut Gl, target, level, at, size, f, image_size, want, what: &str| {
        sub3(g, target, level, at, size, f, image_size, NULL);
        assert_eq!(get_error(g), want, "{what}: target {target:#x} level {level} at {at:?} size {size:?}");
    };
    check_sub(&mut g, 0, 0, (0, 0, 0), (0, 0, 0), RGBA8, 0, GL_INVALID_ENUM, "target");
    bind_new(&mut g, array);
    image3(&mut g, array, 0, RGBA8, (18, 18, 1), 0, bytes(RGBA8, (18, 18, 1)));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    check_sub(&mut g, array, 0, (0, 0, 0), (0, 0, 0), RGB8, 0, GL_INVALID_OPERATION, "format");
    let whole = bytes(RGBA8, (18, 18, 1));
    check_sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 0), (18, 18, 1), RGBA8, whole, GL_INVALID_OPERATION, "3D");
    let block = bytes(RGBA8, (4, 4, 1));
    check_sub(&mut g, array, 0, (4, 0, 0), (10, 4, 1), RGBA8, bytes(RGBA8, (10, 4, 1)), GL_INVALID_OPERATION, "blocks");
    check_sub(&mut g, array, 0, (0, 4, 0), (4, 10, 1), RGBA8, bytes(RGBA8, (4, 10, 1)), GL_INVALID_OPERATION, "blocks");
    for at in [(1, 0, 0), (0, 1, 0), (1, 1, 0)] {
        check_sub(&mut g, array, 0, at, (4, 4, 1), RGBA8, block, GL_INVALID_OPERATION, "offset");
    }
    image3(&mut g, array, 0, RGBA8, (16, 16, 1), 0, bytes(RGBA8, (16, 16, 1)));
    check_sub(&mut g, array, -1, (0, 0, 0), (0, 0, 0), RGBA8, 0, GL_INVALID_VALUE, "level");
    check_sub(&mut g, array, 13, (0, 0, 0), (0, 0, 0), RGBA8, 0, GL_INVALID_VALUE, "level");
    for at in [(-4, 0, 0), (0, -4, 0), (0, 0, -4), (-4, -4, -4)] {
        check_sub(&mut g, array, 0, at, (0, 0, 0), RGBA8, 0, GL_INVALID_VALUE, "negative offset");
    }
    for size in [(-4, 0, 0), (0, -4, 0), (0, 0, -4), (-4, -4, -4)] {
        check_sub(&mut g, array, 0, (0, 0, 0), size, RGBA8, 0, GL_INVALID_VALUE, "negative size");
    }
    check_sub(&mut g, array, 0, (0, 0, 0), (16, 16, 1), RGBA8, -1, GL_INVALID_VALUE, "byte count");
    check_sub(&mut g, array, 0, (0, 0, 0), (16, 16, 1), RGBA8, 4 * 4 * 16 - 1, GL_INVALID_VALUE, "byte count");
    image3(&mut g, array, 0, RGBA8, (4, 4, 1), 0, block);
    let past = [((12, 0, 0), (8, 4, 1)), ((0, 12, 0), (4, 8, 1)), ((0, 0, 12), (4, 4, 1)), ((12, 12, 12), (8, 8, 1))];
    for (at, size) in past {
        let n = bytes(RGBA8, size);
        check_sub(&mut g, array, 0, at, size, RGBA8, n, GL_INVALID_VALUE, "past the image");
    }
    image3(&mut g, array, 0, RGBA8, (16, 16, 1), 0, bytes(RGBA8, (16, 16, 1)));
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, buffer);
    unsafe { buffer_data(&mut g, GL_PIXEL_UNPACK_BUFFER, block as GLsizeiptr, NULL.cast(), GL_DYNAMIC_COPY) };
    assert!(!map_buffer_range(&mut g, GL_PIXEL_UNPACK_BUFFER, 0, block as GLsizeiptr, GL_MAP_WRITE_BIT).is_null());
    check_sub(&mut g, array, 0, (0, 0, 0), (4, 4, 1), RGBA8, block, GL_INVALID_OPERATION, "mapped");
    assert_eq!(unmap_buffer(&mut g, GL_PIXEL_UNPACK_BUFFER), GL_TRUE);
    check_sub(&mut g, array, 0, (0, 0, 0), (16, 16, 1), RGBA8, bytes(RGBA8, (16, 16, 1)), GL_INVALID_OPERATION, "past");
    assert!(diags().is_empty());
}

#[test]
fn every_format_reaches_the_executor_decoded() {
    // The executor gets an image of the decoded format, with the decoded
    // texels; the model keeps the compressed format.
    let (mut g, _) = Gl::current_es3(4, 4);
    for f in etc::FORMATS {
        let f = f.internalformat;
        bind_new(&mut g, GL_TEXTURE_2D);
        // 6x5: the second column and row of blocks are cropped.
        let src = blocks(bytes(f, (6, 5, 1)) as usize, f);
        flush(&mut g);
        let (before, from) = (g.dev.reads().len(), g.dev.log().len());
        image_of(&mut g, GL_TEXTURE_2D, f, (6, 5), &src);
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{f:#x}");
        let exec = exec_of(&mut g, GL_TEXTURE_2D);
        let sent = tex_images(&sent_since(&mut g, from));
        let e = format(f);
        let want = TexImage {
            texture: exec,
            target: GL_TEXTURE_2D,
            level: 0,
            internalformat: e.decoded,
            width: 6,
            height: 5,
            depth: 1,
            format: e.format,
            type_: e.type_,
            buffer: sent[0].buffer,
            buffer_offset: sent[0].buffer_offset,
        };
        assert_eq!(sent, [want], "{f:#x}");
        assert_ne!(sent[0].buffer, tex::NO_BUFFER);
        assert_eq!(g.dev.reads()[before..], [decoded(f, &src, (6, 5, 1), 0..5)], "{f:#x}");
        let level = level_of(&mut g, GL_TEXTURE_2D, 0, 0).unwrap();
        assert_eq!((level.internalformat, level.width, level.height), (f, 6, 5));
    }
    // The decoded formats: what WebGL 2 stores each as.
    let pairs: Vec<(GLenum, GLenum)> = etc::FORMATS.iter().map(|f| (f.internalformat, f.decoded)).collect();
    assert_eq!(pairs, [
        (GL_COMPRESSED_R11_EAC, tex::R16F),
        (GL_COMPRESSED_SIGNED_R11_EAC, tex::R16F),
        (GL_COMPRESSED_RG11_EAC, tex::RG16F),
        (GL_COMPRESSED_SIGNED_RG11_EAC, tex::RG16F),
        (RGB8, tex::RGB8),
        (GL_COMPRESSED_SRGB8_ETC2, tex::SRGB8),
        (GL_COMPRESSED_RGB8_PUNCHTHROUGH_ALPHA1_ETC2, tex::RGBA8),
        (GL_COMPRESSED_SRGB8_PUNCHTHROUGH_ALPHA1_ETC2, tex::SRGB8_ALPHA8),
        (RGBA8, tex::RGBA8),
        (GL_COMPRESSED_SRGB8_ALPHA8_ETC2_EAC, tex::SRGB8_ALPHA8),
    ]);
    // A block of zeros: individual mode, base colors 0, table 0, every
    // texel index 0, so each texel is 0 + 2 (ES 3.0.6 §C.1).
    bind_new(&mut g, GL_TEXTURE_2D);
    let before = g.dev.reads().len();
    image_of(&mut g, GL_TEXTURE_2D, RGB8, (4, 4), &[0; 8]);
    flush(&mut g);
    assert_eq!(g.dev.reads()[before..], [[2u8; 48].to_vec()]);
    assert!(diags().is_empty());
}

#[test]
fn sub_images_decode_their_region() {
    let (mut g, _) = Gl::current_es3(4, 4);
    bind_new(&mut g, GL_TEXTURE_2D);
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (18, 18), bytes(RGBA8, (18, 18, 1)), NULL);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let check = |g: &mut Gl, at: (i32, i32), size: (i32, i32), seed: u32| {
        let src = blocks(bytes(RGBA8, (size.0, size.1, 1)) as usize, seed);
        flush(g);
        let (before, from) = (g.dev.reads().len(), g.dev.log().len());
        sub(g, GL_TEXTURE_2D, 0, at, size, RGBA8, src.len() as GLsizei, src.as_ptr());
        assert_eq!(get_error(g), GL_NO_ERROR, "{at:?} {size:?}");
        let sent = tex_sub_images(&sent_since(g, from));
        let want = TexSubImage {
            texture: exec,
            target: GL_TEXTURE_2D,
            level: 0,
            x: at.0,
            y: at.1,
            z: 0,
            width: size.0,
            height: size.1,
            depth: 1,
            format: GL_RGBA,
            type_: GL_UNSIGNED_BYTE,
            buffer: sent[0].buffer,
            buffer_offset: sent[0].buffer_offset,
        };
        assert_eq!(sent, [want]);
        let (w, h) = (size.0 as usize, size.1 as usize);
        assert_eq!(g.dev.reads()[before..], [decoded(RGBA8, &src, (w, h, 1), 0..h)]);
    };
    check(&mut g, (4, 8), (8, 4), 3);
    // At the image's edge a region may end within its last blocks.
    check(&mut g, (16, 16), (2, 2), 4);
    check(&mut g, (0, 12), (18, 6), 5);
    // An empty region sends nothing.
    let from = g.dev.log().len();
    sub(&mut g, GL_TEXTURE_2D, 0, (4, 4), (0, 0), RGBA8, 0, NULL);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(tex_sub_images(&sent_since(&mut g, from)).is_empty());
    assert!(diags().is_empty());
}

#[test]
fn null_data_specifies_an_image_without_contents() {
    // dEQP specifies images from NULL with their full byte count; GLES
    // leaves their contents undefined, as glTexImage2D's.
    let (mut g, _) = Gl::current_es3(4, 4);
    bind_new(&mut g, GL_TEXTURE_2D);
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (18, 18), bytes(RGBA8, (18, 18, 1)), NULL);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = tex_images(&sent_since(&mut g, from));
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].buffer, sent[0].internalformat, sent[0].width), (tex::NO_BUFFER, tex::RGBA8, 18));
    assert_eq!(g.dev.reads().len(), before);
    // A 0x0 image needs no executor texture.
    bind_new(&mut g, GL_TEXTURE_2D);
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (0, 0), 0, NULL);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).exec()).unwrap(), None);
    assert_eq!(level_of(&mut g, GL_TEXTURE_2D, 0, 0).map(|l| l.internalformat), Some(RGBA8));
    assert!(diags().is_empty());
}

#[test]
fn cube_faces_and_array_layers_take_compressed_images() {
    let (mut g, _) = Gl::current_es3(4, 4);
    bind_new(&mut g, GL_TEXTURE_CUBE_MAP);
    tex_parameter_i(&mut g, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    let mut want = Vec::new();
    for (i, face) in FACES.enumerate() {
        let src = blocks(bytes(GL_COMPRESSED_RG11_EAC, (8, 8, 1)) as usize, i as u32);
        image_of(&mut g, face, GL_COMPRESSED_RG11_EAC, (8, 8), &src);
        want.push(decoded(GL_COMPRESSED_RG11_EAC, &src, (8, 8, 1), 0..8));
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = tex_images(&sent_since(&mut g, from));
    let faces: Vec<(GLenum, GLenum, GLenum)> = sent.iter().map(|t| (t.target, t.internalformat, t.type_)).collect();
    let half = format(GL_COMPRESSED_RG11_EAC).type_;
    assert_eq!(faces, FACES.map(|face| (face, tex::RG16F, half)).collect::<Vec<_>>());
    assert_eq!(g.dev.reads()[before..], want);
    assert!(with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_CUBE_MAP).sampling_complete()).unwrap());

    // A 2D array: every layer at once, then one layer.
    let array = GL_TEXTURE_2D_ARRAY;
    bind_new(&mut g, array);
    let f = GL_COMPRESSED_SRGB8_ALPHA8_ETC2_EAC;
    let src = blocks(bytes(f, (8, 4, 3)) as usize, 9);
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    unsafe { compressed_tex_image_3d(&mut g, array, 0, f, 8, 4, 3, 0, src.len() as GLsizei, src.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = tex_images(&sent_since(&mut g, from));
    assert_eq!((sent.len(), sent[0].target, sent[0].depth, sent[0].internalformat), (1, array, 3, tex::SRGB8_ALPHA8));
    assert_eq!(g.dev.reads()[before..], [decoded(f, &src, (8, 4, 3), 0..4)]);
    let layer = blocks(bytes(f, (4, 4, 1)) as usize, 10);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    sub3(&mut g, array, 0, (4, 0, 2), (4, 4, 1), f, layer.len() as GLsizei, layer.as_ptr());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = tex_sub_images(&sent_since(&mut g, from));
    assert_eq!(sent.iter().map(|t| (t.x, t.y, t.z, t.depth)).collect::<Vec<_>>(), [(4, 0, 2, 1)]);
    assert_eq!(g.dev.reads()[before..], [decoded(f, &layer, (4, 4, 1), 0..4)]);
    assert!(diags().is_empty());
}

#[test]
fn pixel_unpack_buffers_feed_the_decoder() {
    // The driver decodes, so it reads the blocks from its copy of the
    // store, reading the store back first when it holds none.
    let (mut g, _) = Gl::current_es3(4, 4);
    let src = blocks(bytes(RGB8, (4, 8, 1)) as usize, 11);
    let store: Vec<u8> = [&[0xEE; 16][..], &src].concat();
    // A vertex buffer: the driver keeps no copy of its store.
    let buffer = buffer_with(&mut g, GL_ARRAY_BUFFER, &store);
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, buffer);
    assert_eq!(contents(&mut g, buffer), None);
    bind_new(&mut g, GL_TEXTURE_2D);
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    image(&mut g, GL_TEXTURE_2D, 0, RGB8, (4, 8), src.len() as GLsizei, 16 as *const u8);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 1, "the store is read back");
    assert_eq!(contents(&mut g, buffer), Some(store.clone()));
    flush(&mut g);
    assert_eq!(g.dev.reads()[before..].last(), Some(&decoded(RGB8, &src, (4, 8, 1), 0..8)));
    // Now the driver holds a copy: no wait.
    let from = g.dev.log().len();
    let before = g.dev.reads().len();
    sub(&mut g, GL_TEXTURE_2D, 0, (0, 4), (4, 4), RGB8, 8, 16 as *const u8);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 0);
    flush(&mut g);
    assert_eq!(g.dev.reads()[before..], [decoded(RGB8, &src[..8], (4, 4, 1), 0..4)]);
    // An empty region reads nothing, from any offset.
    image(&mut g, GL_TEXTURE_2D, 1, RGB8, (0, 0), 0, 4096 as *const u8);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // A 2D array's layers.
    bind_new(&mut g, GL_TEXTURE_2D_ARRAY);
    let before = g.dev.reads().len();
    unsafe { compressed_tex_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, RGB8, 4, 4, 2, 0, 16, 16 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(g.dev.reads()[before..], [decoded(RGB8, &src[..16], (4, 4, 2), 0..4)]);
    assert!(diags().is_empty());
}

#[test]
fn storage_holds_the_decoded_format() {
    // ES 3.0.6 §3.8.4 takes Table 3.19's formats: the executor's storage
    // is of the decoded format, the model's levels of the compressed one,
    // and compressed sub-images fill them.
    let (mut g, _) = Gl::current_es3(4, 4);
    bind_new(&mut g, GL_TEXTURE_2D);
    flush(&mut g);
    let from = g.dev.log().len();
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 3, RGB8, 8, 8);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let storage = TexStorage {
        texture: exec,
        target: GL_TEXTURE_2D,
        levels: 3,
        internalformat: tex::RGB8,
        width: 8,
        height: 8,
        depth: 1,
    };
    assert!(sent_since(&mut g, from).contains(&Command::TexStorage(storage)));
    for (level, size) in [(0, 8), (1, 4), (2, 2)] {
        let l = level_of(&mut g, GL_TEXTURE_2D, 0, level).unwrap();
        assert_eq!((l.internalformat, l.width, l.height), (RGB8, size, size));
    }
    let src = blocks(8, 12);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    sub(&mut g, GL_TEXTURE_2D, 1, (0, 0), (4, 4), RGB8, 8, src.as_ptr());
    sub(&mut g, GL_TEXTURE_2D, 2, (0, 0), (2, 2), RGB8, 8, src.as_ptr());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = tex_sub_images(&sent_since(&mut g, from));
    let levels: Vec<(i32, i32)> = sent.iter().map(|t| (t.level, t.width)).collect();
    assert_eq!(levels, [(1, 4), (2, 2)]);
    assert_eq!(g.dev.reads()[before..], [decoded(RGB8, &src, (4, 4, 1), 0..4), decoded(RGB8, &src, (2, 2, 1), 0..2)]);
    // Immutable: no image may be specified again.
    image_of(&mut g, GL_TEXTURE_2D, RGB8, (8, 8), &blocks(32, 13));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A 2D array's storage; a 3D texture takes none of these formats.
    bind_new(&mut g, GL_TEXTURE_2D_ARRAY);
    let from = g.dev.log().len();
    tex_storage_3d(&mut g, GL_TEXTURE_2D_ARRAY, 1, GL_COMPRESSED_SIGNED_R11_EAC, 4, 4, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::TexStorage(s) if s.internalformat == tex::R16F && s.depth == 2)));
    bind_new(&mut g, GL_TEXTURE_3D);
    tex_storage_3d(&mut g, GL_TEXTURE_3D, 1, RGB8, 4, 4, 4);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn compressed_images_take_no_other_writes() {
    // ES 3.0.6 §3.8.6: a compressed image is written only by compressed
    // calls; it is no color attachment, and makes no mipmaps (dEQP's
    // negative_api.texture.generatemipmap).
    let (mut g, _) = Gl::current_es3(4, 4);
    let name = bind_new(&mut g, GL_TEXTURE_2D);
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (8, 8), bytes(RGBA8, (8, 8, 1)), NULL);
    let pixels = [0u8; 4 * 4 * 4];
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, pixels.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glTexSubImage2D");
    copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 0, 0, 4, 4);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glCopyTexSubImage2D");
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glGenerateMipmap");
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (0, 0), 0, NULL);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glGenerateMipmap of a 0x0 image");
    image(&mut g, GL_TEXTURE_2D, 0, RGBA8, (8, 8), bytes(RGBA8, (8, 8, 1)), NULL);
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 7)).unwrap();
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, name, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    // A 2D array's layers likewise.
    bind_new(&mut g, GL_TEXTURE_2D_ARRAY);
    image3(&mut g, GL_TEXTURE_2D_ARRAY, 0, RGBA8, (4, 4, 2), 0, bytes(RGBA8, (4, 4, 2)));
    unsafe {
        tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 1, 4, 4, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixels.as_ptr())
    };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glTexSubImage3D");
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 1, 0, 0, 4, 4);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glCopyTexSubImage3D");
    // Re-specifying it uncompressed is allowed.
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn large_decodes_go_in_slabs() {
    // 2048x1030 RGBA8 is about 8 MiB decoded: an image without data,
    // then slabs of at most 4 MiB, block rows of the one layer, each
    // staged and submitted by itself.
    let (mut g, _) = Gl::current_es3(4, 4);
    bind_new(&mut g, GL_TEXTURE_2D);
    let (w, h) = (2048usize, 1030usize);
    let src = blocks(bytes(RGBA8, (w as i32, h as i32, 1)) as usize, 14);
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    image_of(&mut g, GL_TEXTURE_2D, RGBA8, (w as i32, h as i32), &src);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let images = tex_images(&sent);
    assert_eq!((images.len(), images[0].buffer, images[0].height), (1, tex::NO_BUFFER, h as i32));
    let slabs: Vec<(i32, i32)> = tex_sub_images(&sent).iter().map(|t| (t.y, t.height)).collect();
    assert_eq!(slabs, [(0, 512), (512, 512), (1024, 6)]);
    let reads = &g.dev.reads()[before..];
    assert_eq!(reads.len(), 3, "one staging copy per slab");
    assert_eq!(reads[2], decoded(RGBA8, &src, (w, h, 1), 1024..1030));
    assert_eq!(reads.iter().map(Vec::len).sum::<usize>(), w * h * 4);
    let submits = g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Submit { .. })).count();
    assert!(submits >= 3, "{submits} submissions");
    // A 2D array goes in whole layers: 768 KiB each, five a slab.
    bind_new(&mut g, GL_TEXTURE_2D_ARRAY);
    let src = blocks(bytes(RGB8, (512, 512, 12)) as usize, 15);
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    let n = src.len() as GLsizei;
    unsafe { compressed_tex_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, RGB8, 512, 512, 12, 0, n, src.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let slabs: Vec<(i32, i32)> = tex_sub_images(&sent_since(&mut g, from)).iter().map(|t| (t.z, t.depth)).collect();
    assert_eq!(slabs, [(0, 5), (5, 5), (10, 2)]);
    let reads = &g.dev.reads()[before..];
    let layers = format(RGB8).decode_region(&src, (512, 512), 10..12, 0..512).unwrap();
    assert_eq!(reads[2], layers);
    // A sub-image as large goes the same way.
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    sub3(&mut g, GL_TEXTURE_2D_ARRAY, 0, (0, 0, 0), (512, 512, 12), RGB8, n, src.as_ptr());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let slabs: Vec<(i32, i32)> = tex_sub_images(&sent_since(&mut g, from)).iter().map(|t| (t.z, t.depth)).collect();
    assert_eq!(slabs, [(0, 5), (5, 5), (10, 2)]);
    assert_eq!(g.dev.reads()[before..].len(), 3);
    assert!(diags().is_empty());
}
