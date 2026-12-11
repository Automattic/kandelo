//! Pixel buffers over `FakeDevice` (OpenGL ES 3.0.6 §4.3.2, §3.7.1):
//! `glReadPixels` into a pixel pack buffer, on the GPU or packed by the
//! driver, its rows placed by the pack parameters there and in client
//! memory, and texture uploads from a pixel unpack buffer, which the
//! executor reads in place.

use super::buffer_es3_tests::{bind, buffer_with, contents, data, exec, gpu_store};
use super::draw_tests::sent_since;
use super::es3::*;
use super::tests::{Gl, diags};
use super::*;
use crate::kgpu::Call;
use std::vec::Vec;

fn read_to(g: &mut Gl, x: i32, y: i32, w: i32, h: i32, format: GLenum, type_: GLenum, offset: usize) {
    unsafe { read_pixels(g, x, y, w, h, format, type_, offset as *mut u8) }
}

fn waits_since(g: &Gl, from: usize) -> usize {
    g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Wait { .. })).count()
}

/// A 4x4 ES 3.0 pbuffer whose reads return pixel `i` as
/// (i, 2i, 3i, 255), with an element-hinted buffer of `size` bytes of
/// 0xEE bound to `GL_PIXEL_PACK_BUFFER`: it keeps a shadow, so the tests
/// see what happens to it.
fn pack_setup(size: usize) -> (Gl, GLuint) {
    let (mut g, _) = Gl::current_es3(4, 4);
    g.dev.pattern_reads(|i| [i as u8, 2 * i as u8, 3 * i as u8, 255]);
    let name = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &std::vec![0xEE; size]);
    bind(&mut g, GL_PIXEL_PACK_BUFFER, name);
    assert_eq!(contents(&mut g, name).map(|c| c.len()), Some(size));
    flush(&mut g);
    (g, name)
}

#[test]
fn a_read_into_a_pack_buffer_runs_on_the_gpu() {
    let (mut g, name) = pack_setup(40);
    let from = g.dev.log().len();
    read_to(&mut g, 1, 1, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 8);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 0, "the read is not waited for");
    let buffer = exec(&mut g, name);
    let sent = sent_since(&mut g, from);
    let read = kgpu_stream::ReadPixelsToBuffer {
        x: 1,
        y: 1,
        w: 2,
        h: 2,
        type_: GL_UNSIGNED_BYTE,
        buffer,
        offset: 8,
        stride: 8,
        flip: false,
    };
    assert!(sent.contains(&Command::ReadPixelsToBuffer(read)), "{sent:?}");
    // The driver no longer knows the store's contents.
    assert_eq!(contents(&mut g, name), None);
    let mut expected = std::vec![0xEE; 40];
    for (i, px) in expected[8..24].chunks_exact_mut(4).enumerate() {
        px.copy_from_slice(&[i as u8, 2 * i as u8, 3 * i as u8, 255]);
    }
    assert_eq!(gpu_store(&mut g, name), expected);
}

