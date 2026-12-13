//! OpenGL ES 3.0's texture state over `FakeDevice`: the parameters of
//! ES 3.0.6 §3.8.7 (Table 3.16) with their errors and queries (§6.1.3,
//! Table 6.10), the 3D and 2D array targets with their uploads, copies,
//! mipmaps and samplers (§3.8.1, §3.8.3, §3.8.5, §3.8.11, §3.8.13), the
//! level range of §3.8.10.4, immutable storage (§3.8.4), depth
//! comparison through shadow samplers (§3.8.16), the swizzle each draw
//! sends for the emitted shaders to apply (§3.9.2.1), and an ES 2.0
//! context's answers to all of it.

use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, array_buffer, floats, sent_since};
use super::es3::*;
use super::tests::{Gl, diags, ints};
use super::*;
use kgpu_stream::{TexImage, TexStorage, tex, uni};
use core::ffi::c_char;
use std::ffi::CString;
use std::string::String;
use std::sync::Mutex;
use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();
const TARGETS: [GLenum; 4] = [GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY];

/// Table 3.16's parameters that ES 3.0 adds, with their Table 6.10
/// initial values as `glGetTexParameterfv` answers them.
const ES3_PARAMS: [(GLenum, f32); 12] = [
    (GL_TEXTURE_SWIZZLE_R, GL_RED as f32),
    (GL_TEXTURE_SWIZZLE_G, GL_GREEN as f32),
    (GL_TEXTURE_SWIZZLE_B, GL_BLUE as f32),
    (GL_TEXTURE_SWIZZLE_A, GL_ALPHA as f32),
    (GL_TEXTURE_MIN_LOD, -1000.0),
    (GL_TEXTURE_MAX_LOD, 1000.0),
    (GL_TEXTURE_BASE_LEVEL, 0.0),
    (GL_TEXTURE_MAX_LEVEL, 1000.0),
    (GL_TEXTURE_COMPARE_MODE, GL_NONE as f32),
    (GL_TEXTURE_COMPARE_FUNC, GL_LEQUAL as f32),
    (GL_TEXTURE_WRAP_R, GL_REPEAT as f32),
    (GL_TEXTURE_IMMUTABLE_LEVELS, 0.0),
];

fn param_i(g: &mut Gl, target: GLenum, pname: GLenum) -> Option<i32> {
    get_tex_parameter(g, target, pname).map(|v| v.integers().0[0])
}

fn param_f(g: &mut Gl, target: GLenum, pname: GLenum) -> Option<f32> {
    get_tex_parameter(g, target, pname).map(|v| v.floats().0[0])
}

#[allow(clippy::too_many_arguments)]
fn image_3d(
    g: &mut impl Gpu,
    target: GLenum,
    level: i32,
    ifmt: GLenum,
    w: i32,
    h: i32,
    d: i32,
    format: GLenum,
    type_: GLenum,
) {
    unsafe { tex_image_3d(g, target, level, ifmt as GLint, w, h, d, 0, format, type_, NULL) }
}

fn image_2d(g: &mut Gl, target: GLenum, ifmt: GLenum, w: i32, h: i32, format: GLenum, type_: GLenum) {
    unsafe { tex_image_2d(g, target, 0, ifmt as GLint, w, h, 0, format, type_, NULL) }
}

/// Runs `call` on `g` and checks that it ended the process with
/// `report`, after the driver lock was released; `g` is handed back.
fn ends_the_process(g: Gl, report: &str, call: impl FnOnce(&mut &Mutex<Gl>)) -> Gl {
    diags();
    let shared = Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(&mut &shared)));
    assert!(r.is_err(), "{report}: the call returned");
    assert_eq!(diags(), [std::format!("kandelo-gl: {report} not implemented\n")]);
    shared.into_inner().unwrap()
}

#[test]
fn es3_parameters_start_at_table_6_10s_values() {
    let (mut g, _) = Gl::current_es3(4, 4);
    for target in TARGETS {
        for (pname, initial) in ES3_PARAMS {
            assert_eq!(param_f(&mut g, target, pname), Some(initial), "{target:#x} {pname:#x}");
            assert_eq!(param_i(&mut g, target, pname), Some(initial as i32), "{target:#x} {pname:#x}");
        }
        // Only glTexStorage* makes a texture immutable.
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_IMMUTABLE_FORMAT), Some(GL_FALSE as i32));
        // GLES 2.0's four, as before.
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_WRAP_S), Some(GL_REPEAT as i32));
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x}");
        // Any other pname names no parameter: ES 3.0 has no others.
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_BINDING_3D), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    }
    assert!(diags().is_empty());
}

#[test]
fn es3_parameters_take_table_3_16s_values() {
    let (mut g, _) = Gl::current_es3(4, 4);
    for target in TARGETS {
        let set_i = |g: &mut Gl, pname, v: GLint| tex_parameter_i(g, target, pname, v);
        let set_f = |g: &mut Gl, pname, v: GLfloat| tex_parameter_f(g, target, pname, v);
        // Each swizzle takes the four components, ZERO and ONE.
        for pname in GL_TEXTURE_SWIZZLE_R..=GL_TEXTURE_SWIZZLE_A {
            for value in [GL_RED, GL_GREEN, GL_BLUE, GL_ALPHA, GL_ZERO, GL_ONE] {
                set_i(&mut g, pname, value as GLint);
                assert_eq!(get_error(&mut g), GL_NO_ERROR);
                assert_eq!(param_i(&mut g, target, pname), Some(value as i32));
            }
            set_i(&mut g, pname, GL_RGBA as GLint);
            assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
            set_f(&mut g, pname, GL_RED as f32 + 0.5);
            assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
            assert_eq!(param_i(&mut g, target, pname), Some(GL_ONE as i32), "unchanged");
        }
        // Levels of detail are any floats.
        set_f(&mut g, GL_TEXTURE_MIN_LOD, -2.5);
        set_i(&mut g, GL_TEXTURE_MAX_LOD, 7);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert_eq!(param_f(&mut g, target, GL_TEXTURE_MIN_LOD), Some(-2.5));
        assert_eq!(param_f(&mut g, target, GL_TEXTURE_MAX_LOD), Some(7.0));
        // §6.1.2: an integer query rounds a float to the nearest integer.
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_MIN_LOD), Some(-3));
        // Levels are non-negative integers; a float rounds.
        for pname in [GL_TEXTURE_BASE_LEVEL, GL_TEXTURE_MAX_LEVEL] {
            set_i(&mut g, pname, 3);
            assert_eq!(get_error(&mut g), GL_NO_ERROR);
            set_f(&mut g, pname, 4.6);
            assert_eq!(get_error(&mut g), GL_NO_ERROR);
            assert_eq!(param_i(&mut g, target, pname), Some(5));
            set_i(&mut g, pname, -1);
            assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
            set_f(&mut g, pname, -1.0);
            assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
            assert_eq!(param_i(&mut g, target, pname), Some(5), "unchanged");
        }
        // Comparison: the mode is NONE or COMPARE_REF_TO_TEXTURE, the
        // function one of §4.1.5's.
        set_i(&mut g, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        set_i(&mut g, GL_TEXTURE_COMPARE_MODE, GL_LEQUAL as GLint);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_COMPARE_MODE), Some(GL_COMPARE_REF_TO_TEXTURE as i32));
        for func in [GL_NEVER, GL_LESS, GL_EQUAL, GL_LEQUAL, GL_GREATER, GL_NOTEQUAL, GL_GEQUAL, GL_ALWAYS] {
            set_f(&mut g, GL_TEXTURE_COMPARE_FUNC, func as f32);
            assert_eq!(get_error(&mut g), GL_NO_ERROR);
            assert_eq!(param_i(&mut g, target, GL_TEXTURE_COMPARE_FUNC), Some(func as i32));
        }
        set_i(&mut g, GL_TEXTURE_COMPARE_FUNC, GL_NONE as GLint);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        // WRAP_R takes the wrap modes.
        for wrap in [GL_CLAMP_TO_EDGE, GL_MIRRORED_REPEAT, GL_REPEAT] {
            set_i(&mut g, GL_TEXTURE_WRAP_R, wrap as GLint);
            assert_eq!(get_error(&mut g), GL_NO_ERROR);
            assert_eq!(param_i(&mut g, target, GL_TEXTURE_WRAP_R), Some(wrap as i32));
        }
        set_i(&mut g, GL_TEXTURE_WRAP_R, GL_NEAREST as GLint);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        // The immutability queries are not parameters to set.
        set_i(&mut g, GL_TEXTURE_IMMUTABLE_FORMAT, 0);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        set_i(&mut g, GL_TEXTURE_IMMUTABLE_LEVELS, 0);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        // GLES 2.0's parameters apply to ES 3.0's targets too.
        set_i(&mut g, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_MIN_FILTER), Some(GL_NEAREST as i32));
    }
    assert!(diags().is_empty());
}

