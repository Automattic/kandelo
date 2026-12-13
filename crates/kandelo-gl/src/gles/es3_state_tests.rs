//! Transform feedback and indexed buffer bindings in OpenGL ES 3.0
//! contexts over `FakeDevice` (ES 3.0.6 §2.10.1.1, §2.12.6.5, §2.15,
//! §6.1.7, §6.1.9), the limits they report, and the uniform buffer a
//! draw of a program that reads a uniform block binds.

use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, array_buffer, floats, sent_since};
use super::es3::*;
use super::es3_state::*;
use super::state::{FEEDBACK_BUFFER_BINDINGS, UNIFORM_BUFFER_BINDINGS};
use super::tests::{Gl, diags, ints};
use super::*;
use core::ffi::c_char;
use kgpu_stream::limits;
use std::ffi::CString;
use std::vec::Vec;

/// A buffer of `size` bytes bound to `GL_ARRAY_BUFFER`: its name.
fn buffer(g: &mut Gl, size: usize) -> GLuint {
    array_buffer(g, &std::vec![0u8; size])
}

/// The three indexed answers of `pname`'s binding, start and size at
/// `index`, through `glGetInteger64i_v`'s path.
fn indexed(g: &mut Gl, pnames: [GLenum; 3], index: GLuint) -> [i64; 3] {
    pnames.map(|p| get_integer_i(g, p, index).expect("an indexed value"))
}

pub(super) const QUERY_TARGETS: [GLenum; 3] =
    [GL_ANY_SAMPLES_PASSED, GL_ANY_SAMPLES_PASSED_CONSERVATIVE, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN];
const UNIFORM: [GLenum; 3] = [GL_UNIFORM_BUFFER_BINDING, GL_UNIFORM_BUFFER_START, GL_UNIFORM_BUFFER_SIZE];
const FEEDBACK: [GLenum; 3] =
    [GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, GL_TRANSFORM_FEEDBACK_BUFFER_START, GL_TRANSFORM_FEEDBACK_BUFFER_SIZE];

