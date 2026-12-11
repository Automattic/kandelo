//! Uniforms over `FakeDevice` (OpenGL ES 2.0.25 §2.10.4, §2.10.5, §6.1.8;
//! slice 4b Task 3): the `glUniform*` errors, values kept by each
//! executable from zero at its link, `glGetUniform*` answered from the
//! model, and the uploads a draw sends for the locations that changed.

use super::tests::{Gl, diags};
use super::*;
use crate::gles::uniform::{getn_uniform_fv, getn_uniform_iv};
use crate::kgpu::Call;
use core::ffi::c_char;
use kgpu_stream::{UniformData, uni};
use std::ffi::CString;
use std::vec::Vec;

const VS: &str = "attribute vec4 pos;\nuniform mat4 mvp;\nuniform vec4 tint[3];\nuniform bool flag;\n\
                  uniform ivec2 iv;\nuniform vec4 big[8];\n\
                  void main() { gl_Position = mvp * pos + tint[0] + tint[1] + tint[2] + big[0] + big[7]\n\
                  + vec4(float(flag), vec2(iv), 0.0); }\n";
const FS: &str = "precision mediump float;\nuniform vec3 color;\nuniform sampler2D tex;\nuniform samplerCube cube;\n\
                  uniform float f;\nuniform bvec3 bv;\n\
                  void main() { gl_FragColor = vec4(color, f) * texture2D(tex, vec2(0.0))\n\
                  + textureCube(cube, vec3(0.0)) + vec4(bv, 1.0); }\n";
/// Links in the model only with a vertex shader of other varyings: a
/// relink that fails.
const UNDECLARED: &str = "precision mediump float;\nvarying vec4 never;\nvoid main() { gl_FragColor = never; }\n";

fn shader(g: &mut Gl, kind: GLenum, text: &str) -> GLuint {
    let s = create_shader(g, kind);
    let text = CString::new(text).unwrap();
    let ptr: *const c_char = text.as_ptr();
    unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
    compile_shader(g, s);
    s
}

/// A linked program of `VS` and `FS`, and its fragment shader.
fn program(g: &mut Gl) -> (GLuint, GLuint) {
    let v = shader(g, GL_VERTEX_SHADER, VS);
    let f = shader(g, GL_FRAGMENT_SHADER, FS);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(1));
    (p, f)
}

fn loc(g: &mut Gl, p: GLuint, name: &str) -> GLint {
    let name = CString::new(name).unwrap();
    let l = unsafe { get_uniform_location(g, p, name.as_ptr()) };
    assert!(l >= 0, "{name:?}");
    l
}

fn fv(g: &mut Gl, location: GLint, n: usize, values: &[f32]) {
    unsafe { uniform_fv(g, location, n, (values.len() / n) as GLsizei, values.as_ptr()) }
}

fn iv(g: &mut Gl, location: GLint, n: usize, values: &[i32]) {
    unsafe { uniform_iv(g, location, n, (values.len() / n) as GLsizei, values.as_ptr()) }
}

fn matrix(g: &mut Gl, location: GLint, n: usize, transpose: GLboolean, values: &[f32]) {
    unsafe { uniform_matrix_fv(g, location, n, (values.len() / (n * n)) as GLsizei, transpose, values.as_ptr()) }
}

/// `glGetUniformfv` into 16 slots prefilled with -7.
fn get_f(g: &mut Gl, p: GLuint, location: GLint) -> Vec<f32> {
    let mut out = [-7.0f32; 16];
    unsafe { get_uniform_fv(g, p, location, out.as_mut_ptr()) };
    out.to_vec()
}

/// `glGetUniformiv` into 16 slots prefilled with -7.
fn get_i(g: &mut Gl, p: GLuint, location: GLint) -> Vec<i32> {
    let mut out = [-7i32; 16];
    unsafe { get_uniform_iv(g, p, location, out.as_mut_ptr()) };
    out.to_vec()
}

/// `values` then -7 up to 16 slots: what a query that wrote `values` leaves.
fn wrote<T: Copy + From<i8>>(values: &[T]) -> Vec<T> {
    let mut out = values.to_vec();
    out.resize(16, T::from(-7));
    out
}

/// What a draw sends for the program and its uniforms, submitted: the
/// uploads alone.
fn draw(g: &mut Gl) -> Vec<UniformData> {
    flush(g);
    let from = g.dev.log().len();
    with_context(g, |c, dev| {
        c.sync_program(dev, "glDrawArrays");
        c.flush_uniforms(dev, "glDrawArrays").unwrap();
    })
    .unwrap();
    flush(g);
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .filter_map(|c| match c {
            Command::UniformData(u) => Some(u),
            _ => None,
        })
        .collect()
}

/// The executor name of the program's executable in use.
fn exec_name(g: &mut Gl) -> u32 {
    with_context(g, |c, _| c.gl.programs().executable_name()).unwrap()
}