#[test]
fn parameters_belong_to_the_texture_object() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut names = [0; 2];
    unsafe { gen_textures(&mut g, 2, names.as_mut_ptr()) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_3D, names[0])).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_SWIZZLE_R, GL_ZERO as GLint);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_3D, names[1])).unwrap();
    assert_eq!(param_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_SWIZZLE_R), Some(GL_RED as i32));
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_3D, names[0])).unwrap();
    assert_eq!(param_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_SWIZZLE_R), Some(GL_ZERO as i32));
    // The 3D default texture is the unit's when 0 is bound.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_3D, 0)).unwrap();
    assert_eq!(param_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_SWIZZLE_R), Some(GL_RED as i32));
    // A texture without an executor texture holds what is set: nothing
    // is sent until it gets one.
    flush(&mut g);
    let from = g.dev.log().len();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 2);
    tex_parameter_f(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LOD, 3.0);
    assert!(sent_since(&mut g, from).is_empty());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn volume_targets_bind_like_2d_ones() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut names = [0; 2];
    unsafe { gen_textures(&mut g, 2, names.as_mut_ptr()) };
    let [a, b] = names;
    state(&mut g, |s| {
        s.active_texture(GL_TEXTURE0 + 5);
        s.bind_texture(GL_TEXTURE_3D, a);
        s.bind_texture(GL_TEXTURE_2D_ARRAY, b);
    })
    .unwrap();
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_3D), [a as i32]);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_2D_ARRAY), [b as i32]);
    assert_eq!(is_texture(&mut g, a), GL_TRUE);
    // A texture's target is fixed by its first binding.
    for (target, name) in [(GL_TEXTURE_2D, a), (GL_TEXTURE_2D_ARRAY, a), (GL_TEXTURE_3D, b), (GL_TEXTURE_CUBE_MAP, b)] {
        state(&mut g, |s| s.bind_texture(target, name)).unwrap();
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{target:#x} {name}");
    }
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_3D), [a as i32]);
    // Each unit has its own bindings.
    state(&mut g, |s| s.active_texture(GL_TEXTURE0)).unwrap();
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_3D), [0]);
    // Deleting unbinds from every unit.
    unsafe { delete_textures(&mut g, 2, names.as_ptr()) };
    state(&mut g, |s| s.active_texture(GL_TEXTURE0 + 5)).unwrap();
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_3D), [0]);
    assert_eq!(ints(&mut g, GL_TEXTURE_BINDING_2D_ARRAY), [0]);
    assert_eq!(is_texture(&mut g, a), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn tex_image_3d_specifies_images_without_texels() {
    let (mut g, _) = Gl::current_es3(4, 4);
    flush(&mut g);
    let from = g.dev.log().len();
    for target in [GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY] {
        image_3d(&mut g, target, 0, GL_RGBA, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE);
        image_3d(&mut g, target, 1, GL_RGBA8, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE);
        image_3d(&mut g, target, 2, GL_R32F, 0, 2, 2, GL_RED, GL_FLOAT);
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x}");
        let levels = with_context(&mut g, |c, _| {
            let t = c.gl.bound_texture(target);
            [t.level(0, 0), t.level(0, 1), t.level(0, 2)]
        })
        .unwrap();
        let [l0, l1, l2] = levels.map(|l| l.expect("specified"));
        assert_eq!((l0.width, l0.height, l0.depth, l0.internalformat), (0, 0, 0, GL_RGBA));
        assert_eq!((l1.width, l1.height, l1.depth, l1.internalformat), (4, 4, 0, GL_RGBA8));
        assert_eq!((l2.width, l2.height, l2.depth, l2.internalformat), (0, 2, 2, GL_R32F));
    }
    // An image without texels gives the executor nothing to hold.
    assert!(sent_since(&mut g, from).is_empty());
    // A depth image is a 2D array's, not a 3D texture's.
    image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_DEPTH_COMPONENT16, 0, 0, 0, tex::DEPTH_COMPONENT, GL_UNSIGNED_SHORT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    image_3d(&mut g, GL_TEXTURE_3D, 0, GL_DEPTH_COMPONENT16, 0, 0, 0, tex::DEPTH_COMPONENT, GL_UNSIGNED_SHORT);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    image_3d(&mut g, GL_TEXTURE_3D, 0, GL_DEPTH24_STENCIL8, 0, 0, 0, GL_DEPTH_STENCIL, GL_UNSIGNED_INT_24_8);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn tex_image_3d_errors() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let check = |g: &mut Gl, target, level, ifmt, (w, h, d), format, type_, want: GLenum| {
        image_3d(g, target, level, ifmt, w, h, d, format, type_);
        assert_eq!(get_error(g), want, "{target:#x} level {level} {ifmt:#x} {w}x{h}x{d} {format:#x} {type_:#x}");
    };
    let (rgba, ub) = (GL_RGBA, GL_UNSIGNED_BYTE);
    // Only the 3D and 2D array targets.
    for target in [GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_CUBE_MAP_POSITIVE_X] {
        check(&mut g, target, 0, rgba, (0, 0, 0), rgba, ub, GL_INVALID_ENUM);
    }
    // Formats and types are enums; internal formats values.
    check(&mut g, GL_TEXTURE_3D, 0, rgba, (0, 0, 0), GL_FLOAT_MAT2, ub, GL_INVALID_ENUM);
    check(&mut g, GL_TEXTURE_3D, 0, rgba, (0, 0, 0), rgba, GL_FLOAT_MAT2, GL_INVALID_ENUM);
    // GL_BGRA_EXT is a format, of its own internal format only.
    check(&mut g, GL_TEXTURE_3D, 0, rgba, (0, 0, 0), GL_BGRA_EXT, ub, GL_INVALID_OPERATION);
    check(&mut g, GL_TEXTURE_3D, 0, 0x1234, (0, 0, 0), rgba, ub, GL_INVALID_VALUE);
    // Levels from 0 to log2 of the target's largest size.
    check(&mut g, GL_TEXTURE_3D, -1, rgba, (0, 0, 0), rgba, ub, GL_INVALID_VALUE);
    check(&mut g, GL_TEXTURE_3D, 8, rgba, (0, 0, 0), rgba, ub, GL_NO_ERROR);
    check(&mut g, GL_TEXTURE_3D, 9, rgba, (0, 0, 0), rgba, ub, GL_INVALID_VALUE);
    check(&mut g, GL_TEXTURE_2D_ARRAY, 12, rgba, (0, 0, 0), rgba, ub, GL_NO_ERROR);
    check(&mut g, GL_TEXTURE_2D_ARRAY, 13, rgba, (0, 0, 0), rgba, ub, GL_INVALID_VALUE);
    // Sizes: non-negative and within the level's largest; an array's
    // layers within GL_MAX_ARRAY_TEXTURE_LAYERS at every level.
    for size in [(-1, 0, 0), (0, -1, 0), (0, 0, -1), (257, 0, 0), (0, 257, 0), (0, 0, 257)] {
        check(&mut g, GL_TEXTURE_3D, 0, rgba, size, rgba, ub, GL_INVALID_VALUE);
    }
    check(&mut g, GL_TEXTURE_3D, 1, rgba, (0, 0, 129), rgba, ub, GL_INVALID_VALUE);
    check(&mut g, GL_TEXTURE_2D_ARRAY, 0, rgba, (4096, 0, 256), rgba, ub, GL_NO_ERROR);
    check(&mut g, GL_TEXTURE_2D_ARRAY, 0, rgba, (4097, 0, 0), rgba, ub, GL_INVALID_VALUE);
    check(&mut g, GL_TEXTURE_2D_ARRAY, 4, rgba, (0, 0, 256), rgba, ub, GL_NO_ERROR);
    check(&mut g, GL_TEXTURE_2D_ARRAY, 0, rgba, (0, 0, 257), rgba, ub, GL_INVALID_VALUE);
    unsafe { tex_image_3d(&mut g, GL_TEXTURE_3D, 0, rgba as GLint, 0, 0, 0, 1, rgba, ub, NULL) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE, "border");
    // A combination neither Table 3.2 nor Table 3.3 lists.
    check(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8, (0, 0, 0), GL_RGB, ub, GL_INVALID_OPERATION);
    check(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8, (0, 0, 0), rgba, GL_FLOAT, GL_INVALID_OPERATION);
    check(&mut g, GL_TEXTURE_3D, 0, GL_RGB, (0, 0, 0), rgba, ub, GL_INVALID_OPERATION);
    check(&mut g, GL_TEXTURE_3D, 0, rgba, (0, 0, 0), rgba, GL_UNSIGNED_SHORT_5_6_5, GL_INVALID_OPERATION);
    check(&mut g, GL_TEXTURE_3D, 0, rgba, (0, 0, 0), GL_RGBA_INTEGER, ub, GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

/// The executor name of the texture bound to `target`.
fn exec_of(g: &mut Gl, target: GLenum) -> u32 {
    with_context(g, |c, _| c.gl.bound_texture(target).exec()).unwrap().expect("an executor texture")
}

/// Client bytes whose byte `i` is `i`, and the tight bytes of a
/// `width`x`height`x`depth` region of `bpp`-byte pixels in them, laid out
/// with `stride` bytes per row and `image` bytes per image from `start`.
fn layered(len: usize, start: usize, (stride, image): (usize, usize), (w, h, d): (usize, usize, usize), bpp: usize)
    -> (Vec<u8>, Vec<u8>) {
    let client: Vec<u8> = (0..len).map(|i| i as u8).collect();
    let mut tight = Vec::new();
    for z in 0..d {
        for r in 0..h {
            let at = start + z * image + r * stride;
            tight.extend_from_slice(&client[at..at + w * bpp]);
        }
    }
    (client, tight)
}

#[test]
fn volume_images_upload_under_the_unpack_state() {
    // ES 3.0.6 §3.7.1: rows of GL_UNPACK_ROW_LENGTH pixels, images of
    // GL_UNPACK_IMAGE_HEIGHT rows, and the skips; the stream carries the
    // region's tight rows, image after image.
    for target in [GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY] {
        let (mut g, _) = Gl::current_es3(4, 4);
        state(&mut g, |s| {
            s.pixel_store(GL_UNPACK_ALIGNMENT, 8);
            s.pixel_store(GL_UNPACK_ROW_LENGTH, 3);
            s.pixel_store(GL_UNPACK_IMAGE_HEIGHT, 3);
            s.pixel_store(GL_UNPACK_SKIP_IMAGES, 1);
            s.pixel_store(GL_UNPACK_SKIP_ROWS, 1);
            s.pixel_store(GL_UNPACK_SKIP_PIXELS, 1);
        })
        .unwrap();
        // RGB8: 3-byte pixels, rows of 9 bytes padded to 16.
        let (stride, image) = (16, 48);
        let start = image + stride + 3;
        let (client, tight) = layered(start + image + stride + 6, start, (stride, image), (2, 2, 2), 3);
        flush(&mut g);
        let (before, from) = (g.dev.reads().len(), g.dev.log().len());
        let pixels = client.as_ptr();
        unsafe { tex_image_3d(&mut g, target, 0, GL_RGB8 as GLint, 2, 2, 2, 0, GL_RGB, GL_UNSIGNED_BYTE, pixels) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x}");
        flush(&mut g);
        assert_eq!(g.dev.reads()[before..], [tight], "{target:#x}");
        let exec = exec_of(&mut g, target);
        let sent = sent_since(&mut g, from);
        assert!(matches!(sent[..], [
            Command::TextureCreate { texture, target: t },
            Command::TexImage(TexImage {
                texture: i, target: it, width: 2, height: 2, depth: 2, internalformat: GL_RGB8, ..
            }),
        ] if texture == exec && t == target && i == exec && it == target), "{sent:?}");
        // A sub-image reads the same layout.
        let (client, tight) = layered(start + stride + 3, start, (stride, image), (1, 1, 1), 3);
        let before = g.dev.reads().len();
        unsafe {
            tex_sub_image_3d(&mut g, target, 0, 1, 0, 1, 1, 1, 1, GL_RGB, GL_UNSIGNED_BYTE, client.as_ptr())
        };
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x}");
        flush(&mut g);
        assert_eq!(g.dev.reads()[before..], [tight], "{target:#x}");
        assert!(diags().is_empty());
    }
}

#[test]
fn bgra_volume_images_reach_the_executor_as_rgba() {
    // GL_EXT_texture_format_BGRA8888 adds a row to ES 3.0.6 Table 3.2,
    // which glTexImage3D takes as glTexImage2D does: GL_BGRA_EXT or
    // GL_BGRA8_EXT with GL_BGRA_EXT and GL_UNSIGNED_BYTE. WebGL 2 has no
    // BGRA, so the executor holds RGBA and the driver swaps each pixel.
    for (target, ifmt) in [(GL_TEXTURE_3D, GL_BGRA8_EXT), (GL_TEXTURE_2D_ARRAY, GL_BGRA_EXT)] {
        let (mut g, _) = Gl::current_es3(4, 4);
        let client: Vec<u8> = (0..16).collect();
        let swapped: Vec<u8> = client.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
        flush(&mut g);
        let (before, from) = (g.dev.reads().len(), g.dev.log().len());
        let (bgra, ub) = (GL_BGRA_EXT, GL_UNSIGNED_BYTE);
        unsafe { tex_image_3d(&mut g, target, 0, ifmt as GLint, 2, 1, 2, 0, bgra, ub, client.as_ptr()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x}");
        flush(&mut g);
        assert_eq!(g.dev.reads()[before..], [swapped.clone()], "{target:#x}");
        let sent = sent_since(&mut g, from);
        assert!(sent.iter().any(|c| matches!(c, Command::TexImage(TexImage {
            internalformat: GL_RGBA, format: GL_RGBA, type_: GL_UNSIGNED_BYTE, width: 2, height: 1, depth: 2, ..
        }))), "{sent:?}");
        // A sub-image takes the image's own pair, swapped the same way.
        let (before, from) = (g.dev.reads().len(), g.dev.log().len());
        unsafe { tex_sub_image_3d(&mut g, target, 0, 1, 0, 1, 1, 1, 1, bgra, ub, client.as_ptr()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x}");
        flush(&mut g);
        assert_eq!(g.dev.reads()[before..], [swapped[..4].to_vec()], "{target:#x}");
        let sent = sent_since(&mut g, from);
        assert!(sent.iter().any(|c| matches!(c, Command::TexSubImage(t)
            if (t.x, t.z, t.format, t.type_) == (1, 1, GL_RGBA, GL_UNSIGNED_BYTE))), "{sent:?}");
        // RGBA is no row of a BGRA image's.
        unsafe { tex_sub_image_3d(&mut g, target, 0, 0, 0, 0, 1, 1, 1, GL_RGBA, ub, client.as_ptr()) };
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{target:#x}");
        // The BGRA row has one type, and one format for either internal
        // format.
        image_3d(&mut g, target, 0, ifmt, 1, 1, 1, bgra, GL_FLOAT);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{target:#x}");
        image_3d(&mut g, target, 0, ifmt, 1, 1, 1, GL_RGBA, ub);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{target:#x}");
        image_3d(&mut g, target, 0, GL_RGBA8, 1, 1, 1, bgra, ub);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{target:#x}");
        assert!(diags().is_empty());
    }
}

#[test]
fn tex_sub_image_3d_errors() {
    let (mut g, _) = Gl::current_es3(4, 4);
    image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8, 2, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE);
    image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA, 2, 2, 3, GL_RGBA, GL_UNSIGNED_BYTE);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let texels = [0u8; 64];
    let sub = |g: &mut Gl, target, level, at: (i32, i32, i32), size: (i32, i32, i32), format, type_| unsafe {
        tex_sub_image_3d(g, target, level, at.0, at.1, at.2, size.0, size.1, size.2, format, type_, texels.as_ptr());
        get_error(g)
    };
    let (rgba, ub) = (GL_RGBA, GL_UNSIGNED_BYTE);
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (1, 1, 1), (1, 1, 1), rgba, ub), GL_NO_ERROR);
    assert_eq!(sub(&mut g, GL_TEXTURE_2D_ARRAY, 0, (0, 0, 2), (2, 2, 1), rgba, ub), GL_NO_ERROR);
    assert_eq!(sub(&mut g, GL_TEXTURE_2D, 0, (0, 0, 0), (1, 1, 1), rgba, ub), GL_INVALID_ENUM);
    // BGRA is no row of a sized RGBA8 image's (Table 3.2).
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 0), (1, 1, 1), GL_BGRA_EXT, ub), GL_INVALID_OPERATION);
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 9, (0, 0, 0), (1, 1, 1), rgba, ub), GL_INVALID_VALUE);
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, -1), (1, 1, 1), rgba, ub), GL_INVALID_VALUE);
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 0), (1, 1, -1), rgba, ub), GL_INVALID_VALUE);
    // The region lies within the image.
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 1), (1, 1, 2), rgba, ub), GL_INVALID_VALUE);
    assert_eq!(sub(&mut g, GL_TEXTURE_2D_ARRAY, 0, (1, 0, 0), (2, 1, 1), rgba, ub), GL_INVALID_VALUE);
    // A level must be specified first.
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 1, (0, 0, 0), (0, 0, 0), rgba, ub), GL_INVALID_OPERATION);
    // A sized image takes its Table 3.2 rows; an unsized one only its own.
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 0), (1, 1, 1), GL_RGB, ub), GL_INVALID_OPERATION);
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 0), (1, 1, 1), rgba, GL_FLOAT), GL_INVALID_OPERATION);
    let s4444 = GL_UNSIGNED_SHORT_4_4_4_4;
    assert_eq!(sub(&mut g, GL_TEXTURE_2D_ARRAY, 0, (0, 0, 0), (1, 1, 1), rgba, s4444), GL_INVALID_OPERATION);
    // An empty region is no error and sends nothing.
    flush(&mut g);
    let from = g.dev.log().len();
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (2, 2, 2), (0, 0, 0), rgba, ub), GL_NO_ERROR);
    assert!(sent_since(&mut g, from).is_empty());
    // GLES 2.0 has none of it.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(sub(&mut g, GL_TEXTURE_3D, 0, (0, 0, 0), (0, 0, 0), rgba, ub), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn large_volume_uploads_go_in_slabs() {
    // A 256x256x40 RGBA8 array is 10 MiB: it reaches the executor as an
    // image without data, then 4 MiB slabs of whole layers, each its own
    // submission.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (w, h, d) = (256usize, 256usize, 40usize);
    let layer = w * h * 4;
    let client: Vec<u8> = (0..layer * d).map(|i| (i / layer) as u8).collect();
    flush(&mut g);
    let (before, from) = (g.dev.reads().len(), g.dev.log().len());
    unsafe {
        tex_image_3d(
            &mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA8 as GLint, w as i32, h as i32, d as i32, 0, GL_RGBA,
            GL_UNSIGNED_BYTE, client.as_ptr(),
        )
    };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let slabs: Vec<(i32, i32)> = sent_since(&mut g, from)
        .iter()
        .filter_map(|c| match c {
            Command::TexSubImage(t) => Some((t.z, t.depth)),
            _ => None,
        })
        .collect();
    assert_eq!(slabs, [(0, 16), (16, 16), (32, 8)]);
    let reads = &g.dev.reads()[before..];
    assert_eq!(reads.len(), 3, "one staging copy per slab");
    assert_eq!(reads.iter().map(Vec::len).sum::<usize>(), layer * d);
    assert_eq!(reads[2][0], 32, "the last slab starts at layer 32");
    let submits = g.dev.log()[from..].iter().filter(|c| matches!(c, crate::kgpu::Call::Submit { .. })).count();
    assert!(submits >= 3, "{submits} submissions");
    assert!(diags().is_empty());
}

