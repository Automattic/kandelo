//! Integer attributes and instanced draws over `FakeDevice` (OpenGL ES
//! 3.0.6 §2.8-2.9.3): the entry points' errors, an ES 2.0 context's
//! refusal of them, the records a draw sends only when they change, the
//! elements an array with a divisor stages and must hold, the draw a kind
//! mismatch skips, and the state each vertex array object keeps.

use super::draw::{draw_arrays, draw_arrays_instanced, draw_elements, draw_elements_instanced};
use super::draw_tests::{GL_TRIANGLES_MODE, array_buffer, attrib, element_buffer, floats, program, sent_since};
use super::es3::{GL_VERTEX_ATTRIB_ARRAY_DIVISOR, GL_VERTEX_ATTRIB_ARRAY_INTEGER};
use super::state::{MAX_VERTEX_ATTRIBS, ValueKind};
use super::tests::{Gl, diags};
use super::*;
use core::ffi::c_char;
use kgpu_stream::{AttribIPointer, AttribPointer, buf, vtx};
use std::ffi::CString;
use std::vec::Vec;

/// The first attribute index past the limit.
const MAX: GLuint = MAX_VERTEX_ATTRIBS as GLuint;

/// Reads `a_pos` (location 0) as floats, `a_i` (1) as signed and `a_u`
/// (2) as unsigned integers, and `gl_InstanceID`.
const VS: &str = "#version 300 es\nin vec4 a_pos;\nin ivec4 a_i;\nin uvec2 a_u;\n\
                  void main() { gl_Position = a_pos + vec4(a_i) + vec4(vec2(a_u), float(gl_InstanceID), 0.0); }\n";
const FS: &str = "#version 300 es\nprecision mediump float;\nout vec4 color;\nvoid main() { color = vec4(1.0); }\n";

/// An ES 3.0 context with the `VS` program current, flushed.
fn es3_program() -> Gl {
    let (mut g, _) = Gl::current_es3(4, 4);
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(&mut g, GL_VERTEX_SHADER, VS), shader(&mut g, GL_FRAGMENT_SHADER, FS));
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    for (i, name) in ["a_pos", "a_i", "a_u"].iter().enumerate() {
        let name = CString::new(*name).unwrap();
        unsafe { bind_attrib_location(&mut g, p, i as GLuint, name.as_ptr()) };
    }
    link_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(1));
    use_program(&mut g, p);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    g
}

/// Buffer `name`'s executor buffer.
fn exec(g: &mut Gl, name: GLuint) -> u32 {
    with_context(g, |c, _| c.gl.buffer(name).exec().expect("a store")).unwrap()
}

fn enable(g: &mut Gl, index: GLuint, on: bool) {
    state(g, |s| s.enable_vertex_attrib_array(index, on)).unwrap();
}

/// `glGetVertexAttribiv` of attribute `index`, `None` after an error.
fn attr(g: &mut Gl, index: GLuint, pname: GLenum) -> Option<i32> {
    state(g, |s| s.vertex_attrib_query(index, pname)).flatten().map(|v| v.integers().0[0])
}

fn gen_array(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_vertex_arrays(g, 1, &mut name) };
    name
}

