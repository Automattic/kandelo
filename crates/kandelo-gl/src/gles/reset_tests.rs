//! `GL_RASTERIZER_DISCARD` and ES 3.0's pixel store parameters in OpenGL
//! ES 3.0 contexts over `FakeDevice` (ES 3.0.6 §3.1, §3.7.1, §4.3.2), and
//! the per-case state reset dEQP-GLES3 runs before every case (VK-GL-CTS
//! `glu::resetState`), as far as it reaches the state those cover.

use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, program, sent_since};
use super::es3::*;
use super::es3_state::*;
use super::feedback::bind_transform_feedback;
use super::sampler::bind_sampler;
use super::tests::{Gl, diags, ints};
use super::*;

#[test]
fn rasterizer_discard_is_es3_state_that_skips_draws_and_clears() {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let enabled = |g: &mut Gl| state(g, |s| s.is_enabled(GL_RASTERIZER_DISCARD)).unwrap();
    assert_eq!(enabled(&mut g), GL_FALSE);
    state(&mut g, |s| s.enable(GL_RASTERIZER_DISCARD, true)).unwrap();
    assert_eq!(enabled(&mut g), GL_TRUE);
    assert_eq!(get(&mut g, GL_RASTERIZER_DISCARD).unwrap().booleans().0[0], GL_TRUE);
    // Every primitive is discarded and transform feedback is never
    // active, so a draw has no effect; Clear is ignored outright.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    clear(&mut g, GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::Draw { .. } | Command::Clear { .. })), "{sent:?}");
    // Errors are still errors.
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, -1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    clear(&mut g, 0x8000_0000);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    state(&mut g, |s| s.enable(GL_RASTERIZER_DISCARD, false)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::Draw { .. })), "{sent:?}");
    assert!(diags().is_empty());
    // ES 2.0 has no such capability.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    state(&mut g2, |s| s.enable(GL_RASTERIZER_DISCARD, true)).unwrap();
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
    assert_eq!(enabled(&mut g2), GL_FALSE);
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
}

const PIXEL_STORE: [GLenum; 8] = [
    GL_UNPACK_IMAGE_HEIGHT,
    GL_UNPACK_SKIP_IMAGES,
    GL_UNPACK_ROW_LENGTH,
    GL_UNPACK_SKIP_ROWS,
    GL_UNPACK_SKIP_PIXELS,
    GL_PACK_ROW_LENGTH,
    GL_PACK_SKIP_ROWS,
    GL_PACK_SKIP_PIXELS,
];

#[test]
fn es3_pixel_store_parameters_are_state() {
    let (mut g, _) = Gl::current_es3(4, 4);
    for (i, pname) in PIXEL_STORE.into_iter().enumerate() {
        assert_eq!(ints(&mut g, pname), [0], "{pname:#x}");
        state(&mut g, |s| s.pixel_store(pname, i as GLint + 1)).unwrap();
        assert_eq!(ints(&mut g, pname), [i as i32 + 1], "{pname:#x}");
        state(&mut g, |s| s.pixel_store(pname, -1)).unwrap();
        assert_eq!(get_error(&mut g), GL_INVALID_VALUE, "{pname:#x}");
        assert_eq!(ints(&mut g, pname), [i as i32 + 1], "{pname:#x}");
    }
    assert!(diags().is_empty());
    // ES 2.0 has the unpack row parameters (GL_EXT_unpack_subimage) only.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    for pname in PIXEL_STORE {
        state(&mut g2, |s| s.pixel_store(pname, 0)).unwrap();
        let ext = [GL_UNPACK_ROW_LENGTH, GL_UNPACK_SKIP_ROWS, GL_UNPACK_SKIP_PIXELS].contains(&pname);
        assert_eq!(get_error(&mut g2), if ext { GL_NO_ERROR } else { GL_INVALID_ENUM }, "{pname:#x}");
    }
}