#[test]
fn copy_tex_sub_image_3d_copies_into_a_layer() {
    let (mut g, _) = Gl::current_es3(4, 4);
    image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA, 4, 4, 3, GL_RGBA, GL_UNSIGNED_BYTE);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let from = g.dev.log().len();
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 1, 0, 2, 0, 2, 3, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let exec = exec_of(&mut g, GL_TEXTURE_2D_ARRAY);
    let copies: Vec<Command> =
        sent_since(&mut g, from).into_iter().filter(|c| matches!(c, Command::TexCopySub(_))).collect();
    // Clipped to the 4x4 surface: 2 rows from y 2.
    assert!(matches!(copies[..], [Command::TexCopySub(kgpu_stream::TexCopySub {
        texture, target: GL_TEXTURE_2D_ARRAY, level: 0, xoffset: 1, yoffset: 0, zoffset: 2, x: 0, width: 3, height: 2,
        format: GL_RGBA, type_: GL_UNSIGNED_BYTE, ..
    })] if texture == exec), "{copies:?}");
    let copy = |g: &mut Gl, target, level, z| {
        copy_tex_sub_image_3d(g, target, level, 0, 0, z, 0, 0, 1, 1);
        get_error(g)
    };
    assert_eq!(copy(&mut g, GL_TEXTURE_2D, 0, 0), GL_INVALID_ENUM);
    assert_eq!(copy(&mut g, GL_TEXTURE_2D_ARRAY, 0, 3), GL_INVALID_VALUE);
    assert_eq!(copy(&mut g, GL_TEXTURE_2D_ARRAY, 0, -1), GL_INVALID_VALUE);
    // The region must fit the image; only the read rectangle is clipped.
    copy_tex_sub_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, 0, 0, 0, 0, 0, 1, 5);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(copy(&mut g, GL_TEXTURE_2D_ARRAY, 1, 0), GL_INVALID_OPERATION);
    assert_eq!(copy(&mut g, GL_TEXTURE_3D, 0, 0), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn unsized_volume_images_of_extension_pairs_end_the_process() {
    let (g, _) = Gl::current_es3(4, 4);
    ends_the_process(g, "glTexImage3D: an unsized 3D or array image of an extension's format or type", |g| {
        image_3d(g, GL_TEXTURE_3D, 0, GL_RGBA, 1, 1, 1, GL_RGBA, GL_HALF_FLOAT_OES)
    });
}

#[test]
fn mipmaps_of_es3_levels_and_volume_textures() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // A volume texture's base image is empty or absent: nothing to
    // generate from, as for an empty 2D one.
    for target in [GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY] {
        generate_mipmap_target(&mut g, target);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
        image_3d(&mut g, target, 0, GL_RGBA, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE);
        generate_mipmap_target(&mut g, target);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    }
    assert!(diags().is_empty());
}