#[test]
fn queries_report_none_active() {
    let (mut g, _) = Gl::current_es3(4, 4);
    for target in QUERY_TARGETS {
        assert_eq!(get_query(&mut g, target, GL_CURRENT_QUERY), Some(0));
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(get_query(&mut g, GL_ANY_SAMPLES_PASSED, GL_QUERY_RESULT), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(get_query(&mut g, GL_TRANSFORM_FEEDBACK, GL_CURRENT_QUERY), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(get_query(&mut g2, GL_ANY_SAMPLES_PASSED, GL_CURRENT_QUERY), None);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn es3_contexts_report_the_binding_and_draw_buffer_limits() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(ints(&mut g, GL_MAX_UNIFORM_BUFFER_BINDINGS), [24]);
    assert_eq!(ints(&mut g, GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT), [256]);
    assert_eq!(ints(&mut g, GL_MAX_DRAW_BUFFERS), [4]);
    assert_eq!(ints(&mut g, GL_MAX_COLOR_ATTACHMENTS), [4]);
    assert_eq!(ints(&mut g, GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS), [FEEDBACK_BUFFER_BINDINGS as i32]);
    // What glTexImage3D enforces, and dEQP's reference context reads.
    assert_eq!(ints(&mut g, GL_MAX_3D_TEXTURE_SIZE), [256]);
    assert_eq!(ints(&mut g, GL_MAX_ARRAY_TEXTURE_LAYERS), [256]);
    // ES 3.0.6 Table 6.32's component limits: the GLSL ES 3.00 linker's
    // vectors, four components each.
    assert_eq!(ints(&mut g, GL_MAX_VARYING_COMPONENTS), [60]);
    assert_eq!(ints(&mut g, GL_MAX_VERTEX_OUTPUT_COMPONENTS), [64]);
    assert_eq!(ints(&mut g, GL_MAX_FRAGMENT_INPUT_COMPONENTS), [60]);
    assert_eq!(ints(&mut g, GL_MAX_VERTEX_UNIFORM_COMPONENTS), [1024]);
    assert_eq!(ints(&mut g, GL_MAX_FRAGMENT_UNIFORM_COMPONENTS), [896]);
    assert_eq!(ints(&mut g, GL_MIN_PROGRAM_TEXEL_OFFSET), [-8]);
    assert_eq!(ints(&mut g, GL_MAX_PROGRAM_TEXEL_OFFSET), [7]);
    assert_eq!(UNIFORM_BUFFER_BINDINGS, 24);
    // GLSL ES 3.00's gl_MaxDrawBuffers agrees with the API's.
    assert_eq!(kandelo_glsl::check::MAX_DRAW_BUFFERS_300, limits::MAX_DRAW_BUFFERS);
    // Each is required of the renderer before an ES 3.0 context exists.
    for pname in [GL_MAX_UNIFORM_BUFFER_BINDINGS, GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT]
        .into_iter()
        .chain([GL_MAX_DRAW_BUFFERS, GL_MAX_COLOR_ATTACHMENTS])
    {
        let value = ints(&mut g, pname)[0];
        let required = kgpu_stream::REQUIRED_LIMITS_ES3.iter().any(|l| l.pname == pname && l.value == value);
        assert!(required, "{pname:#x}");
    }
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    for pname in [GL_MAX_UNIFORM_BUFFER_BINDINGS, GL_MAX_DRAW_BUFFERS, GL_MAX_COLOR_ATTACHMENTS] {
        assert!(get(&mut g2, pname).is_none());
        assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
    }
}

#[test]
fn indexed_bindings_bind_the_general_binding_too() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let a = buffer(&mut g, 1024);
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 3, a);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(indexed(&mut g, UNIFORM, 3), [i64::from(a), 0, 0]);
    assert_eq!(ints(&mut g, GL_UNIFORM_BUFFER_BINDING), [a as i32]);
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 0, a, 256, 100);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(indexed(&mut g, UNIFORM, 0), [i64::from(a), 256, 100]);
    bind_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 3, a, 8, 12);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(indexed(&mut g, FEEDBACK, 3), [i64::from(a), 8, 12]);
    assert_eq!(ints(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING), [a as i32]);
    // An unused name becomes a buffer, as glBindBuffer makes one.
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 1, 77);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(is_buffer(&mut g, 77), GL_TRUE);
    // Zero unbinds the point and the general binding, with no range.
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 0, 0, -1, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(indexed(&mut g, UNIFORM, 0), [0, 0, 0]);
    assert_eq!(ints(&mut g, GL_UNIFORM_BUFFER_BINDING), [0]);
    // Deleting a buffer reverts every binding that names it.
    unsafe { delete_buffers(&mut g, 1, &a) };
    assert_eq!(indexed(&mut g, UNIFORM, 3), [0, 0, 0]);
    assert_eq!(indexed(&mut g, FEEDBACK, 3), [0, 0, 0]);
    assert_eq!(indexed(&mut g, UNIFORM, 1), [77, 0, 0]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn indexed_binding_errors() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let a = buffer(&mut g, 1024);
    let error = |g: &mut Gl, f: &dyn Fn(&mut Gl)| {
        f(g);
        get_error(g)
    };
    // Only the two indexed targets.
    for target in [GL_ARRAY_BUFFER, GL_COPY_READ_BUFFER, GL_PIXEL_PACK_BUFFER] {
        assert_eq!(error(&mut g, &|g| bind_buffer_base(g, target, 0, a)), GL_INVALID_ENUM, "{target:#x}");
    }
    // Indices past each target's points.
    assert_eq!(error(&mut g, &|g| bind_buffer_base(g, GL_UNIFORM_BUFFER, 24, a)), GL_INVALID_VALUE);
    assert_eq!(error(&mut g, &|g| bind_buffer_base(g, GL_TRANSFORM_FEEDBACK_BUFFER, 4, a)), GL_INVALID_VALUE);
    // Ranges of a buffer: size, offset, and each target's alignment.
    for (target, offset, size) in [
        (GL_UNIFORM_BUFFER, 0, 0),
        (GL_UNIFORM_BUFFER, 0, -4),
        (GL_UNIFORM_BUFFER, -256, 16),
        (GL_UNIFORM_BUFFER, 16, 16),
        (GL_TRANSFORM_FEEDBACK_BUFFER, 2, 8),
        (GL_TRANSFORM_FEEDBACK_BUFFER, 4, 6),
    ] {
        let e = error(&mut g, &|g| bind_buffer_range(g, target, 0, a, offset, size));
        assert_eq!(e, GL_INVALID_VALUE, "{target:#x} {offset} {size}");
    }
    // A refused bind changes nothing.
    assert_eq!(indexed(&mut g, UNIFORM, 0), [0, 0, 0]);
    assert_eq!(ints(&mut g, GL_UNIFORM_BUFFER_BINDING), [0]);
    // A uniform buffer size need not be aligned.
    assert_eq!(error(&mut g, &|g| bind_buffer_range(g, GL_UNIFORM_BUFFER, 0, a, 512, 3)), GL_NO_ERROR);
    // The queries' errors: out of range, and pnames that are not indexed.
    assert_eq!(get_integer_i(&mut g, GL_UNIFORM_BUFFER_BINDING, 24), None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(get_integer_i(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_SIZE, 4), None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    for pname in [GL_UNIFORM_BUFFER, GL_MAX_UNIFORM_BUFFER_BINDINGS, GL_VIEWPORT] {
        assert_eq!(get_integer_i(&mut g, pname, 0), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    assert!(diags().is_empty());
    // ES 2.0 refuses each call.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    bind_buffer_base(&mut g2, GL_UNIFORM_BUFFER, 0, 0);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
    bind_buffer_range(&mut g2, GL_UNIFORM_BUFFER, 0, 0, 0, 0);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
    assert_eq!(get_integer_i(&mut g2, GL_UNIFORM_BUFFER_BINDING, 0), None);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
}

/// Links and uses a GLSL ES 3.00 program whose vertex shader reads
/// `p` (location 0) and, with `block`, a uniform block: its name.
fn es3_program(g: &mut Gl, block: bool) -> GLuint {
    let vs = if block {
        "#version 300 es\nin vec4 p;\nuniform B { vec4 offset; };\nvoid main() { gl_Position = p + offset; }\n"
    } else {
        "#version 300 es\nin vec4 p;\nvoid main() { gl_Position = p; }\n"
    };
    let fs = "#version 300 es\nprecision mediump float;\nout vec4 color;\nvoid main() { color = vec4(1.0); }\n";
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
    unsafe { bind_attrib_location(g, p, 0, c"p".as_ptr()) };
    link_program(g, p);
    use_program(g, p);
    assert_eq!(get_error(g), GL_NO_ERROR);
    array_buffer(g, &floats(&[0.0; 12]));
    state(g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    flush(g);
    p
}

#[test]
fn a_draw_reads_its_uniform_block_at_the_buffer_binding() {
    // Without the block, the program draws with no uniform buffer.
    let (mut g, _) = Gl::current_es3(4, 4);
    es3_program(&mut g, false);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::Draw { .. })));
    assert!(!sent.iter().any(|c| matches!(c, Command::UniformBufferBind { .. })), "{sent:?}");
    // With it, the buffer at the block's binding point (0) is bound for
    // the draw.
    let (mut g, _) = Gl::current_es3(4, 4);
    es3_program(&mut g, true);
    let a = buffer(&mut g, 256);
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 0, a);
    let exec = state(&mut g, |s| s.buffer(a).exec().expect("a store")).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let at = sent.iter().position(|c| matches!(c, Command::Draw { .. })).expect("a draw");
    assert_eq!(sent[at - 1], Command::UniformBufferBind { index: 0, buffer: exec, offset: 0, size: 256 });
    assert!(diags().is_empty());
    // A draw that draws nothing reads no block.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent: Vec<_> = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::Draw { .. } | Command::UniformBufferBind { .. })), "{sent:?}");
}

#[test]
fn es3_contexts_have_no_program_binary_formats_and_the_minimum_lod_bias() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(ints(&mut g, GL_NUM_PROGRAM_BINARY_FORMATS), [0]);
    assert_eq!(ints(&mut g, GL_PROGRAM_BINARY_FORMATS), [0; 0]);
    let (v, n) = get(&mut g, GL_MAX_TEXTURE_LOD_BIAS).expect("a value").floats();
    assert_eq!(&v[..n], [kandelo_glsl::check::MAX_TEXTURE_LOD_BIAS]);
    assert_eq!(kandelo_glsl::check::MAX_TEXTURE_LOD_BIAS, 14.0, "the engines' smallest limit");
    // The renderer must clamp no sooner than the emitter does.
    assert_eq!(kandelo_glsl::check::MAX_TEXTURE_LOD_BIAS, kgpu_stream::limits::MAX_TEXTURE_LOD_BIAS as f32);
    assert!(kgpu_stream::REQUIRED_LIMITS_ES3.iter().any(|l| l.pname == kgpu_stream::limits::GL_MAX_TEXTURE_LOD_BIAS
        && l.value == kgpu_stream::limits::MAX_TEXTURE_LOD_BIAS));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // ES 3.0 enums, which an ES 2.0 context does not answer.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    for pname in [GL_NUM_PROGRAM_BINARY_FORMATS, GL_PROGRAM_BINARY_FORMATS, GL_MAX_TEXTURE_LOD_BIAS] {
        assert!(get(&mut g2, pname).is_none());
        assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
    }
    assert!(diags().is_empty());
}

