//! Uploads of `GL_FLOAT_32_UNSIGNED_INT_24_8_REV` texels into a
//! `GL_DEPTH32F_STENCIL8` image over `FakeDevice` (OpenGL ES 3.0.6
//! §3.8.3, Table 3.2): the driver stages them in tight rows under the
//! unpack state, as for any other type, and the executor draws them
//! (WebGL 2 takes no data of the type). From a pixel unpack buffer they
//! are staged from the driver's copy of the store.

use super::buffer_es3_tests::{bind, buffer_with, contents};
use super::draw_tests::sent_since;
use super::es3::*;
use super::tests::{Gl, diags};
use super::*;
use crate::kgpu::Call;
use kgpu_stream::{TexImage, TexSubImage, tex};
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const F32_248: GLenum = GL_FLOAT_32_UNSIGNED_INT_24_8_REV;
const DS: GLenum = GL_DEPTH_STENCIL;
/// The bytes of one texel (Table 3.4).
const TEXEL: usize = 8;

fn image_2d(g: &mut Gl, target: GLenum, ifmt: GLenum, (w, h): (i32, i32), type_: GLenum, pixels: *const u8) {
    unsafe { tex_image_2d(g, target, 0, ifmt as GLint, w, h, 0, DS, type_, pixels) }
}

fn sub_2d(g: &mut Gl, target: GLenum, (x, y, w, h): (i32, i32, i32, i32), pixels: *const u8) {
    unsafe { tex_sub_image_2d(g, target, 0, x, y, w, h, DS, F32_248, pixels) }
}

fn texture(g: &mut Gl, target: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(target, name)).unwrap();
    name
}

fn exec_of(g: &mut Gl, target: GLenum) -> u32 {
    with_context(g, |c, _| c.gl.bound_texture(target).exec()).unwrap().expect("an executor texture")
}

fn waits_since(g: &Gl, from: usize) -> usize {
    g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Wait { .. })).count()
}

/// Client bytes whose byte `i` is `i`, and the tight bytes of a
/// `w`x`h`x`d` region of texels laid out from `start` with `stride` bytes
/// per row and `image` per image.
fn layered(len: usize, start: usize, (stride, image): (usize, usize), (w, h, d): (usize, usize, usize))
    -> (Vec<u8>, Vec<u8>) {
    let client: Vec<u8> = (0..len).map(|i| i as u8).collect();
    let mut tight = Vec::new();
    for z in 0..d {
        for r in 0..h {
            let at = start + z * image + r * stride;
            tight.extend_from_slice(&client[at..at + w * TEXEL]);
        }
    }
    (client, tight)
}

fn error(g: &mut Gl) -> GLenum {
    get_error(g)
}

#[test]
fn texels_of_a_2d_image_and_sub_image_are_staged_under_the_unpack_state() {
    let (mut g, _) = Gl::current_es3(4, 4);
    texture(&mut g, GL_TEXTURE_2D);
    // Rows of 3 texels (24 bytes), one row and one texel in.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ALIGNMENT, 8);
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 3);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 1);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS, 1);
    })
    .unwrap();
    let (client, tight) = layered(24 * 3, 32, (24, 0), (2, 2, 1));
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH32F_STENCIL8, (2, 2), F32_248, client.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TextureCreate { .. },
        Command::TexImage(TexImage {
            texture, target: GL_TEXTURE_2D, level: 0, internalformat: GL_DEPTH32F_STENCIL8, width: 2, height: 2,
            depth: 1, format: DS, type_: F32_248, buffer, ..
        }),
    ] if texture == exec && buffer != tex::NO_BUFFER), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [tight]);
    // A sub-image of one column, from the same layout.
    let (_, tight) = layered(24 * 3, 32, (24, 0), (1, 2, 1));
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    sub_2d(&mut g, GL_TEXTURE_2D, (1, 0, 1, 2), client.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexSubImage(TexSubImage {
            texture, target: GL_TEXTURE_2D, level: 0, x: 1, y: 0, z: 0, width: 1, height: 2, depth: 1, format: DS,
            type_: F32_248, buffer, ..
        }),
    ] if texture == exec && buffer != tex::NO_BUFFER), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [tight]);
    assert!(diags().is_empty());
}