/// A signed integer array at location 1 of four BYTEs a vertex, and an
/// unsigned one at location 2 of two UNSIGNED_SHORTs, each from its own
/// buffer of `vertices` vertices; location 0 reads a float buffer of as
/// many. The executor buffers, in that order.
fn integer_arrays(g: &mut Gl, vertices: usize) -> [u32; 3] {
    let pos = array_buffer(g, &floats(&std::vec![0.0; 4 * vertices]));
    state(g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    let i = array_buffer(g, &std::vec![0; 4 * vertices]);
    vertex_attrib_i_pointer(g, 1, 4, GL_BYTE, 0, 0);
    let u = array_buffer(g, &std::vec![0; 4 * vertices]);
    vertex_attrib_i_pointer(g, 2, 2, GL_UNSIGNED_SHORT, 0, 0);
    for index in 0..3 {
        enable(g, index, true);
    }
    assert_eq!(get_error(g), GL_NO_ERROR);
    [exec(g, pos), exec(g, i), exec(g, u)]
}

fn int_pointer(index: u32, buffer: u32, size: i32, type_: u32, stride: i32, offset: u32) -> Command {
    Command::AttribIPointer(AttribIPointer { index, buffer, size, type_, stride, offset })
}

/// The draws in `commands`.
fn draws(commands: &[Command]) -> Vec<Command> {
    commands
        .iter()
        .filter(|c| {
            matches!(
                c,
                Command::Draw { .. }
                    | Command::DrawIndexed { .. }
                    | Command::DrawInstanced { .. }
                    | Command::DrawIndexedInstanced { .. }
            )
        })
        .copied()
        .collect()
}

/// Whether `command` is a record a version 23 stream cannot carry.
fn needs_version_24(command: &Command) -> bool {
    matches!(
        command,
        Command::AttribPointer(AttribPointer { type_: vtx::INT | vtx::UNSIGNED_INT | vtx::HALF_FLOAT, .. })
            | Command::AttribPointer(AttribPointer { type_: vtx::INT_2_10_10_10_REV | vtx::UNSIGNED_INT_2_10_10_10_REV, .. })
            | Command::AttribIPointer(_)
            | Command::AttribCurrentI { .. }
            | Command::AttribDivisor { .. }
            | Command::DrawInstanced { .. }
            | Command::DrawIndexedInstanced { .. }
    )
}

#[test]
fn an_es2_context_refuses_the_es3_entry_points() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    array_buffer(&mut g, &floats(&[0.0; 12]));
    state(&mut g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    enable(&mut g, 0, true);
    let from = g.dev.log().len();
    let four = [1u32, 2, 3, 4];
    let calls: [(&str, &dyn Fn(&mut Gl)); 8] = [
        ("glVertexAttribIPointer", &|g| vertex_attrib_i_pointer(g, 0, 4, GL_BYTE, 0, 0)),
        ("glVertexAttribI4i", &|g| vertex_attrib_i(g, 1, ValueKind::Int, four)),
        ("glVertexAttribI4uiv", &|g| unsafe { vertex_attrib_i_v(g, 1, ValueKind::Uint, four.as_ptr()) }),
        ("glVertexAttribDivisor", &|g| vertex_attrib_divisor(g, 0, 1)),
        ("glGetVertexAttribIiv", &|g| assert_eq!(get_vertex_attrib_i(g, 0, GL_CURRENT_VERTEX_ATTRIB), None)),
        ("glDrawArraysInstanced", &|g| draw_arrays_instanced(g, GL_TRIANGLES_MODE, 0, 3, 2)),
        ("glDrawElementsInstanced", &|g| unsafe {
            draw_elements_instanced(g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, [0u8, 1, 2].as_ptr().cast(), 2)
        }),
        // A negative instance count is refused as ES 2.0 has no such call,
        // before the count is looked at.
        ("glDrawArraysInstanced(-1)", &|g| draw_arrays_instanced(g, GL_TRIANGLES_MODE, 0, 3, -1)),
    ];
    for (name, call) in calls {
        call(&mut g);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{name}");
    }
    // The ES 3.0 attribute state is no ES 2.0 query.
    for pname in [GL_VERTEX_ATTRIB_ARRAY_INTEGER, GL_VERTEX_ATTRIB_ARRAY_DIVISOR] {
        assert_eq!(attr(&mut g, 0, pname), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    }
    // Nothing changed: the float array, its enable and the current values
    // stay as they were, and an ES 2.0 draw sends no version 24 record.
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_TYPE), Some(GL_FLOAT as i32));
    assert_eq!(state(&mut g, |s| s.attrib(1).current.floats()).unwrap(), [0.0, 0.0, 0.0, 1.0]);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(matches!(draws(&sent)[..], [Command::Draw { count: 3, .. }]), "{sent:?}");
    assert!(!sent.iter().any(needs_version_24), "{sent:?}");
    assert!(diags().is_empty());
}