#[test]
fn an_external_textures_es3_parameters_end_the_process() {
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_EXTERNAL_OES, 1)).unwrap();
    // It answers the initial values.
    assert_eq!(param_i(&mut g, GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_BASE_LEVEL), Some(0));
    let report = "glTexParameter: OpenGL ES 3.0 parameters of an external texture";
    drop(ends_the_process(g, report, |g| tex_parameter_i(g, GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_BASE_LEVEL, 0)));
}

#[test]
fn es2_contexts_have_no_es3_texture_state() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    for (pname, _) in ES3_PARAMS {
        tex_parameter_i(&mut g, GL_TEXTURE_2D, pname, 0);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
        assert_eq!(param_i(&mut g, GL_TEXTURE_2D, pname), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    assert_eq!(param_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_IMMUTABLE_FORMAT), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    for target in [GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY] {
        state(&mut g, |s| s.bind_texture(target, 1)).unwrap();
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        tex_parameter_i(&mut g, target, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_MIN_FILTER), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        generate_mipmap_target(&mut g, target);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        image_3d(&mut g, target, 0, GL_RGBA, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    }
    assert_eq!(is_texture(&mut g, 1), GL_FALSE);
    for pname in [GL_TEXTURE_BINDING_3D, GL_TEXTURE_BINDING_2D_ARRAY] {
        assert!(get(&mut g, pname).is_none());
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    }
    assert!(diags().is_empty());
}

/// Links and uses a program sampling `sampler2D s` on unit 0, with a
/// triangle's array at location 0.
fn sampling_program(g: &mut Gl) {
    let vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";
    let fs = "precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5)); }";
    let p = link(g, vs, fs);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(GL_TRUE as GLint));
    use_program(g, p);
    array_buffer(g, &floats(&[0.0; 12]));
    state(g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    assert_eq!(get_error(g), GL_NO_ERROR);
}

pub(super) fn link(g: &mut Gl, vs: &str, fs: &str) -> GLuint {
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(g, GL_VERTEX_SHADER, vs), shader(g, GL_FRAGMENT_SHADER, fs));
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    unsafe { bind_attrib_location(g, p, 0, c"a_pos".as_ptr()) };
    link_program(g, p);
    p
}

pub(super) fn draws(g: &mut Gl) -> bool {
    let from = g.dev.log().len();
    draw_arrays(g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(g), GL_NO_ERROR);
    sent_since(g, from).iter().any(|c| matches!(c, Command::Draw { .. }))
}

/// The fragment swizzle uniform uploads in `commands`: each one's eight
/// words (`kandelo_glsl::pack_swizzles`).
fn swizzle_uploads(commands: &[Command]) -> Vec<[u32; 8]> {
    let location = kgpu_stream::prog::MAX_UNIFORM_LOCATIONS - 5;
    commands
        .iter()
        .filter_map(|c| match c {
            Command::UniformData(u) if u.location == location => {
                assert_eq!((u.count, u.type_, u.src), (2, uni::UNSIGNED_INT_VEC4, uni::INLINE));
                Some(u.data[..8].try_into().unwrap())
            }
            _ => None,
        })
        .collect()
}

/// What a draw sends for the fragment swizzle uniform.
fn draw_swizzles(g: &mut Gl) -> Vec<[u32; 8]> {
    let from = g.dev.log().len();
    draw_arrays(g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(g), GL_NO_ERROR);
    let sent = sent_since(g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::Draw { .. })));
    swizzle_uploads(&sent)
}

/// The swizzle uniform's words with `code` for the one sampler element.
fn one_code(code: u32) -> [u32; 8] {
    kandelo_glsl::pack_swizzles([code])
}