#[test]
fn a_clipped_padded_read_starts_at_its_first_inside_pixel() {
    let (mut g, name) = pack_setup(64);
    state(&mut g, |s| s.pixel_store(GL_PACK_ALIGNMENT, 8)).unwrap();
    // A 3x3 read from (-1, -1): the inside 2x2 lands one row (16 bytes,
    // 12 padded to 8) and one pixel in.
    let from = g.dev.log().len();
    read_to(&mut g, -1, -1, 3, 3, GL_RGBA, GL_UNSIGNED_BYTE, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let read = sent.iter().find_map(|c| match c {
        Command::ReadPixelsToBuffer(r) => Some(*r),
        _ => None,
    });
    let r = read.expect("a pack read");
    assert_eq!((r.x, r.y, r.w, r.h, r.offset, r.stride), (0, 0, 2, 2, 4 + 16 + 4, 16));
    let _ = name;
}

/// Sets ES 3.0's three pack parameters.
fn pack_params(g: &mut Gl, row_length: i32, skip_rows: i32, skip_pixels: i32) {
    state(g, |s| {
        s.pixel_store(GL_PACK_ROW_LENGTH, row_length);
        s.pixel_store(GL_PACK_SKIP_ROWS, skip_rows);
        s.pixel_store(GL_PACK_SKIP_PIXELS, skip_pixels);
    })
    .unwrap();
    assert_eq!(get_error(g), GL_NO_ERROR);
}

#[test]
fn pack_parameters_place_rows_in_client_memory() {
    // ES 3.0.6 §4.3.2: rows of 3 pixels, one row and one pixel skipped, so
    // row r of a 2x2 read starts at (1 + r) * 12 + 4.
    let (mut g, _) = Gl::current_es3(4, 4);
    g.dev.pattern_reads(|i| [i as u8 + 1, 0, 0, 255]);
    pack_params(&mut g, 3, 1, 1);
    let mut pixels = [0xEEu8; 36];
    unsafe { read_pixels(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, pixels.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let mut expected = [0xEEu8; 36];
    for (r, c) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let at = (1 + r) * 12 + (1 + c) * 4;
        expected[at..at + 4].copy_from_slice(&[(r * 2 + c) as u8 + 1, 0, 0, 255]);
    }
    assert_eq!(pixels, expected);
    // The skipped range counts against a robust read's buffer size.
    let mut small = [0u8; 35];
    unsafe {
        readn_pixels(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 35, small.as_mut_ptr())
    };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn pack_parameters_place_rows_in_a_pack_buffer() {
    let (mut g, name) = pack_setup(64);
    pack_params(&mut g, 3, 1, 1);
    // The executor writes the read pair in place: the first pixel lands a
    // row (12 bytes) and a pixel past the offset.
    let from = g.dev.log().len();
    read_to(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let r = sent_since(&mut g, from)
        .iter()
        .find_map(|c| match c {
            Command::ReadPixelsToBuffer(r) => Some(*r),
            _ => None,
        })
        .expect("a pack read");
    assert_eq!((r.offset, r.stride), (4 + 12 + 4, 12));
    let mut expected = std::vec![0xEE; 64];
    for (r, c) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let at = 4 + (1 + r) * 12 + (1 + c) * 4;
        let i = r * 2 + c;
        expected[at..at + 4].copy_from_slice(&[i as u8, 2 * i as u8, 3 * i as u8, 255]);
    }
    assert_eq!(gpu_store(&mut g, name), expected);
    // The range past the skips must fit the store.
    read_to(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 32);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    let _ = name;
}

#[test]
fn rows_shorter_than_the_read_overlap_in_order() {
    // GL_PACK_ROW_LENGTH 1 under a 2-pixel-wide read puts each row one
    // pixel past the last: each row overwrites the one before it from its
    // first pixel, as the rows land in order. The executor takes no
    // stride under a row, so the driver packs them.
    let (mut g, name) = pack_setup(16);
    pack_params(&mut g, 1, 0, 0);
    read_to(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let px = |i: u8| [i, 2 * i, 3 * i, 255];
    let mut expected = std::vec![0xEE; 16];
    expected[0..4].copy_from_slice(&px(0));
    expected[4..8].copy_from_slice(&px(2));
    expected[8..12].copy_from_slice(&px(3));
    assert_eq!(gpu_store(&mut g, name), expected);
}

#[test]
fn pack_read_errors_follow_es3() {
    let (mut g, name) = pack_setup(16);
    // A 2x2 RGBA read needs 16 bytes: from offset 1 it passes the store.
    read_to(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A 16-bit type's offset is a whole number of its units.
    read_to(&mut g, 0, 0, 1, 1, GL_BGRA_EXT, GL_UNSIGNED_SHORT_4_4_4_4_REV_EXT, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A mapped pack buffer.
    assert!(!map_buffer_range(&mut g, GL_PIXEL_PACK_BUFFER, 0, 4, GL_MAP_READ_BIT).is_null());
    read_to(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(unmap_buffer(&mut g, GL_PIXEL_PACK_BUFFER), GL_TRUE);
    // Offset 0 is a valid offset, not a NULL pointer.
    read_to(&mut g, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // The pair rules are glReadPixels' own.
    read_to(&mut g, 0, 0, 1, 1, GL_RGB, GL_UNSIGNED_BYTE, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    let _ = name;
}

#[test]
fn other_pairs_are_packed_by_the_driver_and_uploaded() {
    let (mut g, name) = pack_setup(24);
    // Tight rows: one upload of both rows, after a wait.
    let from = g.dev.log().len();
    read_to(&mut g, 0, 0, 2, 2, GL_BGRA_EXT, GL_UNSIGNED_BYTE, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 1);
    let exec = exec(&mut g, name);
    let uploads = |sent: &[Command]| -> Vec<(u32, u32)> {
        sent.iter()
            .filter_map(|c| match *c {
                Command::BufferSubData { buffer, offset, size, .. } if buffer == exec => Some((offset, size)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(uploads(&sent_since(&mut g, from)), [(4, 16)]);
    let mut expected = std::vec![0xEE; 24];
    for (i, px) in expected[4..20].chunks_exact_mut(4).enumerate() {
        px.copy_from_slice(&[3 * i as u8, 2 * i as u8, i as u8, 255]);
    }
    // The shadow follows the upload, as for glBufferSubData.
    assert_eq!(contents(&mut g, name).unwrap(), expected);
    assert_eq!(gpu_store(&mut g, name), expected);
    // Padded rows are uploaded one by one, leaving the padding as it was.
    data(&mut g, GL_PIXEL_PACK_BUFFER, &[0xEE; 24], GL_STATIC_READ);
    flush(&mut g);
    let from = g.dev.log().len();
    read_to(&mut g, 0, 0, 1, 2, GL_BGRA_EXT, GL_UNSIGNED_SHORT_4_4_4_4_REV_EXT, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(uploads(&sent_since(&mut g, from)), [(2, 2), (6, 2)]);
    let store = gpu_store(&mut g, name);
    assert_eq!((&store[..2], &store[4..6], &store[8..]), (&[0xEE; 2][..], &[0xEE; 2][..], &[0xEE; 16][..]));
}

#[test]
fn uploads_from_an_unpack_buffer_run_on_the_gpu() {
    // ES 3.0.6 §3.7.1: with a buffer bound to GL_PIXEL_UNPACK_BUFFER,
    // `pixels` is an offset into its store. The executor reads the store
    // in place, with the unpack skips folded into the offset.
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut texture = 0;
    unsafe { gen_textures(&mut g, 1, &mut texture) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, texture)).unwrap();
    let texels: Vec<u8> = (0..64).collect();
    let unpack = buffer_with(&mut g, GL_PIXEL_UNPACK_BUFFER, &texels);
    flush(&mut g);
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    let offset = 8 as *const u8;
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, offset) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let image = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).exec()).unwrap().unwrap();
    let buffer = exec(&mut g, unpack);
    let upload = |x, y, width, height, offset, row_length| {
        Command::TexSubImageFromBuffer(kgpu_stream::TexSubImageFromBuffer {
            texture: image, target: GL_TEXTURE_2D, level: 0, x, y, z: 0, width, height, depth: 1, format: GL_RGBA,
            type_: GL_UNSIGNED_BYTE, buffer, offset, row_length, image_height: 0, alignment: 4,
        })
    };
    let sent = sent_since(&mut g, from);
    assert_eq!(sent.last(), Some(&upload(0, 0, 2, 2, 8, 0)), "{sent:?}");
    assert!(matches!(sent[sent.len() - 2], Command::TextureImage(t) if t.buffer == kgpu_stream::tex::NO_BUFFER));
    // A sub-image: rows of 3 pixels, one row and one pixel in.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 3);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 1);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS, 1);
    })
    .unwrap();
    let from = g.dev.log().len();
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 1, 0, 1, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(sent_since(&mut g, from), [upload(1, 0, 1, 2, 4 + 12 + 4, 3)]);
    flush(&mut g);
    assert_eq!(g.dev.reads().len(), reads, "nothing is staged");
    // The bytes read: 20 + 12 + 4 = 36 of 64. Past the store, at an
    // offset that is not a whole number of the type's units, or from a
    // mapped store: GL_INVALID_OPERATION, and nothing is sent.
    let from = g.dev.log().len();
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 36 as *const u8) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 0);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 0);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS, 0);
    })
    .unwrap();
    let s4444 = GL_UNSIGNED_SHORT_4_4_4_4;
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, s4444, 1 as *const u8) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(sent_since(&mut g, from), []);
    assert!(!map_buffer_range(&mut g, GL_PIXEL_UNPACK_BUFFER, 0, 4, GL_MAP_READ_BIT).is_null());
    let from = g.dev.log().len();
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(sent_since(&mut g, from), []);
    assert_eq!(unmap_buffer(&mut g, GL_PIXEL_UNPACK_BUFFER), GL_TRUE);
    // With the binding cleared, uploads read client memory again.
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, 0);
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, texels.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn volume_uploads_from_an_unpack_buffer_read_its_images() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let store: Vec<u8> = (0..128).collect();
    let unpack = buffer_with(&mut g, GL_PIXEL_UNPACK_BUFFER, &store);
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_IMAGE_HEIGHT, 3);
        s.pixel_store(GL_UNPACK_SKIP_IMAGES, 1);
    })
    .unwrap();
    flush(&mut g);
    let from = g.dev.log().len();
    // 2x2x2 RGBA8 images of 3 rows of 8 bytes: one image (24 bytes) in.
    unsafe {
        tex_image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8 as GLint, 2, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, 4 as *const u8)
    };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let image = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_3D).exec()).unwrap().unwrap();
    let buffer = exec(&mut g, unpack);
    let sent = sent_since(&mut g, from);
    let want = kgpu_stream::TexSubImageFromBuffer {
        texture: image, target: GL_TEXTURE_3D, level: 0, x: 0, y: 0, z: 0, width: 2, height: 2, depth: 2,
        format: GL_RGBA, type_: GL_UNSIGNED_BYTE, buffer, offset: 28, row_length: 0, image_height: 3, alignment: 4,
    };
    assert_eq!(sent.last(), Some(&Command::TexSubImageFromBuffer(want)), "{sent:?}");
    // The region ends 24 + 24 + 8 + 8 = 64 bytes past `pixels`: from 64
    // it ends at the store's end, from 68 past it.
    let sub = |g: &mut Gl, offset: usize| unsafe {
        tex_sub_image_3d(g, GL_TEXTURE_3D, 0, 0, 0, 0, 2, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, offset as *const u8);
        get_error(g)
    };
    assert_eq!(sub(&mut g, 64), GL_NO_ERROR);
    assert_eq!(sub(&mut g, 68), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn srgb_uploads_from_an_unpack_buffer_are_staged_from_the_drivers_copy() {
    // WEBGL-SRGB-UNPACK-BUFFER-UNDECODED: an sRGB image is filled from the
    // driver's copy of the store, as from client memory, reading the
    // store back first when the driver holds none; other formats still
    // read the store in place.
    let (mut g, _) = Gl::current_es3(4, 4);
    let store: Vec<u8> = (0..128).collect();
    // A vertex buffer: the driver keeps no copy of its store.
    let unpack = buffer_with(&mut g, GL_ARRAY_BUFFER, &store);
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, unpack);
    assert_eq!(contents(&mut g, unpack), None);
    let mut textures = [0; 3];
    unsafe { gen_textures(&mut g, 3, textures.as_mut_ptr()) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, textures[0])).unwrap();
    flush(&mut g);
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    let srgb = GL_SRGB8_ALPHA8 as GLint;
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, srgb, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, 8 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 1, "the store is read back");
    assert_eq!(contents(&mut g, unpack), Some(store.clone()));
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::TexSubImageFromBuffer(_))), "{sent:?}");
    flush(&mut g);
    assert_eq!(g.dev.reads()[reads..].last().map(Vec::as_slice), Some(&store[8..24]));
    // Now the driver holds a copy: no wait. Rows of 3 pixels, one row and
    // one pixel in, as from client memory.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 3);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 1);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS, 1);
    })
    .unwrap();
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 1, 0, 1, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 0);
    flush(&mut g);
    let rows: Vec<u8> = [&store[20..24], &store[32..36]].concat();
    assert_eq!(g.dev.reads()[reads..], [rows]);
    // Past the store: GL_INVALID_OPERATION, as for any upload from it.
    unsafe { tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 120 as *const u8) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 0);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 0);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS, 0);
    })
    .unwrap();
    // A 2D array's layers.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D_ARRAY, textures[1])).unwrap();
    let reads = g.dev.reads().len();
    let array = GL_TEXTURE_2D_ARRAY;
    unsafe { tex_image_3d(&mut g, array, 0, srgb, 2, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, 16 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    unsafe { tex_sub_image_3d(&mut g, array, 0, 0, 0, 1, 2, 2, 1, GL_RGBA, GL_UNSIGNED_BYTE, 64 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(g.dev.reads()[reads..], [store[16..48].to_vec(), store[64..80].to_vec()]);
    // An RGBA8 image still reads the store in place.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, textures[2])).unwrap();
    let from = g.dev.log().len();
    let rgba8 = GL_RGBA8 as GLint;
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, rgba8, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, 8 as *const u8) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent.last(), Some(Command::TexSubImageFromBuffer(_))), "{sent:?}");
    assert!(diags().is_empty());
}