#[test]
fn a_cube_face_takes_texels_once_its_faces_are_alike() {
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.pixel_store(GL_UNPACK_ALIGNMENT, 1)).unwrap();
    texture(&mut g, GL_TEXTURE_CUBE_MAP);
    let faces: Vec<GLenum> = (0..6).map(|i| GL_TEXTURE_CUBE_MAP_POSITIVE_X + i).collect();
    for &face in &faces {
        image_2d(&mut g, face, GL_DEPTH32F_STENCIL8, (2, 2), F32_248, NULL);
    }
    let px: Vec<u8> = (0..2 * 2 * TEXEL).map(|i| i as u8).collect();
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    sub_2d(&mut g, faces[2], (0, 1, 2, 1), px.as_ptr());
    // Re-specifying a face as its siblings are keeps the cube alike.
    image_2d(&mut g, faces[5], GL_DEPTH32F_STENCIL8, (2, 2), F32_248, px.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexSubImage(TexSubImage { target: t, x: 0, y: 1, width: 2, height: 1, type_: F32_248, .. }),
        Command::TexImage(TexImage { target: i, width: 2, height: 2, type_: F32_248, buffer, .. }),
    ] if t == faces[2] && i == faces[5] && buffer != tex::NO_BUFFER), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [px[..2 * TEXEL].to_vec(), px.clone()]);
    // An immutable cube map has every face.
    texture(&mut g, GL_TEXTURE_CUBE_MAP);
    tex_storage_2d(&mut g, GL_TEXTURE_CUBE_MAP, 2, GL_DEPTH32F_STENCIL8, 2, 2);
    flush(&mut g);
    let from = g.dev.log().len();
    unsafe { tex_sub_image_2d(&mut g, faces[0], 1, 0, 0, 1, 1, DS, F32_248, px.as_ptr()) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [Command::TexSubImage(TexSubImage { level: 1, type_: F32_248, .. })]), "{sent:?}");
    assert!(diags().is_empty());
}

/// The six faces of a cube map, +X first.
fn cube_faces() -> Vec<GLenum> {
    (0..6).map(|i| GL_TEXTURE_CUBE_MAP_POSITIVE_X + i).collect()
}

/// Client texels of a `w`x`h` region whose bytes start at `seed`.
fn texels(seed: u8, (w, h): (usize, usize)) -> Vec<u8> {
    (0..w * h * TEXEL).map(|i| seed.wrapping_add(i as u8)).collect()
}