#[test]
fn es3_float_array_types() {
    // ES 3.0.6 §2.9's float array types: a packed one only of size 4, and
    // each read in place from a buffer, a packed vertex being one 4-byte
    // word; an ES 2.0 context knows none of them.
    use super::es3::{GL_HALF_FLOAT, GL_INT_2_10_10_10_REV, GL_UNSIGNED_INT_2_10_10_10_REV};
    let mut g = es3_program();
    let buffer = array_buffer(&mut g, &[0; 64]);
    vertex_attrib_i(&mut g, 1, ValueKind::Int, [0; 4]);
    vertex_attrib_i(&mut g, 2, ValueKind::Uint, [0; 4]);
    for type_ in [GL_INT_2_10_10_10_REV, GL_UNSIGNED_INT_2_10_10_10_REV] {
        vertex_attrib_pointer(&mut g, 0, 3, type_, true, 0, 0);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{type_:#x}");
        assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_TYPE), Some(GL_FLOAT as i32));
    }
    enable(&mut g, 0, true);
    let exec_buffer = exec(&mut g, buffer);
    let cases = [
        (GL_INT, 4, 16),
        (GL_UNSIGNED_INT, 2, 8),
        (GL_HALF_FLOAT, 3, 6),
        (GL_INT_2_10_10_10_REV, 4, 4),
        (GL_UNSIGNED_INT_2_10_10_10_REV, 4, 4),
    ];
    for (type_, size, stride) in cases {
        vertex_attrib_pointer(&mut g, 0, size, type_, true, 0, 0);
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{type_:#x}");
        assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_TYPE), Some(type_ as i32));
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        let sent = sent_since(&mut g, from);
        let pointer = AttribPointer { index: 0, buffer: exec_buffer, size, type_, normalized: true, stride, offset: 0 };
        assert!(sent.contains(&Command::AttribPointer(pointer)), "{type_:#x}: {sent:?}");
        assert!(matches!(draws(&sent)[..], [Command::Draw { count: 3, .. }]), "{sent:?}");
    }
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    array_buffer(&mut g2, &[0; 64]);
    for type_ in [GL_INT, GL_UNSIGNED_INT, GL_HALF_FLOAT, GL_INT_2_10_10_10_REV] {
        vertex_attrib_pointer(&mut g2, 0, 4, type_, false, 0, 0);
        assert_eq!(get_error(&mut g2), GL_INVALID_ENUM, "{type_:#x}");
    }
    assert!(diags().is_empty());
}