#[test]
fn draws_send_the_swizzle_of_each_sampled_texture() {
    // WebGL 2 has no swizzle: the emitted fragment shader applies the
    // codes of its swizzle uniform, which each draw keeps up to date from
    // the texture its sampler reads (ES 3.0.6 §3.9.2.1).
    let identity = kandelo_glsl::SWIZZLE_IDENTITY;
    let code = |s: [u8; 4]| kandelo_glsl::swizzle_code(s);
    assert_eq!(identity, code([0, 1, 2, 3]));
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program(&mut g);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 5)).unwrap();
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    // The first draw uploads the identity: WebGL starts the uniform at 0,
    // which would select red four times.
    assert_eq!(draw_swizzles(&mut g), [one_code(identity)]);
    assert_eq!(draw_swizzles(&mut g), Vec::<[u32; 8]>::new(), "unchanged: nothing sent");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_R, GL_GREEN as GLint);
    tex_parameter_f(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_A, GL_ONE as f32);
    assert_eq!(draw_swizzles(&mut g), [one_code(code([1, 1, 2, 5]))]);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_G, GL_ZERO as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_B, GL_ALPHA as GLint);
    assert_eq!(draw_swizzles(&mut g), [one_code(code([1, 4, 3, 5]))]);
    // An incomplete texture returns (0, 0, 0, 1) unswizzled (§2.12.9.4,
    // §3.9.2.1): mipmapped filtering of a texture with one level.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_NEAREST as GLint);
    assert_eq!(draw_swizzles(&mut g), [one_code(identity)]);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    assert_eq!(draw_swizzles(&mut g), [one_code(code([1, 4, 3, 5]))]);
    // The unit's other texture: the default one, with the identity.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 0)).unwrap();
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    assert_eq!(draw_swizzles(&mut g), [one_code(identity)]);
    // A depth texture's swizzle applies the same way, once it is
    // complete: a depth image that does not compare filters only with
    // NEAREST (§3.8.13).
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 9)).unwrap();
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH_COMPONENT16, 2, 2, tex::DEPTH_COMPONENT, GL_UNSIGNED_SHORT);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_B, GL_RED as GLint);
    assert_eq!(draw_swizzles(&mut g), Vec::<[u32; 8]>::new(), "incomplete: still the identity");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST as GLint);
    assert_eq!(draw_swizzles(&mut g), [one_code(code([0, 1, 0, 3]))]);
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn swizzle_codes_follow_each_sampler_element_and_unit() {
    // Two sampler elements, read through a function parameter: each code
    // is its own unit's texture's, in the uniform's leaf order.
    let (mut g, _) = Gl::current_es3(4, 4);
    let p = sampling_program_300(
        &mut g,
        "uniform sampler2D s[2];\nvec4 at(sampler2D t) { return texture(t, vec2(0.5)); }",
        "at(s[0]) + at(s[1])",
    );
    let location = unsafe { get_uniform_location(&mut g, p, c"s[1]".as_ptr()) };
    uniform::uniform_i(&mut g, location, 1, [3, 0, 0, 0]);
    for (unit, name, r) in [(0, 5, GL_BLUE), (3, 6, GL_ALPHA)] {
        state(&mut g, |s| {
            s.active_texture(GL_TEXTURE0 + unit);
            s.bind_texture(GL_TEXTURE_2D, name);
        })
        .unwrap();
        image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE);
        tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
        tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_R, r as GLint);
    }
    let code = |s: [u8; 4]| kandelo_glsl::swizzle_code(s);
    assert_eq!(draw_swizzles(&mut g), [kandelo_glsl::pack_swizzles([code([2, 1, 2, 3]), code([3, 1, 2, 3])])]);
    // Both elements on one unit read one texture.
    uniform::uniform_i(&mut g, location, 1, [0, 0, 0, 0]);
    assert_eq!(draw_swizzles(&mut g), [kandelo_glsl::pack_swizzles([code([2, 1, 2, 3]); 2])]);
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn es2_programs_have_no_swizzle_uniform() {
    // An ES 2.0 context has no swizzle: its programs declare no swizzle
    // uniform, and draws upload none.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    sampling_program(&mut g);
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    assert_eq!(draw_swizzles(&mut g), Vec::<[u32; 8]>::new());
    let program = with_context(&mut g, |c, _| c.gl.executable().unwrap().swizzle_locations().clone()).unwrap();
    assert_eq!(program, [Vec::<i32>::new(), Vec::new()]);
}

#[test]
fn draws_sample_parameters_with_no_effect_on_them() {
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program(&mut g);
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE);
    // WRAP_R wraps no coordinate of a 2D texture, a color image ignores
    // depth comparison, and the function matters only while comparing.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_WRAP_R, GL_CLAMP_TO_EDGE as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_FUNC, GL_ALWAYS as GLint);
    // A texture no sampler reads may have any parameters. (Unit 1's 2D
    // binding needs a name: the default texture is every unit's.)
    state(&mut g, |s| {
        s.active_texture(GL_TEXTURE0 + 1);
        s.bind_texture(GL_TEXTURE_2D, 7);
    })
    .unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_R, GL_ZERO as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_BASE_LEVEL, 3);
    state(&mut g, |s| s.active_texture(GL_TEXTURE0)).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_SWIZZLE_R, GL_ZERO as GLint);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(draws(&mut g));
    assert!(diags().is_empty());
}

/// Links and uses a GLSL ES 3.00 program whose fragment shader declares
/// `decls` and writes `vec4(expr)`, with a triangle's array at location 0.
pub(super) fn sampling_program_300(g: &mut Gl, decls: &str, expr: &str) -> GLuint {
    let vs = "#version 300 es\nin vec4 a_pos;\nvoid main() { gl_Position = a_pos; }\n";
    let fs = std::format!(
        "#version 300 es\nprecision mediump float;\n{decls}\nout vec4 color;\nvoid main() {{ color = vec4({expr}); }}\n"
    );
    let p = link(g, vs, &fs);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(GL_TRUE as GLint), "{fs}");
    use_program(g, p);
    array_buffer(g, &floats(&[0.0; 12]));
    state(g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    assert_eq!(get_error(g), GL_NO_ERROR);
    p
}

/// Sets sampler `name` of program `p` to texture unit `unit`.
pub(super) fn sampler_unit(g: &mut Gl, p: GLuint, name: &str, unit: GLint) {
    let name = CString::new(name).unwrap();
    let location = unsafe { get_uniform_location(g, p, name.as_ptr()) };
    assert!(location >= 0, "{name:?}");
    uniform_i(g, location, 1, [unit, 0, 0, 0]);
    assert_eq!(get_error(g), GL_NO_ERROR);
}

/// Binds texture `name` to `unit`'s 2D target, gives it a 2 by 2 level 0
/// of `ifmt`, and sets its filters.
pub(super) fn unit_image(
    g: &mut Gl,
    unit: u32,
    name: GLuint,
    (ifmt, format, type_): (GLenum, GLenum, GLenum),
    filter: GLenum,
) {
    state(g, |s| {
        s.active_texture(GL_TEXTURE0 + unit);
        s.bind_texture(GL_TEXTURE_2D, name);
    })
    .unwrap();
    image_2d(g, GL_TEXTURE_2D, ifmt, 2, 2, format, type_);
    tex_parameter_i(g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, filter as GLint);
    tex_parameter_i(g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, filter as GLint);
    state(g, |s| s.active_texture(GL_TEXTURE0)).unwrap();
    assert_eq!(get_error(g), GL_NO_ERROR);
}

pub(super) const RGBA8: (GLenum, GLenum, GLenum) = (GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE);
pub(super) const RGBA8I: (GLenum, GLenum, GLenum) = (GL_RGBA8I, GL_RGBA_INTEGER, GL_BYTE);
pub(super) const RGBA8UI: (GLenum, GLenum, GLenum) = (GL_RGBA8UI, GL_RGBA_INTEGER, GL_UNSIGNED_BYTE);
pub(super) const DEPTH16: (GLenum, GLenum, GLenum) = (GL_DEPTH_COMPONENT16, tex::DEPTH_COMPONENT, GL_UNSIGNED_SHORT);

#[test]
fn draws_sample_volume_textures() {
    // A complete 3D or array texture is bound at a draw on its own target;
    // an incomplete one samples black of the sampler's kind.
    for (sampler, target, kind) in [
        ("sampler3D", GL_TEXTURE_3D, uni::SampleKind::Float),
        ("sampler2DArray", GL_TEXTURE_2D_ARRAY, uni::SampleKind::Float),
        ("isampler3D", GL_TEXTURE_3D, uni::SampleKind::Int),
        ("usampler2DArray", GL_TEXTURE_2D_ARRAY, uni::SampleKind::Uint),
    ] {
        let (mut g, _) = Gl::current_es3(4, 4);
        sampling_program_300(&mut g, &std::format!("uniform lowp {sampler} s;"), "texture(s, vec3(0.5))");
        let binds = |g: &mut Gl| -> Vec<Command> {
            let from = g.dev.log().len();
            assert!(draws(g));
            sent_since(g, from)
                .into_iter()
                .filter(|c| matches!(c, Command::TextureBind { .. } | Command::TextureBindBlack { .. }))
                .collect()
        };
        let black = match kind {
            uni::SampleKind::Float => Command::TextureBind { unit: 0, target, texture: 0 },
            _ => Command::TextureBindBlack { unit: 0, target, kind: kind as u32 },
        };
        assert_eq!(binds(&mut g), [black], "{sampler}");
        let (ifmt, format, type_) = match kind {
            uni::SampleKind::Int => RGBA8I,
            uni::SampleKind::Uint => RGBA8UI,
            _ => RGBA8,
        };
        image_3d(&mut g, target, 0, ifmt, 2, 2, 2, format, type_);
        tex_parameter_i(&mut g, target, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
        tex_parameter_i(&mut g, target, GL_TEXTURE_MAG_FILTER, GL_NEAREST as GLint);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        let texture = exec_of(&mut g, target);
        assert_eq!(binds(&mut g), [Command::TextureBind { unit: 0, target, texture }], "{sampler}");
        assert!(diags().is_empty(), "{sampler}");
    }
}

#[test]
fn wrap_r_reaches_the_executor() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // Before the texture has an executor texture, the model holds it.
    tex_parameter_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_WRAP_R, GL_CLAMP_TO_EDGE as GLint);
    flush(&mut g);
    let from = g.dev.log().len();
    image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8, 1, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE);
    let exec = exec_of(&mut g, GL_TEXTURE_3D);
    let wrap = |value| Command::TextureParam { texture: exec, pname: tex::TEXTURE_WRAP_R, value };
    assert!(sent_since(&mut g, from).contains(&wrap(GL_CLAMP_TO_EDGE)));
    let from = g.dev.log().len();
    tex_parameter_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_WRAP_R, GL_MIRRORED_REPEAT as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_3D, GL_TEXTURE_WRAP_R, GL_MIRRORED_REPEAT as GLint);
    assert_eq!(sent_since(&mut g, from), [wrap(GL_MIRRORED_REPEAT)], "only changes are sent");
    assert!(diags().is_empty());
}