/// An inline upload of `values` words.
fn inline(program: u32, location: GLint, count: u32, type_: GLenum, values: &[u32]) -> UniformData {
    let mut data = [0; uni::MAX_INLINE as usize];
    data[..values.len()].copy_from_slice(values);
    UniformData { program, location: location as u32, count, type_, src: uni::INLINE, data, src_offset: 0 }
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|v| v.to_bits()).collect()
}

#[test]
fn uniform_type_and_size_errors() {
    // §2.10.4: the command must match the uniform's size, and its type
    // unless the uniform is boolean; only Uniform1i{v} loads samplers;
    // count > 1 needs an array; INVALID_OPERATION, and no value changes.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    let [mvp, tint, flag, ivl, color, tex, f, bv] =
        ["mvp", "tint", "flag", "iv", "color", "tex", "f", "bv"].map(|n| loc(g, p, n));
    let ok = |g: &mut Gl| assert_eq!(get_error(g), GL_NO_ERROR);
    let op = |g: &mut Gl| assert_eq!(get_error(g), GL_INVALID_OPERATION);
    let value = |g: &mut Gl| assert_eq!(get_error(g), GL_INVALID_VALUE);
    fv(g, color, 3, &[1.0, 2.0, 3.0]);
    ok(g);
    // Size.
    for n in [1, 2, 4] {
        fv(g, color, n, &[9.0; 4][..n]);
        op(g);
    }
    // Type: ints into floats, floats into ints, either into a matrix.
    iv(g, color, 3, &[9; 3]);
    op(g);
    fv(g, ivl, 2, &[9.0; 2]);
    op(g);
    iv(g, ivl, 2, &[4, 5]);
    ok(g);
    fv(g, mvp, 4, &[9.0; 16]);
    op(g);
    matrix(g, color, 2, GL_FALSE, &[9.0; 4]);
    op(g);
    matrix(g, mvp, 3, GL_FALSE, &[9.0; 9]);
    op(g);
    matrix(g, mvp, 4, GL_FALSE, &[1.0; 16]);
    ok(g);
    // Booleans take either type, of their size.
    fv(g, flag, 1, &[0.5]);
    ok(g);
    iv(g, flag, 1, &[0]);
    ok(g);
    iv(g, flag, 2, &[1, 1]);
    op(g);
    fv(g, bv, 3, &[0.0, -0.0, 2.0]);
    ok(g);
    // Samplers: Uniform1i{v} only.
    fv(g, tex, 1, &[1.0]);
    op(g);
    matrix(g, tex, 2, GL_FALSE, &[1.0; 4]);
    op(g);
    iv(g, tex, 2, &[1, 1]);
    op(g);
    uniform_i(g, tex, 1, [3, 0, 0, 0]);
    ok(g);
    // count > 1 needs an array; past the array's end is ignored.
    fv(g, color, 3, &[9.0; 6]);
    op(g);
    fv(g, f, 1, &[9.0, 9.0]);
    op(g);
    fv(g, tint + 1, 4, &[5.0; 12]);
    ok(g);
    // Negative counts; transpose (checked first, as dEQP's negative case
    // at location 0 expects); NULL values with a count.
    unsafe { uniform_fv(g, color, 3, -1, [0.0f32; 3].as_ptr()) };
    value(g);
    matrix(g, mvp, 4, GL_TRUE, &[9.0; 16]);
    value(g);
    matrix(g, color, 2, GL_TRUE, &[9.0; 4]);
    value(g);
    unsafe { uniform_fv(g, color, 3, 1, core::ptr::null()) };
    value(g);
    unsafe { uniform_fv(g, color, 3, 0, core::ptr::null()) };
    ok(g);
    // A location the program does not have.
    for bad in [-2, 1 << 20, GLint::MIN] {
        fv(g, bad, 1, &[9.0]);
        op(g);
    }
    // None of the refused calls changed a value.
    assert_eq!(get_f(g, p, color), wrote(&[1.0, 2.0, 3.0]));
    assert_eq!(get_i(g, p, ivl), wrote(&[4, 5]));
    assert_eq!(get_f(g, p, mvp), wrote(&[1.0; 16]));
    assert_eq!(get_i(g, p, flag), wrote(&[0]));
    assert_eq!(get_i(g, p, bv), wrote(&[0, 0, 1]));
    assert_eq!(get_i(g, p, tex), wrote(&[3]));
    assert_eq!(get_f(g, p, tint), wrote(&[0.0; 4]));
    assert_eq!(get_f(g, p, tint + 2), wrote(&[5.0; 4]));
    // No program in use: every call is INVALID_OPERATION, -1 included.
    use_program(g, 0);
    fv(g, -1, 1, &[9.0]);
    op(g);
    uniform_f(g, color, 3, [9.0; 4]);
    op(g);
    assert!(diags().is_empty());
}