#[test]
fn integer_pointer_and_divisor_errors() {
    let mut g = es3_program();
    let buffer = array_buffer(&mut g, &[0; 64]);
    let cases: [(&str, &dyn Fn(&mut Gl), GLenum); 9] = [
        // The float, fixed and packed types are no integer types.
        ("FLOAT", &|g| vertex_attrib_i_pointer(g, 1, 4, GL_FLOAT, 0, 0), GL_INVALID_ENUM),
        ("FIXED", &|g| vertex_attrib_i_pointer(g, 1, 4, GL_FIXED, 0, 0), GL_INVALID_ENUM),
        ("0x1234", &|g| vertex_attrib_i_pointer(g, 1, 4, 0x1234, 0, 0), GL_INVALID_ENUM),
        ("size 0", &|g| vertex_attrib_i_pointer(g, 1, 0, GL_INT, 0, 0), GL_INVALID_VALUE),
        ("size 5", &|g| vertex_attrib_i_pointer(g, 1, 5, GL_INT, 0, 0), GL_INVALID_VALUE),
        ("stride -1", &|g| vertex_attrib_i_pointer(g, 1, 4, GL_INT, -1, 0), GL_INVALID_VALUE),
        ("index MAX", &|g| vertex_attrib_i_pointer(g, MAX, 4, GL_INT, 0, 0), GL_INVALID_VALUE),
        ("divisor index MAX", &|g| vertex_attrib_divisor(g, MAX, 1), GL_INVALID_VALUE),
        ("I4i index MAX", &|g| vertex_attrib_i(g, MAX, ValueKind::Int, [0; 4]), GL_INVALID_VALUE),
    ];
    for (name, call, error) in cases {
        call(&mut g);
        assert_eq!(get_error(&mut g), error, "{name}");
        assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_INTEGER), Some(0), "{name} changed nothing");
    }
    unsafe { vertex_attrib_i_v(&mut g, 1, ValueKind::Int, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // §2.9.6: in an object other than the default, an array is in a
    // buffer; a client pointer is GL_INVALID_OPERATION, an offset of 0
    // with no buffer bound is not.
    let array = gen_array(&mut g);
    bind_vertex_array(&mut g, array);
    state(&mut g, |s| s.bind_buffer(GL_ARRAY_BUFFER, 0)).unwrap();
    vertex_attrib_i_pointer(&mut g, 1, 4, GL_INT, 0, 16);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    vertex_attrib_i_pointer(&mut g, 1, 4, GL_INT, 0, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    state(&mut g, |s| s.bind_buffer(GL_ARRAY_BUFFER, buffer)).unwrap();
    vertex_attrib_i_pointer(&mut g, 1, 4, GL_UNSIGNED_INT, 16, 16);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Every integer type, every size; a divisor of any value.
    for type_ in [GL_BYTE, GL_UNSIGNED_BYTE, GL_SHORT, GL_UNSIGNED_SHORT, GL_INT, GL_UNSIGNED_INT] {
        for size in 1..=4 {
            vertex_attrib_i_pointer(&mut g, 1, size, type_, 0, 0);
            assert_eq!(get_error(&mut g), GL_NO_ERROR, "{type_:#x} x{size}");
        }
    }
    vertex_attrib_divisor(&mut g, 1, u32::MAX);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn integer_attribute_queries() {
    let mut g = es3_program();
    array_buffer(&mut g, &[0; 64]);
    // A float array is no integer array; an integer one is, until a
    // float pointer replaces it.
    state(&mut g, |s| s.vertex_attrib_pointer(1, 4, GL_SHORT, false, 0, 0)).unwrap();
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_INTEGER), Some(0));
    vertex_attrib_i_pointer(&mut g, 1, 3, GL_SHORT, 8, 4);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_INTEGER), Some(1));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_SIZE), Some(3));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_STRIDE), Some(8));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_TYPE), Some(GL_SHORT as i32));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_NORMALIZED), Some(0));
    state(&mut g, |s| s.vertex_attrib_pointer(1, 4, GL_SHORT, true, 0, 0)).unwrap();
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_INTEGER), Some(0));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(0));
    vertex_attrib_divisor(&mut g, 1, 3);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(3));
    assert_eq!(get_vertex_attrib_i(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(([3, 0, 0, 0], 1)));
    // glGetVertexAttribIuiv keeps a divisor's full range.
    vertex_attrib_divisor(&mut g, 1, u32::MAX);
    assert_eq!(get_vertex_attrib_i(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(([u32::MAX, 0, 0, 0], 1)));
    // Current values: integers read back as set, and as floats by value.
    let negative = [-2i32 as u32, 5, 0, 7];
    vertex_attrib_i(&mut g, 2, ValueKind::Int, negative);
    assert_eq!(get_vertex_attrib_i(&mut g, 2, GL_CURRENT_VERTEX_ATTRIB), Some((negative, 4)));
    let current =
        |g: &mut Gl, index| state(g, |s| s.vertex_attrib_query(index, GL_CURRENT_VERTEX_ATTRIB)).flatten().unwrap();
    let (v, n) = current(&mut g, 2).floats();
    assert_eq!((&v[..n], n), (&[-2.0, 5.0, 0.0, 7.0][..], 4));
    let big = [u32::MAX, 1, 2, 3];
    unsafe { vertex_attrib_i_v(&mut g, 2, ValueKind::Uint, big.as_ptr()) };
    assert_eq!(get_vertex_attrib_i(&mut g, 2, GL_CURRENT_VERTEX_ATTRIB), Some((big, 4)));
    assert_eq!(current(&mut g, 2).floats().0[0], u32::MAX as f32);
    // A float value read as integers rounds to the nearest.
    state(&mut g, |s| s.vertex_attrib(2, [1.6, -1.6, 0.4, 1.0])).unwrap();
    assert_eq!(get_vertex_attrib_i(&mut g, 2, GL_CURRENT_VERTEX_ATTRIB), Some(([2, -2i32 as u32, 0, 1], 4)));
    // An index past the limit reads nothing.
    assert_eq!(get_vertex_attrib_i(&mut g, MAX, GL_CURRENT_VERTEX_ATTRIB), None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn instanced_draws_send_their_records_and_vertex_state_once() {
    let mut g = es3_program();
    let [pos, i, u] = integer_arrays(&mut g, 4);
    vertex_attrib_divisor(&mut g, 2, 2);
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let vertex: Vec<Command> = sent
        .iter()
        .filter(|c| {
            matches!(
                c,
                Command::AttribPointer(_)
                    | Command::AttribIPointer(_)
                    | Command::AttribEnable { .. }
                    | Command::AttribDivisor { .. }
                    | Command::AttribCurrent { .. }
                    | Command::AttribCurrentI { .. }
            )
        })
        .copied()
        .collect();
    assert_eq!(
        vertex,
        [
            attrib(0, pos, 4, vtx::FLOAT, 16, 0),
            Command::AttribEnable { index: 0, enabled: true },
            int_pointer(1, i, 4, vtx::BYTE, 4, 0),
            Command::AttribEnable { index: 1, enabled: true },
            int_pointer(2, u, 2, vtx::UNSIGNED_SHORT, 4, 0),
            Command::AttribEnable { index: 2, enabled: true },
            Command::AttribDivisor { index: 2, divisor: 2 },
        ]
    );
    assert_eq!(draws(&sent), [Command::DrawInstanced { mode: GL_TRIANGLES_MODE, first: 0, count: 3, instances: 4 }]);
    // Nothing changed: the draw alone, instanced or not.
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 1, 3, 2);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::AttribIPointer(_) | Command::AttribDivisor { .. })), "{sent:?}");
    assert_eq!(
        draws(&sent),
        [
            Command::DrawInstanced { mode: GL_TRIANGLES_MODE, first: 1, count: 3, instances: 2 },
            Command::Draw { mode: GL_TRIANGLES_MODE, first: 0, count: 3 },
        ]
    );
    // A disabled integer input reads its integer current value, sent once.
    enable(&mut g, 1, false);
    vertex_attrib_i(&mut g, 1, ValueKind::Int, [1, 2, 3, 4]);
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, 1);
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, 1);
    let sent = sent_since(&mut g, from);
    let currents: Vec<&Command> = sent.iter().filter(|c| matches!(c, Command::AttribCurrentI { .. })).collect();
    assert_eq!(currents, [&Command::AttribCurrentI { index: 1, unsigned: false, value: [1, 2, 3, 4] }]);
    assert_eq!(draws(&sent).len(), 2);
    // An instance count of 0 draws nothing and is no error.
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(draws(&sent_since(&mut g, from)).is_empty());
    // A negative one is GL_INVALID_VALUE.
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, -1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { draw_elements_instanced(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, [0u8, 1, 2].as_ptr().cast(), -1) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}