#[test]
fn program_binaries_are_refused_and_the_retrievable_hint_is_kept() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let p = es3_program(&mut g, false);
    let shader = create_shader(&mut g, GL_VERTEX_SHADER);
    let program = |g: &mut Gl, pname| super::program::get_program(g, p, pname);
    // No binary: its length is 0, and asking for it, with any buffer, is
    // GL_INVALID_OPERATION, as dEQP's negative case expects of a linked
    // program with a zero-byte buffer.
    assert_eq!(program(&mut g, GL_PROGRAM_BINARY_LENGTH), Some(0));
    super::program::get_program_binary(&mut g, p);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    super::program::get_program_binary(&mut g, 0x7777);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // No format is recognized; the program name's errors come first.
    super::program::program_binary(&mut g, p);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    super::program::program_binary(&mut g, shader);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // The hint: false at first, kept once set, with dEQP's error order.
    assert_eq!(program(&mut g, GL_PROGRAM_BINARY_RETRIEVABLE_HINT), Some(0));
    super::program::program_parameteri(&mut g, p, GL_PROGRAM_BINARY_RETRIEVABLE_HINT, 1);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    link_program(&mut g, p);
    assert_eq!(program(&mut g, GL_PROGRAM_BINARY_RETRIEVABLE_HINT), Some(1));
    super::program::program_parameteri(&mut g, 0, GL_PROGRAM_BINARY_RETRIEVABLE_HINT, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    super::program::program_parameteri(&mut g, p, 0xffff_ffff, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    super::program::program_parameteri(&mut g, p, GL_PROGRAM_BINARY_RETRIEVABLE_HINT, 2);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(program(&mut g, GL_PROGRAM_BINARY_RETRIEVABLE_HINT), Some(1));
    // ES 3.0 calls, which an ES 2.0 context refuses.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    let p2 = create_program(&mut g2);
    super::program::program_parameteri(&mut g2, p2, GL_PROGRAM_BINARY_RETRIEVABLE_HINT, 1);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}