#[test]
fn location_minus_one_ignored() {
    // §2.10.4: location -1 is silently ignored, whatever the command.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    draw(g);
    uniform_f(g, -1, 4, [1.0; 4]);
    uniform_i(g, -1, 1, [99, 0, 0, 0]);
    fv(g, -1, 2, &[1.0; 6]);
    iv(g, -1, 3, &[1; 3]);
    matrix(g, -1, 3, GL_FALSE, &[1.0; 18]);
    assert_eq!(get_error(g), GL_NO_ERROR);
    assert_eq!(draw(g), [], "nothing changed, nothing sent");
    // A transpose or a negative count is still an error at -1.
    matrix(g, -1, 2, GL_TRUE, &[1.0; 4]);
    assert_eq!(get_error(g), GL_INVALID_VALUE);
    unsafe { uniform_fv(g, -1, 1, -1, [0.0f32].as_ptr()) };
    assert_eq!(get_error(g), GL_INVALID_VALUE);
}

#[test]
fn values_reset_on_link() {
    // §2.10.4: a successful link sets every active uniform to zero,
    // sampler units included.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    let [color, tex, tint] = ["color", "tex", "tint"].map(|n| loc(g, p, n));
    fv(g, color, 3, &[1.0, 2.0, 3.0]);
    uniform_i(g, tex, 1, [5, 0, 0, 0]);
    fv(g, tint, 4, &[1.0; 12]);
    link_program(g, p);
    assert_eq!(get_error(g), GL_NO_ERROR);
    assert_eq!(get_f(g, p, color), wrote(&[0.0; 3]));
    assert_eq!(get_i(g, p, tex), wrote(&[0]));
    for k in 0..3 {
        assert_eq!(get_f(g, p, tint + k), wrote(&[0.0; 4]));
    }
    // The new executable starts with nothing to upload: WebGL's program
    // starts at zero too.
    assert_eq!(draw(g), []);
}

#[test]
fn failed_relink_keeps_old_values() {
    // Review focus 3 (§2.10.3): a failed relink of the program in use
    // keeps the old executable and its uniform values in use; glUniform*
    // still sets them and the draw uploads them to that executable. The
    // program's own queries answer as unlinked.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, f) = program(g);
    use_program(g, p);
    let old = exec_name(g);
    let [color, fl] = ["color", "f"].map(|n| loc(g, p, n));
    fv(g, color, 3, &[1.0, 2.0, 3.0]);
    detach_shader(g, p, f);
    let undeclared = shader(g, GL_FRAGMENT_SHADER, UNDECLARED);
    attach_shader(g, p, undeclared);
    link_program(g, p);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(0));
    uniform_f(g, fl, 1, [5.0, 0.0, 0.0, 0.0]);
    assert_eq!(get_error(g), GL_NO_ERROR);
    assert_eq!(exec_name(g), old);
    assert_eq!(
        draw(g),
        [inline(old, color, 1, GL_FLOAT_VEC3, &bits(&[1.0, 2.0, 3.0])), inline(old, fl, 1, GL_FLOAT, &bits(&[5.0]))]
    );
    // §6.1.8: the program has not been linked successfully.
    let before = get_f(g, p, color);
    assert_eq!((get_error(g), before), (GL_INVALID_OPERATION, wrote::<f32>(&[])));
    // A good relink starts a new executable at zero.
    detach_shader(g, p, undeclared);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_ne!(exec_name(g), old);
    assert_eq!(get_f(g, p, color), wrote(&[0.0; 3]));
    assert!(diags().is_empty());
}