#[test]
fn indexed_instanced_draws_send_their_record() {
    let mut g = es3_program();
    integer_arrays(&mut g, 4);
    let indices = element_buffer(&mut g, &[0, 1, 2, 3]);
    let indices = exec(&mut g, indices);
    let from = g.dev.log().len();
    unsafe { draw_elements_instanced(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, 1usize as *const _, 5) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(
        draws(&sent_since(&mut g, from)),
        [Command::DrawIndexedInstanced {
            mode: GL_TRIANGLES_MODE,
            count: 3,
            type_: GL_UNSIGNED_BYTE,
            buffer: indices,
            offset: 1,
            instances: 5
        }]
    );
    // An instance count of 0 draws nothing and is no error.
    let from = g.dev.log().len();
    unsafe { draw_elements_instanced(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, core::ptr::null(), 0) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(draws(&sent_since(&mut g, from)).is_empty());
    // An ES 3.0 draw that is not instanced keeps its ES 2.0 record.
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, core::ptr::null()) };
    assert!(matches!(draws(&sent_since(&mut g, from))[..], [Command::DrawIndexed { count: 3, .. }]));
    assert!(diags().is_empty());
}

#[test]
fn a_client_array_with_a_divisor_stages_the_elements_its_instances_read() {
    let mut g = es3_program();
    integer_arrays(&mut g, 8);
    // Location 1 from client memory: one BYTE x4 element per 2 instances,
    // whatever vertices the draw reads.
    state(&mut g, |s| s.bind_buffer(GL_ARRAY_BUFFER, 0)).unwrap();
    let client: Vec<u8> = (0..32).collect();
    vertex_attrib_i_pointer(&mut g, 1, 4, GL_BYTE, 0, client.as_ptr() as usize);
    vertex_attrib_divisor(&mut g, 1, 2);
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 3, 3, 5);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let staging = sent
        .iter()
        .find_map(|c| match c {
            Command::BufferCreate { buffer } => Some(*buffer),
            _ => None,
        })
        .expect("a staging buffer");
    // ceil(5 / 2) = 3 elements, from element 0 at offset 0, and the integer
    // array of them.
    let staged: Vec<Command> = sent
        .iter()
        .filter(|c| match c {
            Command::BufferData { buffer, .. } | Command::BufferSubData { buffer, .. } => *buffer == staging,
            Command::AttribIPointer(AttribIPointer { index, .. }) => *index == 1,
            _ => false,
        })
        .copied()
        .collect();
    assert_eq!(
        staged,
        [
            Command::BufferData {
                buffer: staging,
                size: 12,
                usage: buf::STREAM_DRAW,
                src: buf::NO_SOURCE,
                target: buf::ARRAY_BUFFER,
                src_offset: 0
            },
            Command::BufferSubData { buffer: staging, offset: 0, size: 12, src: 0, src_offset: 0 },
            int_pointer(1, staging, 4, vtx::BYTE, 4, 0),
        ]
    );
    // A draw that is not instanced reads instance 0: element 0 alone.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 3, 3);
    let sent = sent_since(&mut g, from);
    let element_0 = Command::BufferSubData { buffer: staging, offset: 0, size: 4, src: 0, src_offset: 0 };
    assert!(sent.contains(&element_0), "{sent:?}");
    let uploaded = (client[..12].to_vec(), client[..4].to_vec());
    drop(client);
    finish(&mut g);
    let reads = g.dev.reads();
    assert!(reads.contains(&uploaded.0) && reads.contains(&uploaded.1), "the elements read were uploaded");
    assert!(diags().is_empty());
}