#[test]
fn texels_for_a_face_wait_until_the_cube_faces_are_alike() {
    // ES 3.0 lets each face take texels as it is specified; the executor
    // draws them, into a face it can attach only once the level's six
    // faces are alike. Until then no face is observable (the cube map is
    // incomplete), so each is specified empty and its writes wait, to be
    // sent in call order with the sixth face.
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.pixel_store(GL_UNPACK_ALIGNMENT, 1)).unwrap();
    texture(&mut g, GL_TEXTURE_CUBE_MAP);
    let faces = cube_faces();
    let ifmt = GL_DEPTH32F_STENCIL8;
    let (px0, column, px2, px5) = (texels(0, (2, 2)), texels(100, (1, 2)), texels(40, (2, 2)), texels(200, (2, 2)));
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    image_2d(&mut g, faces[0], ifmt, (2, 2), F32_248, px0.as_ptr());
    image_2d(&mut g, faces[1], ifmt, (2, 2), F32_248, NULL);
    sub_2d(&mut g, faces[0], (1, 0, 1, 2), column.as_ptr());
    image_2d(&mut g, faces[2], ifmt, (2, 2), F32_248, px2.as_ptr());
    image_2d(&mut g, faces[3], ifmt, (2, 2), F32_248, NULL);
    image_2d(&mut g, faces[4], ifmt, (2, 2), F32_248, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let exec = exec_of(&mut g, GL_TEXTURE_CUBE_MAP);
    let sent = sent_since(&mut g, from);
    // No record writes a texel: five images without data.
    assert_eq!(sent.len(), 6, "{sent:?}");
    assert!(matches!(sent[0], Command::TextureCreate { .. }), "{sent:?}");
    for (record, &face) in sent[1..].iter().zip(&faces) {
        assert!(matches!(record, Command::TexImage(TexImage {
            texture, target, width: 2, height: 2, type_: F32_248, buffer: tex::NO_BUFFER, ..
        }) if *texture == exec && *target == face), "{sent:?}");
    }
    assert_eq!(g.dev.reads().len(), reads, "no texels are staged for the executor");
    // The sixth face makes them alike: its own texels, then the held
    // writes in call order.
    let from = g.dev.log().len();
    image_2d(&mut g, faces[5], ifmt, (2, 2), F32_248, px5.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexImage(TexImage { target: t5, width: 2, height: 2, type_: F32_248, buffer: b5, .. }),
        Command::TexSubImage(TexSubImage {
            texture: e0, target: t0, level: 0, x: 0, y: 0, z: 0, width: 2, height: 2, depth: 1, format: DS,
            type_: F32_248, buffer: b0, ..
        }),
        Command::TexSubImage(TexSubImage {
            texture: e1, target: t1, level: 0, x: 1, y: 0, width: 1, height: 2, type_: F32_248, buffer: b1, ..
        }),
        Command::TexSubImage(TexSubImage {
            texture: e2, target: t2, level: 0, x: 0, y: 0, width: 2, height: 2, type_: F32_248, buffer: b2, ..
        }),
    ] if t5 == faces[5] && t0 == faces[0] && t1 == faces[0] && t2 == faces[2]
        && [e0, e1, e2] == [exec; 3]
        && ![b5, b0, b1, b2].contains(&tex::NO_BUFFER)), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [px5, px0, column.clone(), px2]);
    // Nothing waits any more, and a write into an alike face goes at once.
    let from = g.dev.log().len();
    sub_2d(&mut g, faces[1], (0, 0, 1, 2), column.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [Command::TexSubImage(TexSubImage { target, x: 0, width: 1, .. })]
        if target == faces[1]), "{sent:?}");
    assert!(diags().is_empty());
}

#[test]
fn respecifying_a_face_drops_the_texels_held_for_it() {
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.pixel_store(GL_UNPACK_ALIGNMENT, 1)).unwrap();
    texture(&mut g, GL_TEXTURE_CUBE_MAP);
    let faces = cube_faces();
    let ifmt = GL_DEPTH32F_STENCIL8;
    let (px0, px1, column) = (texels(0, (2, 2)), texels(50, (2, 2)), texels(100, (1, 2)));
    image_2d(&mut g, faces[0], ifmt, (2, 2), F32_248, px0.as_ptr());
    image_2d(&mut g, faces[1], ifmt, (2, 2), F32_248, px1.as_ptr());
    // Face 0 again, empty: its first texels are gone, and a sub-image
    // after it waits in their place.
    image_2d(&mut g, faces[0], ifmt, (2, 2), F32_248, NULL);
    sub_2d(&mut g, faces[0], (1, 0, 1, 2), column.as_ptr());
    // Face 3 of another size keeps the faces unlike after face 5.
    image_2d(&mut g, faces[2], ifmt, (2, 2), F32_248, NULL);
    image_2d(&mut g, faces[3], ifmt, (1, 1), F32_248, NULL);
    image_2d(&mut g, faces[4], ifmt, (2, 2), F32_248, NULL);
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    image_2d(&mut g, faces[5], ifmt, (2, 2), F32_248, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [Command::TexImage(TexImage { buffer: tex::NO_BUFFER, .. })]), "{sent:?}");
    let from = g.dev.log().len();
    image_2d(&mut g, faces[3], ifmt, (2, 2), F32_248, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexImage(TexImage { target: t3, buffer: tex::NO_BUFFER, .. }),
        Command::TexSubImage(TexSubImage { target: t1, x: 0, width: 2, height: 2, .. }),
        Command::TexSubImage(TexSubImage { target: t0, x: 1, width: 1, height: 2, .. }),
    ] if t3 == faces[3] && t1 == faces[1] && t0 == faces[0]), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [px1, column.clone()]);
    // glTexStorage2D gives every face alike, empty: what waited is gone.
    texture(&mut g, GL_TEXTURE_CUBE_MAP);
    image_2d(&mut g, faces[0], ifmt, (2, 2), F32_248, px0.as_ptr());
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    tex_storage_2d(&mut g, GL_TEXTURE_CUBE_MAP, 1, ifmt, 2, 2);
    sub_2d(&mut g, faces[2], (0, 0, 1, 2), column.as_ptr());
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexStorage(_),
        Command::TexSubImage(TexSubImage { target, .. }),
    ] if target == faces[2]), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [column]);
    assert!(diags().is_empty());
}