#[test]
fn get_uniform_round_trip() {
    // §6.1.8: the values of the uniform at a location, as many as its
    // type has; matrices column-major; one array element per location.
    // Conversions as §6.1.2: booleans are 0 or 1, ints become floats,
    // floats round to the nearest integer.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    let [mvp, tint, flag, ivl, color, f, bv] = ["mvp", "tint", "flag", "iv", "color", "f", "bv"].map(|n| loc(g, p, n));
    assert_eq!(loc(g, p, "tint[1]"), tint + 1);
    let m: Vec<f32> = (0..16).map(|i| i as f32 + 0.25).collect();
    matrix(g, mvp, 4, GL_FALSE, &m);
    fv(g, tint + 1, 4, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    uniform_i(g, flag, 1, [-3, 0, 0, 0]);
    uniform_i(g, ivl, 2, [-4, 7, 0, 0]);
    uniform_f(g, color, 3, [2.5, -2.5, 0.49, 0.0]);
    uniform_f(g, f, 1, [f32::MAX, 0.0, 0.0, 0.0]);
    uniform_f(g, bv, 3, [0.0, f32::NAN, -1.0, 0.0]);
    assert_eq!(get_error(g), GL_NO_ERROR);
    assert_eq!(get_f(g, p, mvp), m);
    assert_eq!(get_f(g, p, tint), wrote(&[0.0; 4]));
    assert_eq!(get_f(g, p, tint + 1), wrote(&[1.0, 2.0, 3.0, 4.0]));
    assert_eq!(get_f(g, p, tint + 2), wrote(&[5.0, 6.0, 7.0, 8.0]));
    assert_eq!((get_f(g, p, flag), get_i(g, p, flag)), (wrote(&[1.0]), wrote(&[1])));
    assert_eq!((get_f(g, p, ivl), get_i(g, p, ivl)), (wrote(&[-4.0, 7.0]), wrote(&[-4, 7])));
    assert_eq!(get_i(g, p, color), wrote(&[3, -3, 0]));
    assert_eq!(get_i(g, p, f), wrote(&[i32::MAX]));
    assert_eq!(get_f(g, p, bv), wrote(&[0.0, 1.0, 1.0]));
    assert_eq!(get_error(g), GL_NO_ERROR);
    // A program not in use answers too: its own executable's values.
    let (q, _) = program(g);
    let q_color = loc(g, q, "color");
    assert_eq!(get_f(g, q, q_color), wrote(&[0.0; 3]));
    // Errors write nothing.
    let v = shader(g, GL_VERTEX_SHADER, VS);
    let unlinked = create_program(g);
    for (program, location, error) in [
        (p, -1, GL_INVALID_OPERATION),
        (p, 1 << 20, GL_INVALID_OPERATION),
        (unlinked, 0, GL_INVALID_OPERATION),
        (v, 0, GL_INVALID_OPERATION),
        (0, 0, GL_INVALID_VALUE),
        (9999, 0, GL_INVALID_VALUE),
    ] {
        assert_eq!(get_f(g, program, location), wrote::<f32>(&[]), "{program} {location}");
        assert_eq!(get_error(g), error, "{program} {location}");
        assert_eq!(get_i(g, program, location), wrote::<i32>(&[]), "{program} {location}");
        assert_eq!(get_error(g), error, "{program} {location}");
    }
    // A NULL array the call would write (a Kandelo choice).
    unsafe { get_uniform_fv(g, p, color, core::ptr::null_mut()) };
    assert_eq!(get_error(g), GL_INVALID_VALUE);
}

#[test]
fn sampler_unit_range() {
    // A sampler's value selects a texture unit in [0,
    // MAX_COMBINED_TEXTURE_IMAGE_UNITS) (§2.10.4, "Samplers"). ES 2.0
    // states the range but no error; this driver refuses others with
    // INVALID_VALUE (as ES 3.0 §2.12.6 and WebGL do), changing nothing.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let units = state::TEXTURE_UNITS as i32;
    let fs = "precision mediump float;\nuniform sampler2D s[2];\nuniform samplerCube c;\n\
              void main() { gl_FragColor = texture2D(s[0], vec2(0.0)) + texture2D(s[1], vec2(0.0))\n\
              + textureCube(c, vec3(0.0)); }\n";
    let v = shader(g, GL_VERTEX_SHADER, "attribute vec4 pos;\nvoid main() { gl_Position = pos; }\n");
    let f = shader(g, GL_FRAGMENT_SHADER, fs);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    use_program(g, p);
    let [s, c] = ["s", "c"].map(|n| loc(g, p, n));
    uniform_i(g, s, 1, [units - 1, 0, 0, 0]);
    assert_eq!(get_error(g), GL_NO_ERROR);
    for bad in [units, -1, i32::MAX] {
        uniform_i(g, s, 1, [bad, 0, 0, 0]);
        assert_eq!(get_error(g), GL_INVALID_VALUE, "{bad}");
    }
    iv(g, s, 1, &[2, units]);
    assert_eq!(get_error(g), GL_INVALID_VALUE);
    assert_eq!((get_i(g, p, s), get_i(g, p, s + 1)), (wrote(&[units - 1]), wrote(&[0])), "no element changed");
    // §2.10.5: samplers of different types on one unit fail validation,
    // and a draw (Context::sampler_conflict) refuses them.
    let conflict = |g: &mut Gl| with_context(g, |c, _| c.gl.programs().sampler_conflict()).unwrap();
    let validated = |g: &mut Gl| {
        validate_program(g, p);
        get_program(g, p, GL_VALIDATE_STATUS).unwrap()
    };
    assert_eq!((conflict(g), validated(g)), (Some(0), 0), "s[1] and c share unit 0");
    iv(g, s, 1, &[1, 2]);
    assert_eq!((conflict(g), validated(g)), (None, 1));
    uniform_i(g, c, 1, [2, 0, 0, 0]);
    assert_eq!((conflict(g), validated(g)), (Some(2), 0));
    uniform_i(g, c, 1, [3, 0, 0, 0]);
    assert_eq!((conflict(g), validated(g)), (None, 1));
    assert!(diags().is_empty());
}

#[test]
fn dirty_uploads_only_changed_locations() {
    // The executable keeps a dirty set: a draw uploads each run of changed
    // locations of one uniform once, inline for at most 16 values, else
    // from a staging copy; then nothing until a value changes again.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    let exec = exec_name(g);
    let [mvp, tint, color, big, tex, flag] = ["mvp", "tint", "color", "big", "tex", "flag"].map(|n| loc(g, p, n));
    assert_eq!(draw(g), []);
    fv(g, color, 3, &[1.0, 2.0, 3.0]);
    fv(g, tint + 1, 4, &[4.0; 4]);
    uniform_i(g, tex, 1, [7, 0, 0, 0]);
    uniform_f(g, flag, 1, [0.5, 0.0, 0.0, 0.0]);
    assert_eq!(
        draw(g).tap_sort(),
        vec![
            inline(exec, tint + 1, 1, GL_FLOAT_VEC4, &bits(&[4.0; 4])),
            inline(exec, flag, 1, GL_BOOL, &[1]),
            inline(exec, color, 1, GL_FLOAT_VEC3, &bits(&[1.0, 2.0, 3.0])),
            inline(exec, tex, 1, GL_SAMPLER_2D, &[7]),
        ]
        .tap_sort()
    );
    assert_eq!(draw(g), [], "nothing changed since");
    // A run of elements is one upload; a matrix is 16 values inline.
    fv(g, tint, 4, &[1.0; 12]);
    matrix(g, mvp, 4, GL_FALSE, &[2.0; 16]);
    assert_eq!(
        draw(g).tap_sort(),
        vec![inline(exec, mvp, 1, GL_FLOAT_MAT4, &bits(&[2.0; 16])), inline(exec, tint, 3, GL_FLOAT_VEC4, &bits(&[1.0; 12]))]
            .tap_sort()
    );
    // 32 values: from a staging copy, the buffer the record names.
    let values: Vec<f32> = (0..32).map(|i| i as f32).collect();
    flush(g);
    let reads = g.dev.reads().len();
    fv(g, big, 4, &values);
    let sent = draw(g);
    let [upload] = sent[..] else { panic!("{sent:?}") };
    assert_eq!((upload.program, upload.location, upload.count, upload.type_), (exec, big as u32, 8, GL_FLOAT_VEC4));
    assert_ne!(upload.src, uni::INLINE);
    assert_eq!(upload.data, [0; 16]);
    let staged = &g.dev.reads()[reads..];
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0], bits(&values).iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
    // Another executable's changes wait for its own draw.
    let (q, _) = program(g);
    use_program(g, q);
    let q_exec = exec_name(g);
    let q_color = loc(g, q, "color");
    fv(g, q_color, 3, &[6.0; 3]);
    use_program(g, p);
    fv(g, color, 3, &[8.0; 3]);
    assert_eq!(draw(g), [inline(exec, color, 1, GL_FLOAT_VEC3, &bits(&[8.0; 3]))]);
    use_program(g, q);
    assert_eq!(draw(g), [inline(q_exec, q_color, 1, GL_FLOAT_VEC3, &bits(&[6.0; 3]))]);
    assert!(diags().is_empty());
}