#[test]
fn an_array_with_a_divisor_must_hold_the_elements_its_instances_read() {
    let mut g = es3_program();
    // Four vertices in each buffer: location 2's UNSIGNED_SHORT x2 array
    // holds four elements, enough for 4 instances at divisor 1 or 7 at
    // divisor 2, whatever vertices the draw reads.
    integer_arrays(&mut g, 4);
    vertex_attrib_divisor(&mut g, 2, 1);
    let draw = |g: &mut Gl, first, instances| {
        let from = g.dev.log().len();
        draw_arrays_instanced(g, GL_TRIANGLES_MODE, first, 3, instances);
        assert_eq!(get_error(g), GL_NO_ERROR);
        draws(&sent_since(g, from)).len()
    };
    assert_eq!(draw(&mut g, 0, 4), 1);
    assert_eq!(draw(&mut g, 0, 5), 0, "a fifth instance reads past the buffer");
    let d = diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].contains("attribute 2 reads past the end of buffer"), "{d:?}");
    vertex_attrib_divisor(&mut g, 2, 2);
    assert_eq!(draw(&mut g, 0, 8), 1);
    assert_eq!(draw(&mut g, 0, 9), 0);
    // Vertex arrays are still checked by vertex: location 0 holds four.
    assert_eq!(draw(&mut g, 1, 1), 1);
    assert_eq!(draw(&mut g, 2, 1), 0);
    assert!(diags().is_empty(), "one diagnostic a context");
}