#[test]
fn volume_mipmaps_and_completeness() {
    // ES 3.0.6 §3.8.11: a 3D texture's depth halves with its other sizes;
    // a 2D array keeps its layers. §3.8.13 judges the levels so.
    let (mut g, _) = Gl::current_es3(4, 4);
    image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8, 4, 2, 8, GL_RGBA, GL_UNSIGNED_BYTE);
    image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA8, 4, 4, 3, GL_RGBA, GL_UNSIGNED_BYTE);
    let sizes = |g: &mut Gl, target| {
        with_context(g, |c, _| {
            let t = c.gl.bound_texture(target);
            let sizes: Vec<_> = (0..5).map_while(|i| t.level(0, i).map(|l| (l.width, l.height, l.depth))).collect();
            (sizes, t.sampling_complete())
        })
        .unwrap()
    };
    // The initial minification filter uses mipmaps: incomplete yet.
    assert_eq!(sizes(&mut g, GL_TEXTURE_3D), (std::vec![(4, 2, 8)], false));
    flush(&mut g);
    let from = g.dev.log().len();
    generate_mipmap_target(&mut g, GL_TEXTURE_3D);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D_ARRAY);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let gens = sent_since(&mut g, from).iter().filter(|c| matches!(c, Command::GenerateMipmap { .. })).count();
    assert_eq!(gens, 2);
    let want_3d = std::vec![(4, 2, 8), (2, 1, 4), (1, 1, 2), (1, 1, 1)];
    assert_eq!(sizes(&mut g, GL_TEXTURE_3D), (want_3d, true));
    assert_eq!(sizes(&mut g, GL_TEXTURE_2D_ARRAY), (std::vec![(4, 4, 3), (2, 2, 3), (1, 1, 3)], true));
    // A level of another depth breaks a 3D texture's completeness.
    image_3d(&mut g, GL_TEXTURE_3D, 1, GL_RGBA8, 2, 1, 3, GL_RGBA, GL_UNSIGNED_BYTE);
    assert!(!sizes(&mut g, GL_TEXTURE_3D).1);
    // A depth array is not color-renderable: no mipmaps.
    image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_DEPTH_COMPONENT16, 2, 2, 2, tex::DEPTH_COMPONENT, GL_UNSIGNED_SHORT);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D_ARRAY);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn incomplete_textures_sample_black_of_the_samplers_kind() {
    // ES 3.0.6 §3.8.13: an incomplete texture samples (0, 0, 0, 1) as the
    // sampler's type returns it, and a shadow sampler reads 0. Float
    // black stays GLES 2.0's TextureBind of texture 0.
    let (mut g, _) = Gl::current_es3(4, 4);
    let decls = "uniform lowp sampler2D f;\nuniform lowp isampler2D i;\nuniform lowp usampler2D u;\n\
                 uniform lowp sampler2DShadow s;\nuniform lowp samplerCubeShadow c;";
    let expr = "texture(f, vec2(0.5)) + vec4(texture(i, vec2(0.5))) + vec4(texture(u, vec2(0.5))) \
                + texture(s, vec3(0.5)) + texture(c, vec4(0.5))";
    let p = sampling_program_300(&mut g, decls, expr);
    for (name, unit) in [("f", 0), ("i", 1), ("u", 2), ("s", 3), ("c", 4)] {
        sampler_unit(&mut g, p, name, unit);
    }
    let binds = |g: &mut Gl| -> Vec<Command> {
        let from = g.dev.log().len();
        assert!(draws(g));
        let mut binds: Vec<Command> = sent_since(g, from)
            .into_iter()
            .filter(|c| matches!(c, Command::TextureBind { .. } | Command::TextureBindBlack { .. }))
            .collect();
        binds.sort_by_key(|c| std::format!("{c:?}"));
        binds
    };
    let black = |unit, target, kind: uni::SampleKind| Command::TextureBindBlack { unit, target, kind: kind as u32 };
    let mut want = std::vec![
        Command::TextureBind { unit: 0, target: GL_TEXTURE_2D, texture: 0 },
        black(1, GL_TEXTURE_2D, uni::SampleKind::Int),
        black(2, GL_TEXTURE_2D, uni::SampleKind::Uint),
        black(3, GL_TEXTURE_2D, uni::SampleKind::Shadow),
        black(4, GL_TEXTURE_CUBE_MAP, uni::SampleKind::Shadow),
    ];
    want.sort_by_key(|c| std::format!("{c:?}"));
    assert_eq!(binds(&mut g), want);
    // What the executor holds is not sent again.
    assert_eq!(binds(&mut g), []);

    // A complete integer texture is sampled; integer formats do not
    // filter, so a linear filter makes it incomplete and black again.
    unit_image(&mut g, 1, 5, RGBA8I, GL_NEAREST);
    let exec = state(&mut g, |s| s.unit_texture(1, GL_TEXTURE_2D).1.exec()).unwrap().unwrap();
    assert_eq!(binds(&mut g), [Command::TextureBind { unit: 1, target: GL_TEXTURE_2D, texture: exec }]);
    state(&mut g, |s| s.active_texture(GL_TEXTURE0 + 1)).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR as GLint);
    assert_eq!(binds(&mut g), [black(1, GL_TEXTURE_2D, uni::SampleKind::Int)]);
    assert!(diags().is_empty());
}

#[test]
fn draws_of_textures_of_another_kind_than_the_sampler_are_skipped() {
    // ES 3.0.6 §3.8.16 and GLSL ES 3.00 §8.8 leave a sampler reading a
    // texture of another kind undefined, and WebGL 2 refuses the draw:
    // it is skipped, with no GL error and one diagnostic per context. A
    // depth texture that does not compare reads as floats.
    let cases = [
        ("sampler2D", "vec2(0.5)", RGBA8, true),
        ("sampler2D", "vec2(0.5)", DEPTH16, true),
        ("sampler2D", "vec2(0.5)", RGBA8I, false),
        ("sampler2D", "vec2(0.5)", RGBA8UI, false),
        ("isampler2D", "vec2(0.5)", RGBA8I, true),
        ("isampler2D", "vec2(0.5)", RGBA8UI, false),
        ("isampler2D", "vec2(0.5)", RGBA8, false),
        ("usampler2D", "vec2(0.5)", RGBA8UI, true),
        ("usampler2D", "vec2(0.5)", RGBA8I, false),
        ("sampler2DShadow", "vec3(0.5)", DEPTH16, false),
        ("sampler2DShadow", "vec3(0.5)", RGBA8, false),
    ];
    for (sampler, coord, format, matches) in cases {
        let (mut g, _) = Gl::current_es3(4, 4);
        sampling_program_300(&mut g, &std::format!("uniform lowp {sampler} s;"), &std::format!("texture(s, {coord})"));
        unit_image(&mut g, 0, 3, format, GL_NEAREST);
        for _ in 0..2 {
            assert_eq!(draws(&mut g), matches, "{sampler} of {format:x?}");
        }
        let reports: Vec<String> = diags();
        if matches {
            assert!(reports.is_empty(), "{reports:?}");
        } else {
            assert_eq!(
                reports,
                [std::format!(
                    "kandelo-gl: glDrawArrays: sampler s (unit 0) reads texture 3 of another kind (float, int, uint \
                     or depth comparison) than it returns; the draw is skipped (OpenGL ES 3.0 leaves it \
                     undefined, WebGL 2 refuses it)\n"
                )],
                "{sampler} of {format:x?}"
            );
        }
    }

    // An incomplete texture of another kind is no mismatch: the sampler
    // reads black of its own kind.
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program_300(&mut g, "uniform lowp sampler2D s;", "texture(s, vec2(0.5))");
    unit_image(&mut g, 0, 3, RGBA8I, GL_LINEAR);
    assert!(draws(&mut g));
    assert!(diags().is_empty());
}

#[test]
fn es3_formats_that_do_not_filter_need_nearest_filters() {
    // ES 3.0.6 §3.8.13: an integer or 32-bit float format (not
    // texture-filterable, Table 3.13), or a depth format that does not
    // compare, is complete only with NEAREST magnification and NEAREST
    // or NEAREST_MIPMAP_NEAREST minification.
    let complete = |g: &mut Gl| state(g, |s| s.unit_texture(0, GL_TEXTURE_2D).1.sampling_complete()).unwrap();
    for (format, filters) in [
        (RGBA8, true),
        ((GL_RGBA16F, GL_RGBA, GL_HALF_FLOAT), true),
        ((GL_RGBA32F, GL_RGBA, GL_FLOAT), false),
        (RGBA8I, false),
        (RGBA8UI, false),
        (DEPTH16, false),
    ] {
        let (mut g, _) = Gl::current_es3(4, 4);
        unit_image(&mut g, 0, 3, format, GL_NEAREST);
        assert!(complete(&mut g), "{format:x?}");
        tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR as GLint);
        assert_eq!(complete(&mut g), filters, "{format:x?} magnified linearly");
        tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST as GLint);
        tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
        assert_eq!(complete(&mut g), filters, "{format:x?} minified linearly");
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
    // A depth texture that compares filters the comparisons.
    let (mut g, _) = Gl::current_es3(4, 4);
    unit_image(&mut g, 0, 3, DEPTH16, GL_LINEAR);
    assert!(!complete(&mut g));
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
    assert!(complete(&mut g));
    let kind = state(&mut g, |s| {
        let t = s.unit_texture(0, GL_TEXTURE_2D).1;
        t.sample_kind(&t.own_sampling())
    });
    assert_eq!(kind, Some(uni::SampleKind::Shadow));
}

