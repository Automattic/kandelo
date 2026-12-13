//! Transform feedback varyings as program state over `FakeDevice` (OpenGL
//! ES 3.0.6 §2.15.2, §6.1.12): `glTransformFeedbackVaryings`' errors and
//! its effect at the next link only, the link failures `kandelo-glsl`
//! reports, the queries and their truncation, the limits an ES 3.0
//! context reports, an ES 2.0 context's refusal of all of it, and the
//! `ProgramCreateEs3` record a capturing program is sent as.

use super::es3::{
    GL_INTERLEAVED_ATTRIBS, GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS, GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS,
    GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS, GL_SEPARATE_ATTRIBS, GL_TRANSFORM_FEEDBACK_BUFFER,
    GL_TRANSFORM_FEEDBACK_BUFFER_MODE, GL_TRANSFORM_FEEDBACK_VARYINGS, GL_TRANSFORM_FEEDBACK_VARYING_MAX_LENGTH,
};
use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::Call;
use core::ffi::c_char;
use kandelo_glsl::check;
use kgpu_stream::{ProgramCreate, limits, prog};
use std::ffi::CString;
use std::string::String;
use std::vec::Vec;

/// Writes `gl_Position`, `v` (vec4), `f` (float), `a` (float[3]) and `m`
/// (mat4); declares `unused` without using it.
const VS: &str = "#version 300 es\nin vec4 p;\nout vec4 v;\nout float f;\nout float a[3];\nout mat4 m;\n\
                  out vec2 unused;\nvoid main() { gl_Position = p; v = p; f = 1.0; a[0] = 1.0; a[1] = 2.0; a[2] = 3.0; m = mat4(1.0); }\n";
const FS: &str = "#version 300 es\nprecision mediump float;\nout vec4 color;\nvoid main() { color = vec4(1.0); }\n";

fn shader(g: &mut Gl, kind: GLenum, text: &str) -> GLuint {
    let s = create_shader(g, kind);
    let text = CString::new(text).unwrap();
    let ptr: *const c_char = text.as_ptr();
    unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
    compile_shader(g, s);
    s
}

/// An unlinked program of `VS` and `FS`, and its vertex shader.
fn program(g: &mut Gl) -> (GLuint, GLuint) {
    let v = shader(g, GL_VERTEX_SHADER, VS);
    let f = shader(g, GL_FRAGMENT_SHADER, FS);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    (p, v)
}

/// `glTransformFeedbackVaryings` of `names`.
fn varyings(g: &mut Gl, p: GLuint, names: &[&str], mode: GLenum) {
    let owned: Vec<CString> = names.iter().map(|n| CString::new(*n).unwrap()).collect();
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    unsafe { transform_feedback_varyings(g, p, ptrs.len() as GLsizei, ptrs.as_ptr(), mode) }
}

fn piv(g: &mut Gl, p: GLuint, pname: GLenum) -> Option<GLint> {
    get_program(g, p, pname)
}

/// The three transform feedback answers of `glGetProgramiv`: the count,
/// the longest name with its terminator, and the buffer mode.
fn feedback_state(g: &mut Gl, p: GLuint) -> [GLint; 3] {
    [GL_TRANSFORM_FEEDBACK_VARYINGS, GL_TRANSFORM_FEEDBACK_VARYING_MAX_LENGTH, GL_TRANSFORM_FEEDBACK_BUFFER_MODE]
        .map(|pname| piv(g, p, pname).unwrap_or_else(|| panic!("{pname:#x}: {:#x}", get_error(g))))
}

/// `glGetTransformFeedbackVarying` into a `buf_size`-byte buffer
/// prefilled with `x`: the bytes, the length, size and type it wrote (-7
/// where it wrote nothing).
fn varying(g: &mut Gl, p: GLuint, index: GLuint, buf_size: GLsizei) -> (Vec<u8>, GLsizei, GLsizei, GLint) {
    let mut buf = vec![b'x'; buf_size.max(1) as usize];
    let (mut length, mut size, mut ty) = (-7, -7, 0xdead_u32);
    let name = if buf_size > 0 { buf.as_mut_ptr().cast() } else { core::ptr::null_mut() };
    unsafe { get_transform_feedback_varying(g, p, index, buf_size, &mut length, &mut size, &mut ty, name) };
    (buf, length, size, ty as GLint)
}