#[test]
fn a_draw_whose_inputs_read_another_kind_is_skipped() {
    let mut g = es3_program();
    integer_arrays(&mut g, 4);
    let draw = |g: &mut Gl| {
        let from = g.dev.log().len();
        draw_arrays_instanced(g, GL_TRIANGLES_MODE, 0, 3, 1);
        assert_eq!(get_error(g), GL_NO_ERROR);
        draws(&sent_since(g, from)).len()
    };
    assert_eq!(draw(&mut g), 1);
    // `a_i` is an ivec4: a float array, an unsigned one or a float current
    // value is another kind, and the draw is skipped with no error.
    state(&mut g, |s| s.vertex_attrib_pointer(1, 4, GL_BYTE, false, 0, 0)).unwrap();
    assert_eq!(draw(&mut g), 0);
    let d = diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].contains("input a_i reads attribute 1 as another kind"), "{d:?}");
    vertex_attrib_i_pointer(&mut g, 1, 4, GL_UNSIGNED_BYTE, 0, 0);
    assert_eq!(draw(&mut g), 0);
    enable(&mut g, 1, false);
    assert_eq!(draw(&mut g), 0, "the initial current value is floats");
    vertex_attrib_i(&mut g, 1, ValueKind::Uint, [0; 4]);
    assert_eq!(draw(&mut g), 0);
    vertex_attrib_i(&mut g, 1, ValueKind::Int, [0; 4]);
    assert_eq!(draw(&mut g), 1);
    // `a_pos` is a vec4: an integer current value is another kind.
    enable(&mut g, 0, false);
    vertex_attrib_i(&mut g, 0, ValueKind::Int, [0; 4]);
    assert_eq!(draw(&mut g), 0);
    state(&mut g, |s| s.vertex_attrib(0, [0.0; 4])).unwrap();
    assert_eq!(draw(&mut g), 1);
    // Location 3 is no input: its kind does not matter.
    vertex_attrib_i(&mut g, 3, ValueKind::Uint, [0; 4]);
    assert_eq!(draw(&mut g), 1);
    assert!(diags().is_empty(), "one diagnostic a context");
}

#[test]
fn each_vertex_array_object_keeps_its_integer_arrays_and_divisors() {
    let mut g = es3_program();
    let buffer = array_buffer(&mut g, &[0; 64]);
    let exec_buffer = exec(&mut g, buffer);
    // `a_u` reads an unsigned current value in both objects below.
    vertex_attrib_i(&mut g, 2, ValueKind::Uint, [0; 4]);
    let array = gen_array(&mut g);
    bind_vertex_array(&mut g, array);
    vertex_attrib_i_pointer(&mut g, 1, 2, GL_INT, 0, 8);
    vertex_attrib_divisor(&mut g, 1, 3);
    // The current value is the context's, not the object's.
    vertex_attrib_i(&mut g, 1, ValueKind::Int, [9, 8, 7, 6]);
    bind_vertex_array(&mut g, 0);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_INTEGER), Some(0));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(0));
    assert_eq!(get_vertex_attrib_i(&mut g, 1, GL_CURRENT_VERTEX_ATTRIB), Some(([9, 8, 7, 6], 4)));
    state(&mut g, |s| s.vertex_attrib_pointer(1, 4, GL_FLOAT, false, 0, 0)).unwrap();
    vertex_attrib_divisor(&mut g, 1, 1);
    bind_vertex_array(&mut g, array);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_INTEGER), Some(1));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(3));
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_TYPE), Some(GL_INT as i32));
    bind_vertex_array(&mut g, 0);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_DIVISOR), Some(1));
    // A draw in the object sends its integer array and divisor.
    bind_vertex_array(&mut g, array);
    enable(&mut g, 1, true);
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let records = [
        int_pointer(1, exec_buffer, 2, vtx::INT, 8, 8),
        Command::AttribEnable { index: 1, enabled: true },
        Command::AttribDivisor { index: 1, divisor: 3 },
    ];
    assert!(records.iter().all(|r| sent.contains(r)), "{sent:?}");
    assert_eq!(draws(&sent).len(), 1);
    // Back on the default object, location 1 is a disabled float array
    // (no divisor is sent for it) and `a_i` reads the current value.
    bind_vertex_array(&mut g, 0);
    let from = g.dev.log().len();
    draw_arrays_instanced(&mut g, GL_TRIANGLES_MODE, 0, 3, 2);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::AttribEnable { index: 1, enabled: false }), "{sent:?}");
    assert!(!sent.iter().any(|c| matches!(c, Command::AttribDivisor { .. })), "{sent:?}");
    assert_eq!(draws(&sent).len(), 1);
    assert!(diags().is_empty());
}