#[test]
fn samplers_of_different_types_may_not_share_a_unit() {
    // ES 3.0.6 §2.12.7: samplers of different types on one unit make a
    // draw GL_INVALID_OPERATION, by type and not only by target, and
    // glValidateProgram says so.
    let (mut g, _) = Gl::current_es3(4, 4);
    let p = sampling_program_300(
        &mut g,
        "uniform lowp sampler2D f;\nuniform lowp isampler2D i;",
        "texture(f, vec2(0.5)) + vec4(texture(i, vec2(0.5)))",
    );
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(!sent_since(&mut g, from).iter().any(|c| matches!(c, Command::Draw { .. })));
    validate_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_VALIDATE_STATUS), Some(GL_FALSE as GLint));
    sampler_unit(&mut g, p, "i", 1);
    assert!(draws(&mut g));
    validate_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_VALIDATE_STATUS), Some(GL_TRUE as GLint));
}

#[test]
fn es3_parameters_reach_the_executor() {
    // Every ES 3.0 parameter but the swizzle goes as a TextureParam,
    // levels of detail as their floats' bits, and only when it changes.
    let (mut g, _) = Gl::current_es3(4, 4);
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA8, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let param = |pname, value| Command::TextureParam { texture: exec, pname, value };
    flush(&mut g);
    let from = g.dev.log().len();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 1);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 2);
    tex_parameter_f(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_LOD, 0.5);
    tex_parameter_f(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LOD, 1.5);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_FUNC, GL_GREATER as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_FUNC, GL_GREATER as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_R, GL_ZERO as GLint);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(
        sent_since(&mut g, from),
        [
            param(tex::TEXTURE_BASE_LEVEL, 1),
            param(tex::TEXTURE_MAX_LEVEL, 2),
            param(tex::TEXTURE_MIN_LOD, 0.5f32.to_bits()),
            param(tex::TEXTURE_MAX_LOD, 1.5f32.to_bits()),
            param(tex::TEXTURE_COMPARE_MODE, tex::COMPARE_REF_TO_TEXTURE),
            param(tex::TEXTURE_COMPARE_FUNC, GL_GREATER),
        ]
    );
    // A texture without an executor texture sends them when it gets one.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 9)).unwrap();
    tex_parameter_f(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_LOD, -2.0);
    flush(&mut g);
    let from = g.dev.log().len();
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA8, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let lod = Command::TextureParam { texture: exec, pname: tex::TEXTURE_MIN_LOD, value: (-2.0f32).to_bits() };
    assert!(sent_since(&mut g, from).contains(&lod));
    assert!(diags().is_empty());
}

/// Whether the texture bound to unit 0's `target` samples its texels.
fn complete(g: &mut Gl, target: GLenum) -> bool {
    with_context(g, |c, _| c.gl.bound_texture(target).sampling_complete()).unwrap()
}

#[test]
fn completeness_takes_the_level_range() {
    // ES 3.0.6 §3.8.13 and §3.8.10.4: only levels level_base through q
    // count, q being at most level_max.
    let (mut g, _) = Gl::current_es3(4, 4);
    let level = |g: &mut Gl, level, size| unsafe {
        tex_image_2d(g, GL_TEXTURE_2D, level, GL_RGBA8 as GLint, size, size, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL)
    };
    level(&mut g, 0, 8);
    level(&mut g, 1, 4);
    // Levels 2 and 3 are missing: incomplete with mipmaps.
    assert!(!complete(&mut g, GL_TEXTURE_2D));
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 1);
    assert!(complete(&mut g, GL_TEXTURE_2D), "level_max ends the chain at level 1");
    // A base level without an image is incomplete; one with one starts
    // the chain there, whatever the levels below it are.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 1000);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 2);
    assert!(!complete(&mut g, GL_TEXTURE_2D));
    level(&mut g, 2, 2);
    level(&mut g, 3, 1);
    level(&mut g, 0, 3);
    assert!(complete(&mut g, GL_TEXTURE_2D), "levels 2 and 3 alone");
    // level_base above level_max is incomplete with mipmaps, and samples
    // level_base without them.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 1);
    assert!(!complete(&mut g, GL_TEXTURE_2D));
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    assert!(complete(&mut g, GL_TEXTURE_2D));
    // A base level past every level there can be is no image.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 500);
    assert!(!complete(&mut g, GL_TEXTURE_2D));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);

    // The level_base image decides the sampler's kind: an integer level 1
    // under a color level 0 reads as integers.
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program_300(&mut g, "uniform lowp isampler2D s;", "vec4(texture(s, vec2(0.5)))");
    unit_image(&mut g, 0, 3, RGBA8, GL_NEAREST);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8I as GLint, 1, 1, 0, GL_RGBA_INTEGER, GL_BYTE, NULL) };
    assert!(!draws(&mut g), "level 0 is float");
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 1);
    let from = g.dev.log().len();
    assert!(draws(&mut g), "level 1 is int");
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let binds = sent_since(&mut g, from);
    assert!(binds.contains(&Command::TextureBind { unit: 0, target: GL_TEXTURE_2D, texture: exec }), "{binds:?}");
    // With level_base past its images it is incomplete: black ints.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 2);
    let from = g.dev.log().len();
    assert!(draws(&mut g));
    let black = Command::TextureBindBlack { unit: 0, target: GL_TEXTURE_2D, kind: uni::SampleKind::Int as u32 };
    assert!(sent_since(&mut g, from).contains(&black));
    diags();
}

#[test]
fn mipmaps_generate_the_level_range() {
    // ES 3.0.6 §3.8.10.4: glGenerateMipmap derives levels level_base + 1
    // through q from level_base, and leaves the others.
    let (mut g, _) = Gl::current_es3(4, 4);
    let level = |g: &mut Gl, level, size| unsafe {
        tex_image_2d(g, GL_TEXTURE_2D, level, GL_RGBA8 as GLint, size, size, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL)
    };
    let sizes = |g: &mut Gl| {
        with_context(g, |c, _| {
            let t = c.gl.bound_texture(GL_TEXTURE_2D);
            (0..6).map(|l| t.level(0, l).map(|l| l.width)).collect::<Vec<_>>()
        })
        .unwrap()
    };
    let gens = |g: &mut Gl| {
        let from = g.dev.log().len();
        generate_mipmap_target(g, GL_TEXTURE_2D);
        assert_eq!(get_error(g), GL_NO_ERROR);
        sent_since(g, from).iter().filter(|c| matches!(c, Command::GenerateMipmap { .. })).count()
    };
    level(&mut g, 0, 3);
    level(&mut g, 1, 16);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 1);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 3);
    assert_eq!(gens(&mut g), 1);
    assert_eq!(sizes(&mut g), [Some(3), Some(16), Some(8), Some(4), None, None]);
    assert!(complete(&mut g, GL_TEXTURE_2D));
    // level_base at or past level_max: nothing to generate, no error.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 1);
    assert_eq!(gens(&mut g), 0);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 0);
    assert_eq!(gens(&mut g), 0);
    assert_eq!(sizes(&mut g), [Some(3), Some(16), Some(8), Some(4), None, None]);
    // A base level without an image has nothing to generate from.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 1000);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 5);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn tex_storage_makes_immutable_levels() {
    // ES 3.0.6 §3.8.4: every level at once, then no glTexImage* of it.
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 3)).unwrap();
    flush(&mut g);
    let from = g.dev.log().len();
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 3, GL_RGBA8, 8, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let storage = TexStorage {
        texture: exec,
        target: GL_TEXTURE_2D,
        levels: 3,
        internalformat: GL_RGBA8,
        width: 8,
        height: 4,
        depth: 1,
    };
    assert_eq!(
        sent_since(&mut g, from),
        [Command::TextureCreate { texture: exec, target: GL_TEXTURE_2D }, Command::TexStorage(storage)]
    );
    assert_eq!(param_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_IMMUTABLE_FORMAT), Some(GL_TRUE as i32));
    assert_eq!(param_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_IMMUTABLE_LEVELS), Some(3));
    let levels = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).levels(0)).unwrap();
    assert_eq!(levels, [(8, 4), (4, 2), (2, 1)]);
    // Complete with its mipmaps, which need no level range.
    assert!(complete(&mut g, GL_TEXTURE_2D));
    // Its images may be filled but not specified again.
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA8 as GLint, 8, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 1, 1, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, 1, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    let pixel = [0u8; 4];
    unsafe {
        tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 2, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel.as_ptr().cast())
    };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // The base and maximum levels are clamped to its levels: a base past
    // them samples the last, and the maximum is at least the base.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 7);
    assert_eq!(with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).level_range()).unwrap(), (2, 2));
    assert!(complete(&mut g, GL_TEXTURE_2D));
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL, 1);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 0);
    assert_eq!(with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).level_range()).unwrap(), (1, 1));
    // The queries answer what was set.
    assert_eq!(param_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_BASE_LEVEL), Some(1));
    assert_eq!(param_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL), Some(0));
    assert!(diags().is_empty());

    // Cube maps, 3D and array textures, and the depth, stencil and
    // integer formats a pixel pair cannot always name.
    for (call, target, ifmt, (w, h, d), levels, want) in [
        ("2D", GL_TEXTURE_CUBE_MAP, GL_DEPTH24_STENCIL8, (4, 4, 1), 3, std::vec![(4, 4, 1), (2, 2, 1), (1, 1, 1)]),
        ("3D", GL_TEXTURE_3D, GL_RGBA8UI, (4, 2, 8), 4, std::vec![(4, 2, 8), (2, 1, 4), (1, 1, 2), (1, 1, 1)]),
        ("3D", GL_TEXTURE_2D_ARRAY, GL_DEPTH_COMPONENT24, (4, 4, 5), 2, std::vec![(4, 4, 5), (2, 2, 5)]),
        ("2D", GL_TEXTURE_2D, GL_R8UI, (2, 2, 1), 1, std::vec![(2, 2, 1)]),
    ] {
        let (mut g, _) = Gl::current_es3(4, 4);
        state(&mut g, |s| s.bind_texture(target, 3)).unwrap();
        match call {
            "2D" => tex_storage_2d(&mut g, target, levels, ifmt, w, h),
            _ => tex_storage_3d(&mut g, target, levels, ifmt, w, h, d),
        }
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{target:#x} {ifmt:#x}");
        let faces = if target == GL_TEXTURE_CUBE_MAP { 6 } else { 1 };
        let got = with_context(&mut g, |c, _| {
            let t = c.gl.bound_texture(target);
            (0..faces)
                .map(|f| (0..8).map_while(|i| t.level(f, i).map(|l| (l.width, l.height, l.depth))).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        })
        .unwrap();
        assert_eq!(got, std::vec![want; faces], "{target:#x} {ifmt:#x}");
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_IMMUTABLE_LEVELS), Some(levels));
        image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8, 1, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE);
        if target == GL_TEXTURE_3D {
            assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "glTexImage3D of an immutable texture");
        }
        assert!(diags().is_empty());
    }
}