#[test]
fn uniform_queries_make_no_device_calls() {
    // Setting values only changes the model; queries answer from it. Only
    // a draw sends uploads.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    flush(g);
    let calls = g.dev.calls();
    let [color, tex, mvp] = ["color", "tex", "mvp"].map(|n| loc(g, p, n));
    for _ in 0..1000 {
        fv(g, color, 3, &[1.0; 3]);
        uniform_i(g, tex, 1, [2, 0, 0, 0]);
        matrix(g, mvp, 4, GL_FALSE, &[1.0; 16]);
    }
    let _ = (get_f(g, p, color), get_i(g, p, tex), get_f(g, p, mvp));
    fv(g, -2, 1, &[1.0]);
    let _ = get_error(g);
    assert_eq!(g.dev.calls(), calls);
}

/// Sorts uploads by location, so a test does not pin the order a draw
/// visits uniforms in.
trait TapSort {
    fn tap_sort(self) -> Self;
}

impl TapSort for Vec<UniformData> {
    fn tap_sort(mut self) -> Self {
        self.sort_by_key(|u| u.location);
        self
    }
}

#[test]
fn getn_uniform_bounds_buf_size() {
    // EXT_robustness: glGetnUniform{f,i}vEXT write the values
    // glGetUniform{f,i}v would, when they fit `bufSize` bytes; a short or
    // negative size is GL_INVALID_OPERATION and writes nothing.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    let [color, ivl] = ["color", "iv"].map(|n| loc(g, p, n));
    uniform_f(g, color, 3, [2.5, -2.5, 0.49, 0.0]);
    uniform_i(g, ivl, 2, [-4, 7, 0, 0]);
    let getn_f = |g: &mut Gl, location: GLint, size: GLsizei| {
        let mut out = [-7.0f32; 16];
        unsafe { getn_uniform_fv(g, p, location, size, out.as_mut_ptr()) };
        (out.to_vec(), get_error(g))
    };
    let getn_i = |g: &mut Gl, location: GLint, size: GLsizei| {
        let mut out = [-7i32; 16];
        unsafe { getn_uniform_iv(g, p, location, size, out.as_mut_ptr()) };
        (out.to_vec(), get_error(g))
    };
    // Exactly enough, and more: the unbounded query's values and
    // conversions.
    for size in [12, 64] {
        assert_eq!(getn_f(g, color, size), (get_f(g, p, color), GL_NO_ERROR));
        assert_eq!(getn_i(g, color, size), (wrote(&[3, -3, 0]), GL_NO_ERROR));
    }
    assert_eq!(getn_i(g, ivl, 8), (get_i(g, p, ivl), GL_NO_ERROR));
    assert_eq!(getn_f(g, ivl, 8), (wrote(&[-4.0, 7.0]), GL_NO_ERROR));
    // Short by one component, zero, and negative.
    for size in [8, 0, -1, -12] {
        assert_eq!(getn_f(g, color, size), (wrote::<f32>(&[]), GL_INVALID_OPERATION), "{size}");
        assert_eq!(getn_i(g, color, size), (wrote::<i32>(&[]), GL_INVALID_OPERATION), "{size}");
    }
    assert_eq!(getn_i(g, ivl, 7), (wrote::<i32>(&[]), GL_INVALID_OPERATION));
}