fn log(g: &mut Gl, p: GLuint) -> String {
    let mut buf = vec![0u8; 1 << 16];
    unsafe { get_program_info_log(g, p, buf.len() as GLsizei, core::ptr::null_mut(), buf.as_mut_ptr().cast()) };
    let end = buf.iter().position(|&b| b == 0).unwrap();
    String::from_utf8(buf[..end].to_vec()).unwrap()
}

#[test]
fn transform_feedback_varyings_errors() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (p, v) = program(&mut g);
    // A name that is no object, and a shader's.
    varyings(&mut g, 999, &["v"], GL_INTERLEAVED_ATTRIBS);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    varyings(&mut g, 0, &["v"], GL_INTERLEAVED_ATTRIBS);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    varyings(&mut g, v, &["v"], GL_INTERLEAVED_ATTRIBS);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A negative count.
    unsafe { transform_feedback_varyings(&mut g, p, -1, core::ptr::null(), GL_INTERLEAVED_ATTRIBS) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // A mode other than the two, an ES 3.0 enum included: an error, not
    // an unmodeled enum.
    for mode in [0, GL_FLOAT, GL_TRANSFORM_FEEDBACK_BUFFER] {
        varyings(&mut g, p, &["v"], mode);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{mode:#x}");
    }
    // More separate buffers than MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS;
    // interleaved, as many names are fine.
    varyings(&mut g, p, &["v", "v", "v", "v", "v"], GL_SEPARATE_ATTRIBS);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    varyings(&mut g, p, &["v", "f", "m", "gl_Position", "v"], GL_INTERLEAVED_ATTRIBS);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // A NULL array with names to read, or a NULL name (the Kandelo NULL
    // choice); a NULL array with none is fine.
    unsafe { transform_feedback_varyings(&mut g, p, 1, core::ptr::null(), GL_INTERLEAVED_ATTRIBS) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    let null: [*const c_char; 1] = [core::ptr::null()];
    unsafe { transform_feedback_varyings(&mut g, p, 1, null.as_ptr(), GL_INTERLEAVED_ATTRIBS) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // A refused call changed nothing: the five-name call above stands,
    // and the next link reads it.
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(0));
    assert!(log(&mut g, p).contains("capture 'v' twice"), "{}", log(&mut g, p));
    unsafe { transform_feedback_varyings(&mut g, p, 0, core::ptr::null(), GL_SEPARATE_ATTRIBS) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1));
    assert_eq!(feedback_state(&mut g, p), [0, 0, GL_SEPARATE_ATTRIBS as GLint]);
    assert!(diags().is_empty());
}

#[test]
fn varyings_take_effect_at_the_next_link_only() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (p, _) = program(&mut g);
    // Before any link: nothing captured, the initial mode.
    assert_eq!(feedback_state(&mut g, p), [0, 0, GL_INTERLEAVED_ATTRIBS as GLint]);
    varyings(&mut g, p, &["gl_Position", "f"], GL_SEPARATE_ATTRIBS);
    assert_eq!(feedback_state(&mut g, p), [0, 0, GL_INTERLEAVED_ATTRIBS as GLint]);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1), "{}", log(&mut g, p));
    assert_eq!(feedback_state(&mut g, p), [2, "gl_Position".len() as GLint + 1, GL_SEPARATE_ATTRIBS as GLint]);
    // New names change nothing until the program links again.
    varyings(&mut g, p, &["m"], GL_INTERLEAVED_ATTRIBS);
    assert_eq!(feedback_state(&mut g, p), [2, 12, GL_SEPARATE_ATTRIBS as GLint]);
    link_program(&mut g, p);
    assert_eq!(feedback_state(&mut g, p), [1, 2, GL_INTERLEAVED_ATTRIBS as GLint]);
    // A failed link captures nothing.
    varyings(&mut g, p, &["nothing"], GL_SEPARATE_ATTRIBS);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(0));
    assert_eq!(feedback_state(&mut g, p), [0, 0, GL_INTERLEAVED_ATTRIBS as GLint]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn link_fails_naming_the_varying() {
    // Each failure the linker reports reaches the program's info log,
    // and the program captures nothing.
    for (names, mode, expected) in [
        (&["nothing"][..], GL_INTERLEAVED_ATTRIBS, "'nothing' is not an output of the vertex shader"),
        (&["unused"], GL_INTERLEAVED_ATTRIBS, "'unused' is an output the vertex shader never uses"),
        (&["gl_PointSize"], GL_INTERLEAVED_ATTRIBS, "'gl_PointSize' is an output the vertex shader never uses"),
        (&["v", "v"], GL_SEPARATE_ATTRIBS, "capture 'v' twice"),
        (&["a"], GL_INTERLEAVED_ATTRIBS, "'a' is an array, whose capture OpenGL ES 3.0 leaves undefined"),
        (&["a[1]"], GL_SEPARATE_ATTRIBS, "'a[1]' is an element of an array"),
        (&["m"], GL_SEPARATE_ATTRIBS, "'m' has 16 components, more than MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS (4)"),
        (
            &["m", "m[0]"],
            GL_INTERLEAVED_ATTRIBS,
            "'m[0]' names element 0, but 'm' is not an array",
        ),
        (
            &["m", "v", "gl_Position", "f", "v"],
            GL_INTERLEAVED_ATTRIBS,
            "capture 'v' twice",
        ),
    ] {
        let (mut g, _) = Gl::current_es3(4, 4);
        let (p, _) = program(&mut g);
        varyings(&mut g, p, names, mode);
        link_program(&mut g, p);
        assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(0), "{names:?}");
        assert!(log(&mut g, p).contains(expected), "{names:?}: {}", log(&mut g, p));
        assert_eq!(feedback_state(&mut g, p)[..2], [0, 0]);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
}

#[test]
fn interleaved_components_are_bounded() {
    // Four mat4s are 64 components; a fifth passes the limit.
    let vs = "#version 300 es\nin vec4 p;\nout mat4 m0;\nout mat4 m1;\nout mat4 m2;\nout mat4 m3;\nout mat4 m4;\n\
              void main() { gl_Position = p; m0 = mat4(p.x); m1 = m0; m2 = m0; m3 = m0; m4 = m0; }\n";
    let (mut g, _) = Gl::current_es3(4, 4);
    let v = shader(&mut g, GL_VERTEX_SHADER, vs);
    let f = shader(&mut g, GL_FRAGMENT_SHADER, FS);
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    varyings(&mut g, p, &["m0", "m1", "m2", "m3", "m4"], GL_INTERLEAVED_ATTRIBS);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(0));
    assert!(
        log(&mut g, p).contains("80 components, more than MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS (64)"),
        "{}",
        log(&mut g, p)
    );
    varyings(&mut g, p, &["m0", "m1", "m2", "m3"], GL_INTERLEAVED_ATTRIBS);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1), "{}", log(&mut g, p));
    assert_eq!(feedback_state(&mut g, p), [4, 3, GL_INTERLEAVED_ATTRIBS as GLint]);
}