#[test]
fn tex_storage_errors() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let check2 = |g: &mut Gl, target, levels, ifmt, w, h, error| {
        tex_storage_2d(g, target, levels, ifmt, w, h);
        assert_eq!(get_error(g), error, "2D {target:#x} {levels} {ifmt:#x} {w}x{h}");
    };
    let check3 = |g: &mut Gl, target, levels, ifmt, (w, h, d), error| {
        tex_storage_3d(g, target, levels, ifmt, w, h, d);
        assert_eq!(get_error(g), error, "3D {target:#x} {levels} {ifmt:#x} {w}x{h}x{d}");
    };
    // The default texture cannot be made immutable.
    check2(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, 1, 1, GL_INVALID_OPERATION);
    for target in TARGETS {
        state(&mut g, |s| s.bind_texture(target, 5 + target)).unwrap();
    }
    // Each call has its own targets.
    check2(&mut g, GL_TEXTURE_3D, 1, GL_RGBA8, 1, 1, GL_INVALID_ENUM);
    check2(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 1, GL_RGBA8, 1, 1, GL_INVALID_ENUM);
    check3(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, (1, 1, 1), GL_INVALID_ENUM);
    // Only a sized format.
    check2(&mut g, GL_TEXTURE_2D, 1, GL_RGBA, 1, 1, GL_INVALID_ENUM);
    check2(&mut g, GL_TEXTURE_2D, 1, tex::DEPTH_COMPONENT, 1, 1, GL_INVALID_ENUM);
    check2(&mut g, GL_TEXTURE_2D, 1, GL_UNSIGNED_BYTE, 1, 1, GL_INVALID_ENUM);
    // Sizes and levels of at least 1.
    check2(&mut g, GL_TEXTURE_2D, 0, GL_RGBA8, 1, 1, GL_INVALID_VALUE);
    check2(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, 0, 1, GL_INVALID_VALUE);
    check3(&mut g, GL_TEXTURE_2D_ARRAY, 1, GL_RGBA8, (1, 1, 0), GL_INVALID_VALUE);
    // At most the largest image of the target.
    let max = tex::max_size(GL_TEXTURE_2D, 0).unwrap();
    check2(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, max + 1, 1, GL_INVALID_VALUE);
    check3(&mut g, GL_TEXTURE_2D_ARRAY, 1, GL_RGBA8, (1, 1, tex::max_depth(GL_TEXTURE_2D_ARRAY, 0).unwrap() + 1), {
        GL_INVALID_VALUE
    });
    // A cube map's faces are square.
    check2(&mut g, GL_TEXTURE_CUBE_MAP, 1, GL_RGBA8, 2, 1, GL_INVALID_VALUE);
    // No more levels than the largest size halves to 1: of width and
    // height, and of depth too for a 3D texture.
    check2(&mut g, GL_TEXTURE_2D, 4, GL_RGBA8, 4, 2, GL_INVALID_OPERATION);
    check3(&mut g, GL_TEXTURE_2D_ARRAY, 2, GL_RGBA8, (1, 1, 8), GL_INVALID_OPERATION);
    check3(&mut g, GL_TEXTURE_3D, 5, GL_RGBA8, (1, 1, 8), GL_INVALID_OPERATION);
    // A 3D texture has no depth or stencil images.
    check3(&mut g, GL_TEXTURE_3D, 1, GL_DEPTH_COMPONENT16, (1, 1, 1), GL_INVALID_OPERATION);
    // The errors leave the textures mutable.
    for target in TARGETS {
        assert_eq!(param_i(&mut g, target, GL_TEXTURE_IMMUTABLE_FORMAT), Some(GL_FALSE as i32));
    }
    check3(&mut g, GL_TEXTURE_3D, 4, GL_RGBA8, (1, 1, 8), GL_NO_ERROR);
    assert!(diags().is_empty());
    // An ES 2.0 context has no glTexStorage*.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 1)).unwrap();
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA8, 1, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn shadow_samplers_compare_depth_textures() {
    // ES 3.0.6 §3.8.16: a depth texture with GL_COMPARE_REF_TO_TEXTURE is
    // read through a shadow sampler, and drawn with its function.
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program_300(&mut g, "uniform lowp sampler2DShadow s;", "texture(s, vec3(0.5))");
    unit_image(&mut g, 0, 3, DEPTH16, GL_NEAREST);
    // Not comparing, it reads as floats: another kind, skipped.
    assert!(!draws(&mut g));
    assert_eq!(diags().len(), 1);
    // Comparing, it is read, and filters the comparisons linearly.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_FUNC, GL_GEQUAL as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR as GLint);
    let exec = exec_of(&mut g, GL_TEXTURE_2D);
    let from = g.dev.log().len();
    assert!(draws(&mut g));
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::TextureBind { unit: 0, target: GL_TEXTURE_2D, texture: exec }), "{sent:?}");
    // A float sampler of a comparing depth texture is of another kind.
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program_300(&mut g, "uniform lowp sampler2D s;", "texture(s, vec2(0.5))");
    unit_image(&mut g, 0, 3, DEPTH16, GL_NEAREST);
    assert!(draws(&mut g));
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
    assert!(!draws(&mut g));
    assert_eq!(diags().len(), 1);
}

#[test]
fn level_ranges_of_eglimage_textures_end_the_process() {
    // WebGL 2 samplers have no base or maximum level, and an EGLImage's
    // sibling is sampled through one: a level range of a source or a
    // sibling is not modeled.
    let (mut g, _) = Gl::current_es3(4, 4);
    image_2d(&mut g, GL_TEXTURE_2D, GL_RGBA, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE);
    with_context(&mut g, |c, _| c.gl.bound_texture_and_names(GL_TEXTURE_2D).0.mark_source(0, 0, 1)).unwrap();
    let report = "glTexParameter: GL_TEXTURE_BASE_LEVEL or GL_TEXTURE_MAX_LEVEL of an EGLImage source or sibling";
    drop(ends_the_process(g, report, |g| tex_parameter_i(g, GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, 0)));
}


#[test]
fn unsized_depth_and_integer_internal_formats_are_bad_combinations() {
    // ES 3.0.6 §3.8.3: Table 3.3 has no unsized depth, depth-stencil or
    // integer row, so each is an invalid internalformat, format and type
    // combination. TEXTURE_3D takes no depth image of any kind.
    let (mut g, _) = Gl::current_es3(4, 4);
    let pairs = [
        (tex::DEPTH_COMPONENT, GL_UNSIGNED_SHORT),
        (tex::DEPTH_COMPONENT, GL_UNSIGNED_INT),
        (GL_DEPTH_STENCIL, GL_UNSIGNED_INT_24_8),
        (GL_RGBA_INTEGER, GL_UNSIGNED_BYTE),
        (GL_RED_INTEGER, GL_INT),
    ];
    for (format, type_) in pairs {
        image_2d(&mut g, GL_TEXTURE_2D, format, 1, 1, format, type_);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{format:#x} {type_:#x}");
        for target in [GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY] {
            image_3d(&mut g, target, 0, format, 1, 1, 1, format, type_);
            assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{target:#x} {format:#x} {type_:#x}");
        }
    }
    image_3d(&mut g, GL_TEXTURE_3D, 0, tex::DEPTH_COMPONENT, 1, 1, 1, tex::DEPTH_COMPONENT, GL_UNSIGNED_BYTE);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // An ES 2.0 context knows none of these internal formats.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    image_2d(&mut g, GL_TEXTURE_2D, GL_DEPTH_STENCIL, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}