const VS_300: &str = "#version 300 es\nin vec4 pos;\nuniform uvec2 u;\nuniform uint us[2];\nuniform mat2x3 m;\n\
                      uniform mat4x3 wide;\nuniform mat3 sq;\nuniform bool flag;\n\
                      void main() { gl_Position = pos + vec4(vec2(u) + vec2(float(us[1])), 0.0, 0.0)\n\
                      + vec4(m * vec2(1.0) + wide * vec4(1.0) + sq * vec3(float(flag)), 0.0); }\n";
const FS_300: &str = "#version 300 es\nprecision mediump float;\nout vec4 color;\nvoid main() { color = vec4(1.0); }\n";

/// A linked GLSL ES 3.00 program on an ES 3.0 context, in use.
fn program_300(g: &mut Gl) -> GLuint {
    let v = shader(g, GL_VERTEX_SHADER, VS_300);
    let f = shader(g, GL_FRAGMENT_SHADER, FS_300);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(1), "{}", program_log(g, p));
    use_program(g, p);
    p
}

fn program_log(g: &mut Gl, p: GLuint) -> String {
    let mut buf = [0u8; 4096];
    let mut len = 0;
    unsafe { get_program_info_log(g, p, buf.len() as GLsizei, &mut len, buf.as_mut_ptr().cast()) };
    String::from_utf8_lossy(&buf[..len as usize]).into_owned()
}

fn uiv(g: &mut Gl, location: GLint, n: usize, values: &[u32]) {
    unsafe { uniform_uiv(g, location, n, (values.len() / n) as GLsizei, values.as_ptr()) }
}

fn matrix_nm(g: &mut Gl, location: GLint, (columns, rows): (u32, u32), transpose: GLboolean, values: &[f32]) {
    let count = (values.len() / (columns * rows) as usize) as GLsizei;
    unsafe { uniform_matrix_nm_fv(g, location, columns, rows, count, transpose, values.as_ptr()) }
}

/// `glGetUniformuiv` into 16 slots prefilled with 7.
fn get_u(g: &mut Gl, p: GLuint, location: GLint) -> Vec<u32> {
    let mut out = [7u32; 16];
    unsafe { get_uniform_uiv(g, p, location, out.as_mut_ptr()) };
    out.to_vec()
}