#[test]
fn texels_held_from_an_unpack_buffer_are_the_stores_at_the_call() {
    // The driver's copy of the texels is its own: a later write to the
    // store changes nothing the held write sends.
    let (mut g, _) = Gl::current_es3(4, 4);
    let store: Vec<u8> = (0..64).collect();
    let unpack = buffer_with(&mut g, es3::GL_PIXEL_UNPACK_BUFFER, &store);
    texture(&mut g, GL_TEXTURE_CUBE_MAP);
    let faces = cube_faces();
    image_2d(&mut g, faces[0], GL_DEPTH32F_STENCIL8, (2, 2), F32_248, 8 as *const u8);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let zeros = [0u8; 64];
    unsafe { super::buffer::buffer_sub_data(&mut g, es3::GL_PIXEL_UNPACK_BUFFER, 0, 64, zeros.as_ptr().cast()) };
    bind(&mut g, es3::GL_PIXEL_UNPACK_BUFFER, 0);
    for &face in &faces[1..5] {
        image_2d(&mut g, face, GL_DEPTH32F_STENCIL8, (2, 2), F32_248, NULL);
    }
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    image_2d(&mut g, faces[5], GL_DEPTH32F_STENCIL8, (2, 2), F32_248, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexImage(TexImage { buffer: tex::NO_BUFFER, .. }),
        Command::TexSubImage(TexSubImage { target, width: 2, height: 2, .. }),
    ] if target == faces[0]), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [store[8..40].to_vec()]);
    assert_eq!(contents(&mut g, unpack).as_deref(), Some(&zeros[..]));
    assert!(diags().is_empty());
}

#[test]
fn texels_of_an_array_image_are_staged_layer_by_layer() {
    let (mut g, _) = Gl::current_es3(4, 4);
    texture(&mut g, GL_TEXTURE_2D_ARRAY);
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ALIGNMENT, 8);
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 3);
        s.pixel_store(GL_UNPACK_IMAGE_HEIGHT, 3);
        s.pixel_store(GL_UNPACK_SKIP_IMAGES, 1);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 1);
        s.pixel_store(GL_UNPACK_SKIP_PIXELS, 1);
    })
    .unwrap();
    // Rows of 24 bytes, images of 72.
    let (stride, image) = (24, 72);
    let start = image + stride + TEXEL;
    let (client, tight) = layered(start + 2 * image, start, (stride, image), (2, 2, 2));
    flush(&mut g);
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    let array = GL_TEXTURE_2D_ARRAY;
    let ifmt = GL_DEPTH32F_STENCIL8 as GLint;
    unsafe { tex_image_3d(&mut g, array, 0, ifmt, 2, 2, 2, 0, DS, F32_248, client.as_ptr()) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TextureCreate { .. },
        Command::TexImage(TexImage { target: GL_TEXTURE_2D_ARRAY, depth: 2, type_: F32_248, buffer, .. }),
    ] if buffer != tex::NO_BUFFER), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [tight]);
    // Layer 1's first row, read from the first image of the layout.
    let (_, tight) = layered(start + 2 * image, start, (stride, image), (2, 1, 1));
    let (reads, from) = (g.dev.reads().len(), g.dev.log().len());
    unsafe { tex_sub_image_3d(&mut g, array, 0, 0, 0, 1, 2, 1, 1, DS, F32_248, client.as_ptr()) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [
        Command::TexSubImage(TexSubImage { z: 1, depth: 1, width: 2, height: 1, format: DS, type_: F32_248, .. }),
    ]), "{sent:?}");
    assert_eq!(g.dev.reads()[reads..], [tight]);
    assert!(diags().is_empty());
}