/// dEQP-GLES3 resets the context before every case (VK-GL-CTS
/// `framework/opengl/gluStateReset.cpp`, `resetStateES`), checking
/// `glGetError` after each group. These are its calls, in order, for an
/// OpenGL ES 3.0 context without extensions.
#[test]
fn the_deqp_reset_sequence_raises_no_error() {
    let (mut g, _) = Gl::current_es3(16, 16);
    let no_error = |g: &mut Gl, group: &str| {
        assert_eq!(get_error(g), GL_NO_ERROR, "{group}");
    };
    // Vertex attrib array state.
    let attribs = ints(&mut g, GL_MAX_VERTEX_ATTRIBS)[0];
    bind_buffer(&mut g, GL_ARRAY_BUFFER, 0);
    bind_buffer(&mut g, GL_ELEMENT_ARRAY_BUFFER, 0);
    bind_vertex_array(&mut g, 0);
    state(&mut g, |s| s.enable(GL_PRIMITIVE_RESTART_FIXED_INDEX, false)).unwrap();
    for i in 0..attribs as GLuint {
        state(&mut g, |s| s.enable_vertex_attrib_array(i, false)).unwrap();
        state(&mut g, |s| s.vertex_attrib_pointer(i, 4, GL_FLOAT, false, 0, 0)).unwrap();
        vertex_attrib_divisor(&mut g, i, 0);
    }
    no_error(&mut g, "vertex attrib array state");
    // Transformation state.
    viewport(&mut g, 0, 0, 16, 16);
    state(&mut g, |s| s.depth_range(0.0, 1.0)).unwrap();
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, 0);
    no_error(&mut g, "transformation state");
    // Rasterization state.
    state(&mut g, |s| {
        s.line_width(1.0);
        s.enable(GL_CULL_FACE, false);
        s.cull_face(GL_BACK);
        s.front_face(GL_CCW);
        s.polygon_offset(0.0, 0.0);
        s.enable(GL_POLYGON_OFFSET_FILL, false);
        s.enable(GL_RASTERIZER_DISCARD, false);
    })
    .unwrap();
    no_error(&mut g, "rasterization state");
    // Texture state: each unit's default textures get an empty level 0
    // and their initial parameters, then the sampler bindings. None of it
    // reaches the executor: no texture has texels.
    flush(&mut g);
    let from = g.dev.log().len();
    let units = ints(&mut g, GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS)[0];
    no_error(&mut g, "texture state");
    let params = |g: &mut Gl, target: GLenum, wrap_r: bool| {
        tex_parameter_i(g, target, GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_LINEAR as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_MAG_FILTER, GL_LINEAR as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_WRAP_S, GL_REPEAT as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_WRAP_T, GL_REPEAT as GLint);
        if wrap_r {
            tex_parameter_i(g, target, GL_TEXTURE_WRAP_R, GL_REPEAT as GLint);
        }
        tex_parameter_i(g, target, GL_TEXTURE_SWIZZLE_R, GL_RED as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_SWIZZLE_G, GL_GREEN as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_SWIZZLE_B, GL_BLUE as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_SWIZZLE_A, GL_ALPHA as GLint);
        tex_parameter_f(g, target, GL_TEXTURE_MIN_LOD, -1000.0);
        tex_parameter_f(g, target, GL_TEXTURE_MAX_LOD, 1000.0);
        tex_parameter_i(g, target, GL_TEXTURE_BASE_LEVEL, 0);
        tex_parameter_i(g, target, GL_TEXTURE_MAX_LEVEL, 1000);
        tex_parameter_i(g, target, GL_TEXTURE_COMPARE_MODE, GL_NONE as GLint);
        tex_parameter_i(g, target, GL_TEXTURE_COMPARE_FUNC, GL_LEQUAL as GLint);
    };
    let null = core::ptr::null();
    for unit in 0..units as GLenum {
        state(&mut g, |s| s.active_texture(GL_TEXTURE0 + unit)).unwrap();
        state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 0)).unwrap();
        unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE, null) };
        params(&mut g, GL_TEXTURE_2D, false);
        no_error(&mut g, "2D texture state");
        state(&mut g, |s| s.bind_texture(GL_TEXTURE_CUBE_MAP, 0)).unwrap();
        for face in GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z {
            unsafe { tex_image_2d(&mut g, face, 0, GL_RGBA as GLint, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE, null) };
        }
        params(&mut g, GL_TEXTURE_CUBE_MAP, false);
        no_error(&mut g, "cube map texture state");
        state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D_ARRAY, 0)).unwrap();
        unsafe {
            tex_image_3d(&mut g, GL_TEXTURE_2D_ARRAY, 0, GL_RGBA as GLint, 0, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE, null)
        };
        params(&mut g, GL_TEXTURE_2D_ARRAY, false);
        no_error(&mut g, "2D array texture state");
        state(&mut g, |s| s.bind_texture(GL_TEXTURE_3D, 0)).unwrap();
        unsafe {
            tex_image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA as GLint, 0, 0, 0, 0, GL_RGBA, GL_UNSIGNED_BYTE, null)
        };
        params(&mut g, GL_TEXTURE_3D, true);
        no_error(&mut g, "3D texture state");
    }
    state(&mut g, |s| s.active_texture(GL_TEXTURE0)).unwrap();
    for unit in 0..units as GLuint {
        bind_sampler(&mut g, unit, 0);
    }
    no_error(&mut g, "texture state");
    assert_eq!(sent_since(&mut g, from), []);
    // Framebuffer state: the default framebuffer, whose draw and read
    // buffers are GL_BACK.
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    unsafe { draw_buffers(&mut g, 1, &GL_BACK) };
    read_buffer(&mut g, GL_BACK);
    no_error(&mut g, "framebuffer state");
    // Pixel transfer state.
    state(&mut g, |s| {
        s.pixel_store(GL_UNPACK_ALIGNMENT, 4);
        s.pixel_store(GL_PACK_ALIGNMENT, 4);
        for pname in PIXEL_STORE {
            s.pixel_store(pname, 0);
        }
    })
    .unwrap();
    bind_buffer(&mut g, GL_PIXEL_PACK_BUFFER, 0);
    bind_buffer(&mut g, GL_PIXEL_UNPACK_BUFFER, 0);
    no_error(&mut g, "pixel transfer state");
    // Program object state.
    use_program(&mut g, 0);
    let bindings = ints(&mut g, GL_MAX_UNIFORM_BUFFER_BINDINGS)[0];
    bind_buffer(&mut g, GL_UNIFORM_BUFFER, 0);
    for i in 0..bindings as GLuint {
        bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, i, 0);
    }
    no_error(&mut g, "program object state");
    // Transform feedback state.
    let separate = ints(&mut g, GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS)[0];
    assert_eq!(get(&mut g, GL_TRANSFORM_FEEDBACK_ACTIVE).unwrap().booleans().0[0], GL_FALSE);
    bind_buffer(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0);
    for i in 0..separate as GLuint {
        bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, i, 0);
    }
    no_error(&mut g, "transform feedback state");
    // Asynchronous query state.
    for target in super::es3_state_tests::QUERY_TARGETS {
        assert_eq!(get_query(&mut g, target, GL_CURRENT_QUERY), Some(0));
    }
    no_error(&mut g, "asynchronous query state");
    // Hints, and buffer copy state.
    state(&mut g, |s| {
        s.hint(GL_GENERATE_MIPMAP_HINT, GL_DONT_CARE);
        s.hint(GL_FRAGMENT_SHADER_DERIVATIVE_HINT, GL_DONT_CARE);
    })
    .unwrap();
    bind_buffer(&mut g, GL_COPY_READ_BUFFER, 0);
    bind_buffer(&mut g, GL_COPY_WRITE_BUFFER, 0);
    no_error(&mut g, "hints and buffer copy state");
    assert!(diags().is_empty());
}