#[test]
fn es3_unsigned_and_non_square_uniforms() {
    // ES 3.0 §2.12.6: the unsigned commands load uint uniforms and
    // booleans, each matrix shape has its own command, and a transposed
    // matrix's values come row by row; §6.1.12 converts on query.
    let (mut g, _) = Gl::current_es3(4, 4);
    let g = &mut g;
    let p = program_300(g);
    let (u, us1, m, wide, sq, flag) =
        (loc(g, p, "u"), loc(g, p, "us[1]"), loc(g, p, "m"), loc(g, p, "wide"), loc(g, p, "sq"), loc(g, p, "flag"));

    uniform_ui(g, u, 2, [7, u32::MAX, 0, 0]);
    uiv(g, us1, 1, &[42]);
    uniform_ui(g, flag, 1, [9, 0, 0, 0]);
    assert_eq!(get_error(g), GL_NO_ERROR);
    let mut want = [7u32; 16];
    want[..2].copy_from_slice(&[7, u32::MAX]);
    assert_eq!(get_u(g, p, u), want);
    // An unsigned value past the largest int clamps to it in an int query.
    assert_eq!(get_i(g, p, u)[..2], [7, i32::MAX]);
    assert_eq!(get_f(g, p, u)[..2], [7.0, u32::MAX as f32]);
    assert_eq!(get_u(g, p, us1)[0], 42);
    assert_eq!(get_i(g, p, flag)[0], 1);

    // mat2x3: two columns of three. Untransposed, the values are the
    // columns; transposed, the rows.
    let columns = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    matrix_nm(g, m, (2, 3), GL_FALSE, &columns);
    assert_eq!(get_f(g, p, m)[..6], columns);
    matrix_nm(g, m, (2, 3), GL_TRUE, &[1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
    assert_eq!(get_f(g, p, m)[..6], columns);
    // A square matrix takes a transpose on an ES 3.0 context.
    matrix(g, sq, 3, GL_TRUE, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
    assert_eq!(get_f(g, p, sq)[..9], [1.0, 4.0, 7.0, 2.0, 5.0, 8.0, 3.0, 6.0, 9.0]);
    // A negative or fractional float clamps and rounds in an unsigned query.
    matrix_nm(g, m, (2, 3), GL_FALSE, &[-3.0, 2.5, 2.4, f32::NAN, 1e20, 0.0]);
    assert_eq!(get_u(g, p, m)[..6], [0, 3, 2, 0, u32::MAX, 0]);
    assert_eq!(get_error(g), GL_NO_ERROR);

    // Another shape, another type, or a sampler-less int is refused, and
    // nothing changes.
    let wide_before = get_f(g, p, wide);
    for refused in [
        &mut |g: &mut Gl| matrix_nm(g, wide, (3, 4), GL_FALSE, &[0.0; 12]),
        &mut |g: &mut Gl| matrix(g, wide, 4, GL_FALSE, &[0.0; 16]),
        &mut |g: &mut Gl| uniform_i(g, u, 2, [1, 2, 0, 0]),
        &mut |g: &mut Gl| uniform_f(g, u, 2, [1.0, 2.0, 0.0, 0.0]),
        &mut |g: &mut Gl| uniform_ui(g, u, 1, [1, 0, 0, 0]),
        &mut |g: &mut Gl| uiv(g, u, 2, &[1, 2, 3, 4]),
    ] as [&mut dyn FnMut(&mut Gl); 6]
    {
        refused(g);
        assert_eq!(get_error(g), GL_INVALID_OPERATION);
    }
    assert_eq!(get_f(g, p, wide), wide_before);
    assert_eq!(get_u(g, p, u)[..2], [7, u32::MAX]);

    // A draw uploads them with their stream types.
    let name = exec_name(g);
    let uploads = draw(g);
    for (location, type_) in [(u, uni::UNSIGNED_INT_VEC2), (m, uni::FLOAT_MAT2x3), (sq, uni::FLOAT_MAT3)] {
        assert!(
            uploads.iter().any(|d| d.program == name && d.location == location as u32 && d.type_ == type_),
            "no {type_:#x} upload at {location}: {uploads:?}"
        );
    }
}

#[test]
fn es3_uniform_commands_on_an_es2_context() {
    // ES 2.0 has neither the commands nor transposed matrices.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _) = program(g);
    use_program(g, p);
    let mvp = loc(g, p, "mvp");
    uniform_ui(g, mvp, 1, [1, 0, 0, 0]);
    assert_eq!(get_error(g), GL_INVALID_OPERATION);
    matrix_nm(g, mvp, (2, 3), GL_FALSE, &[0.0; 6]);
    assert_eq!(get_error(g), GL_INVALID_OPERATION);
    let mut out = [7u32; 16];
    unsafe { get_uniform_uiv(g, p, mvp, out.as_mut_ptr()) };
    assert_eq!((get_error(g), out[0]), (GL_INVALID_OPERATION, 7));
    matrix(g, mvp, 4, GL_TRUE, &[0.0; 16]);
    assert_eq!(get_error(g), GL_INVALID_VALUE);
    assert_eq!(unsafe { get_frag_data_location(g, p, c"gl_FragColor".as_ptr()) }, -1);
    assert_eq!(get_error(g), GL_INVALID_OPERATION);
}

#[test]
fn frag_data_locations() {
    // ES 3.0 §3.9.2.3: an active output's location; -1 for any other
    // name; an error for a program that did not link.
    let (mut g, _) = Gl::current_es3(4, 4);
    let g = &mut g;
    let p = program_300(g);
    let at = |g: &mut Gl, p, name: &core::ffi::CStr| unsafe { get_frag_data_location(g, p, name.as_ptr()) };
    assert_eq!(at(g, p, c"color"), 0);
    assert_eq!(at(g, p, c"color[0]"), -1, "not an array");
    assert_eq!(at(g, p, c"colour"), -1);
    assert_eq!(unsafe { get_frag_data_location(g, p, core::ptr::null()) }, -1);
    assert_eq!(get_error(g), GL_NO_ERROR);

    let unlinked = create_program(g);
    assert_eq!(at(g, unlinked, c"color"), -1);
    assert_eq!(get_error(g), GL_INVALID_OPERATION);
    assert_eq!(at(g, unlinked + 100, c"color"), -1);
    assert_eq!(get_error(g), GL_INVALID_VALUE);
}

#[test]
fn es3_sampler_uniforms() {
    // ES 3.0.6 Table 2.10's sampler types link, glGetActiveUniform names
    // them, and each takes a unit through glUniform1i{v} alone (§2.12.6).
    const SAMPLERS: [(&str, &str, GLenum); 13] = [
        ("sampler3D", "vec3(0.5)", uni::SAMPLER_3D),
        ("sampler2DShadow", "vec3(0.5)", uni::SAMPLER_2D_SHADOW),
        ("samplerCubeShadow", "vec4(0.5)", uni::SAMPLER_CUBE_SHADOW),
        ("sampler2DArray", "vec3(0.5)", uni::SAMPLER_2D_ARRAY),
        ("sampler2DArrayShadow", "vec4(0.5)", uni::SAMPLER_2D_ARRAY_SHADOW),
        ("isampler2D", "vec2(0.5)", uni::INT_SAMPLER_2D),
        ("isampler3D", "vec3(0.5)", uni::INT_SAMPLER_3D),
        ("isamplerCube", "vec3(0.5)", uni::INT_SAMPLER_CUBE),
        ("isampler2DArray", "vec3(0.5)", uni::INT_SAMPLER_2D_ARRAY),
        ("usampler2D", "vec2(0.5)", uni::UNSIGNED_INT_SAMPLER_2D),
        ("usampler3D", "vec3(0.5)", uni::UNSIGNED_INT_SAMPLER_3D),
        ("usamplerCube", "vec3(0.5)", uni::UNSIGNED_INT_SAMPLER_CUBE),
        ("usampler2DArray", "vec3(0.5)", uni::UNSIGNED_INT_SAMPLER_2D_ARRAY),
    ];
    let (mut g, _) = Gl::current_es3(4, 4);
    let g = &mut g;
    let mut fs = String::from("#version 300 es\nprecision mediump float;\nout vec4 color;\n");
    for (i, (ty, _, _)) in SAMPLERS.iter().enumerate() {
        fs += &std::format!("uniform lowp {ty} s{i};\n");
    }
    fs += "void main() { color = vec4(0.0)";
    for (i, (_, coord, _)) in SAMPLERS.iter().enumerate() {
        fs += &std::format!(" + vec4(texture(s{i}, {coord}))");
    }
    fs += "; }\n";
    let v = shader(g, GL_VERTEX_SHADER, "#version 300 es\nin vec4 pos;\nvoid main() { gl_Position = pos; }\n");
    let f = shader(g, GL_FRAGMENT_SHADER, &fs);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(1), "{}", program_log(g, p));
    use_program(g, p);

    let mut seen = Vec::new();
    for index in 0..SAMPLERS.len() as GLuint {
        let (mut name, mut len, mut size, mut ty) = ([0u8; 16], 0, 0, 0);
        unsafe { get_active_uniform(g, p, index, 16, &mut len, &mut size, &mut ty, name.as_mut_ptr().cast()) };
        seen.push((String::from_utf8_lossy(&name[..len as usize]).into_owned(), size, ty));
    }
    for (i, (_, _, ty)) in SAMPLERS.iter().enumerate() {
        assert!(seen.contains(&(std::format!("s{i}"), 1, *ty)), "s{i} {ty:#x}: {seen:?}");
        let l = loc(g, p, &std::format!("s{i}"));
        uniform_i(g, l, 1, [i as GLint + 1, 0, 0, 0]);
        iv(g, l, 1, &[i as GLint + 2]);
        assert_eq!(get_error(g), GL_NO_ERROR);
        assert_eq!(get_i(g, p, l)[0], i as GLint + 2);
        // No other command loads a sampler, and a unit is below the
        // combined unit count.
        uniform_f(g, l, 1, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(get_error(g), GL_INVALID_OPERATION);
        uniform_ui(g, l, 1, [1, 0, 0, 0]);
        assert_eq!(get_error(g), GL_INVALID_OPERATION);
        uniform_i(g, l, 1, [-1, 0, 0, 0]);
        assert_eq!(get_error(g), GL_INVALID_VALUE);
        assert_eq!(get_i(g, p, l)[0], i as GLint + 2);
    }
}