#[test]
fn texels_from_an_unpack_buffer_are_staged_from_the_drivers_copy() {
    // WebGL 2 reads no such texels from a buffer, so the driver stages
    // them from its copy of the store, reading the store back first when
    // it holds none, and never sends `TexSubImageFromBuffer`.
    let (mut g, _) = Gl::current_es3(4, 4);
    let store: Vec<u8> = (0..128).collect();
    // A vertex buffer: the driver keeps no copy of its store.
    let unpack = buffer_with(&mut g, GL_ARRAY_BUFFER, &store);
    bind(&mut g, GL_PIXEL_UNPACK_BUFFER, unpack);
    assert_eq!(contents(&mut g, unpack), None);
    texture(&mut g, GL_TEXTURE_2D);
    flush(&mut g);
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH32F_STENCIL8, (2, 2), F32_248, 8 as *const u8);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 1, "the store is read back");
    assert_eq!(contents(&mut g, unpack), Some(store.clone()));
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::TexSubImageFromBuffer(_))), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::TexImage(TexImage { type_: F32_248, .. }))), "{sent:?}");
    flush(&mut g);
    assert_eq!(g.dev.reads()[reads..].last().map(Vec::as_slice), Some(&store[8..40]));
    // With the copy held: no wait. Rows of 3 texels, one row in.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 3);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 1);
    })
    .unwrap();
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    sub_2d(&mut g, GL_TEXTURE_2D, (0, 0, 1, 2), 16 as *const u8);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert_eq!(waits_since(&g, from), 0);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent[..], [Command::TexSubImage(TexSubImage { width: 1, height: 2, .. })]), "{sent:?}");
    let rows: Vec<u8> = [&store[40..48], &store[64..72]].concat();
    assert_eq!(g.dev.reads()[reads..], [rows]);
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ROW_LENGTH, 0);
        s.pixel_store(GL_UNPACK_SKIP_ROWS, 0);
    })
    .unwrap();
    // An offset that is no whole texel, or a region past the store:
    // GL_INVALID_OPERATION, as for any upload from a buffer (§3.7.1).
    sub_2d(&mut g, GL_TEXTURE_2D, (0, 0, 1, 1), 4 as *const u8);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    sub_2d(&mut g, GL_TEXTURE_2D, (0, 0, 2, 2), 104 as *const u8);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // A 2D array's layers.
    texture(&mut g, GL_TEXTURE_2D_ARRAY);
    let reads = g.dev.reads().len();
    let array = GL_TEXTURE_2D_ARRAY;
    let ifmt = GL_DEPTH32F_STENCIL8 as GLint;
    unsafe { tex_image_3d(&mut g, array, 0, ifmt, 1, 2, 2, 0, DS, F32_248, 16 as *const u8) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    unsafe { tex_sub_image_3d(&mut g, array, 0, 0, 1, 1, 1, 1, 1, DS, F32_248, 96 as *const u8) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(g.dev.reads()[reads..], [store[16..48].to_vec(), store[96..104].to_vec()]);
    assert!(diags().is_empty());
}

#[test]
fn texel_upload_errors_are_es_3_0s() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let px = [0u8; 64];
    texture(&mut g, GL_TEXTURE_2D);
    // Table 3.2: the type is DEPTH32F_STENCIL8's only, and that format
    // takes no other.
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH24_STENCIL8, (2, 2), F32_248, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH32F_STENCIL8, (2, 2), GL_UNSIGNED_INT_24_8, px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH24_STENCIL8, (2, 2), GL_UNSIGNED_INT_24_8, NULL);
    sub_2d(&mut g, GL_TEXTURE_2D, (0, 0, 1, 1), px.as_ptr());
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // A sub-image reads no NULL client memory (a Kandelo choice).
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH32F_STENCIL8, (2, 2), F32_248, NULL);
    sub_2d(&mut g, GL_TEXTURE_2D, (0, 0, 1, 1), NULL);
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    // Depth and stencil images are no 3D images (§3.8.3).
    texture(&mut g, GL_TEXTURE_3D);
    let ifmt = GL_DEPTH32F_STENCIL8 as GLint;
    unsafe { tex_image_3d(&mut g, GL_TEXTURE_3D, 0, ifmt, 1, 1, 1, 0, DS, F32_248, px.as_ptr()) };
    assert_eq!(error(&mut g), GL_INVALID_OPERATION);
    // An ES 2.0 context has no such type.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    texture(&mut g, GL_TEXTURE_2D);
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH_STENCIL, (2, 2), F32_248, px.as_ptr());
    assert_ne!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}