#[test]
fn get_transform_feedback_varying_reports_and_truncates() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (p, v) = program(&mut g);
    varyings(&mut g, p, &["gl_Position", "f"], GL_INTERLEAVED_ATTRIBS);
    // No successful link yet: every index is past the (empty) list.
    let (_, length, _, _) = varying(&mut g, p, 0, 16);
    assert_eq!((get_error(&mut g), length), (GL_INVALID_VALUE, -7));
    varyings(&mut g, p, &["gl_Position", "f", "m", "v"], GL_INTERLEAVED_ATTRIBS);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1), "{}", log(&mut g, p));
    let text = |b: &[u8]| String::from_utf8(b[..b.iter().position(|&c| c == 0).unwrap()].to_vec()).unwrap();
    let entries: Vec<(String, GLsizei, GLsizei, GLint)> = (0..4)
        .map(|i| {
            let (buf, length, size, ty) = varying(&mut g, p, i, 64);
            (text(&buf), length, size, ty)
        })
        .collect();
    assert_eq!(
        entries,
        [
            ("gl_Position".into(), 11, 1, GL_FLOAT_VEC4 as GLint),
            ("f".into(), 1, 1, GL_FLOAT as GLint),
            ("m".into(), 1, 1, GL_FLOAT_MAT4 as GLint),
            ("v".into(), 1, 1, GL_FLOAT_VEC4 as GLint),
        ]
    );
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Truncated as glGetActiveAttrib truncates: bufSize - 1 bytes and a
    // terminator; a zero bufSize writes no name and a length of 0.
    let (buf, length, size, ty) = varying(&mut g, p, 0, 4);
    assert_eq!((&buf[..], length, size, ty), (&b"gl_\0"[..], 3, 1, GL_FLOAT_VEC4 as GLint));
    let (buf, length, ..) = varying(&mut g, p, 0, 1);
    assert_eq!((&buf[..], length), (&b"\0"[..], 0));
    let (buf, length, size, _) = varying(&mut g, p, 1, 0);
    assert_eq!((&buf[..], length, size), (&b"x"[..], 0, 1));
    // NULL results are not written.
    unsafe {
        get_transform_feedback_varying(
            &mut g,
            p,
            2,
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // An index past the list, a negative bufSize, a NULL name with room
    // for one, and object errors.
    let (_, length, ..) = varying(&mut g, p, 4, 64);
    assert_eq!((get_error(&mut g), length), (GL_INVALID_VALUE, -7));
    varying(&mut g, p, 0, -1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe {
        get_transform_feedback_varying(&mut g, p, 0, 8, core::ptr::null_mut(), core::ptr::null_mut(), core::ptr::null_mut(), core::ptr::null_mut())
    };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    varying(&mut g, 999, 0, 8);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    varying(&mut g, v, 0, 8);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn es2_contexts_refuse_transform_feedback() {
    // ES 2.0 has none of it: the calls are GL_INVALID_OPERATION, and the
    // program and limit queries GL_INVALID_ENUM.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let vs = "attribute vec4 p;\nvoid main() { gl_Position = p; }\n";
    let fs = "precision mediump float;\nvoid main() { gl_FragColor = vec4(1.0); }\n";
    let v = shader(&mut g, GL_VERTEX_SHADER, vs);
    let f = shader(&mut g, GL_FRAGMENT_SHADER, fs);
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    varyings(&mut g, p, &["gl_Position"], GL_INTERLEAVED_ATTRIBS);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1));
    let (_, length, ..) = varying(&mut g, p, 0, 8);
    assert_eq!((get_error(&mut g), length), (GL_INVALID_OPERATION, -7));
    for pname in [GL_TRANSFORM_FEEDBACK_VARYINGS, GL_TRANSFORM_FEEDBACK_VARYING_MAX_LENGTH, GL_TRANSFORM_FEEDBACK_BUFFER_MODE] {
        assert_eq!(piv(&mut g, p, pname), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    for pname in [
        GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS,
        GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS,
        GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS,
    ] {
        assert!(get(&mut g, pname).is_none());
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    assert!(diags().is_empty());
}

#[test]
fn es3_contexts_report_the_limits_the_linker_checks() {
    // ES 3.0's minimums (Table 6.36), the linker's limits and the
    // renderer requirements one set of numbers.
    assert_eq!(check::MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS, limits::MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS);
    assert_eq!(check::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS, limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS);
    assert_eq!(check::MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS, limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS);
    let (mut g, _) = Gl::current_es3(4, 4);
    for (pname, value) in [
        (GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS, 64),
        (GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS, 4),
        (GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS, 4),
    ] {
        assert_eq!(ints(&mut g, pname), [value], "{pname:#x}");
        assert!(kgpu_stream::REQUIRED_LIMITS_ES3.iter().any(|l| l.pname == pname && l.value == value), "{pname:#x}");
    }
}

/// The `ProgramCreate` records sent since `from` log entries, flushing
/// first, and the staging copies uploaded since `reads`.
fn created_since(g: &mut Gl, from: usize, reads: usize) -> (Vec<ProgramCreate>, Vec<Vec<u8>>) {
    flush(g);
    let created = g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .filter_map(|c| match c {
            Command::ProgramCreate(p) => Some(p),
            _ => None,
        })
        .collect();
    (created, g.dev.reads()[reads..].to_vec())
}

#[test]
fn a_capturing_program_is_sent_with_its_emitted_varyings() {
    // The record names the varyings as the emitted vertex shader does, in
    // capture order, with the mode: WebGL 2 must have them before it
    // links.
    let (mut g, _) = Gl::current_es3(4, 4);
    flush(&mut g);
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    let (p, _) = program(&mut g);
    varyings(&mut g, p, &["v", "gl_Position", "f"], GL_SEPARATE_ATTRIBS);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1), "{}", log(&mut g, p));
    let (created, uploaded) = created_since(&mut g, from, reads);
    let [create] = created[..] else { panic!("one ProgramCreate: {created:?}") };
    assert_eq!((create.varyings, create.mode), (3, prog::SEPARATE_ATTRIBS));
    let table = &uploaded[create.interface as usize];
    let table = prog::Interface::parse(table, create.attributes, create.uniforms, create.varyings, create.blocks)
        .expect("a well-formed table");
    assert_eq!(table.varyings().collect::<Vec<_>>(), ["_kv", "_gXfbPosition", "_kf"]);
    // The emitted vertex shader declares those outputs.
    let vertex = String::from_utf8(uploaded[create.vertex as usize].clone()).unwrap();
    assert!(vertex.contains(" _kv;") && vertex.contains(" _kf;"), "{vertex}");
    // Interleaved is the other mode; a program capturing nothing is a
    // plain ProgramCreate, as an ES 2.0 context's always is.
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    varyings(&mut g, p, &["m"], GL_INTERLEAVED_ATTRIBS);
    link_program(&mut g, p);
    let (created, _) = created_since(&mut g, from, reads);
    assert_eq!(created.iter().map(|c| (c.varyings, c.mode)).collect::<Vec<_>>(), [(1, prog::INTERLEAVED_ATTRIBS)]);
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    unsafe { transform_feedback_varyings(&mut g, p, 0, core::ptr::null(), GL_SEPARATE_ATTRIBS) };
    link_program(&mut g, p);
    let (created, uploaded) = created_since(&mut g, from, reads);
    assert_eq!(created.iter().map(|c| (c.varyings, c.mode)).collect::<Vec<_>>(), [(0, 0)]);
    let (create, table) = (&created[0], &uploaded[created[0].interface as usize]);
    assert!(prog::Interface::parse(table, create.attributes, create.uniforms, 0, 0).is_some());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn deqp_lifetime_program_links() {
    // dEQP-GLES3.functional.lifetime lists its cases after linking a
    // program that captures gl_Position: the call must not abort, and
    // the link must succeed.
    let (mut g, _) = Gl::current_es3(4, 4);
    let vs = "#version 300 es\nin highp vec4 a_pos;\nvoid main() { gl_Position = a_pos; }\n";
    let fs = "#version 300 es\nlayout(location = 0) out mediump vec4 o_color;\nvoid main() { o_color = vec4(1.0); }\n";
    let v = shader(&mut g, GL_VERTEX_SHADER, vs);
    let f = shader(&mut g, GL_FRAGMENT_SHADER, fs);
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    varyings(&mut g, p, &["gl_Position"], GL_INTERLEAVED_ATTRIBS);
    link_program(&mut g, p);
    assert_eq!(piv(&mut g, p, GL_LINK_STATUS), Some(1), "{}", log(&mut g, p));
    assert_eq!(feedback_state(&mut g, p), [1, 12, GL_INTERLEAVED_ATTRIBS as GLint]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn es3_tokens_glgetprogramiv_does_not_answer_abort() {
    // An ES 3.0 token glGetProgramiv does not answer (every ES 3.0 pname
    // it is given is modeled, so a format stands in for one that is not):
    // an ES 3.0 context says it is not implemented instead of raising
    // GL_INVALID_ENUM, and an ES 2.0 one, which has no ES 3.0 tokens,
    // raises it.
    use super::es3::GL_RGBA32F;
    use std::sync::Mutex;
    let (g, _) = Gl::current_es3(4, 4);
    let shared = Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut g = &shared;
        let p = create_program(&mut g);
        get_program(&mut g, p, GL_RGBA32F)
    }));
    assert!(r.is_err(), "glGetProgramiv answered");
    let want = std::format!("kandelo-gl: OpenGL ES 3.0 enum {GL_RGBA32F:#06x} not implemented\n");
    assert_eq!(diags(), [want]);
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let p = create_program(&mut g);
    assert_eq!(get_program(&mut g, p, GL_RGBA32F), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert!(diags().is_empty());
}
