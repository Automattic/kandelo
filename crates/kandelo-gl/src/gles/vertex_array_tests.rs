//! Vertex array objects over `FakeDevice` (OpenGL ES 3.0.6 §2.10): their
//! names and errors, the state each one keeps (Table 6.2) apart from the
//! context's current values (Table 6.3), what a draw sends after a switch,
//! and the deleted buffers an object not bound keeps alive (Appendix
//! D.1.2).

use super::draw::{draw_arrays, draw_elements};
use super::draw_tests::{GL_TRIANGLES_MODE, array_buffer, attrib, element_buffer, floats, program, sent_since};
use super::es3::GL_VERTEX_ARRAY_BINDING;
use super::tests::{Gl, diags, ints};
use super::*;
use kgpu_stream::vtx;
use std::vec::Vec;

fn gen_array(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_vertex_arrays(g, 1, &mut name) };
    assert_eq!(get_error(g), GL_NO_ERROR);
    name
}

fn delete_array(g: &mut Gl, name: GLuint) {
    unsafe { delete_vertex_arrays(g, 1, &name) };
}

fn delete_buffer(g: &mut Gl, name: GLuint) {
    unsafe { delete_buffers(g, 1, &name) };
}

fn enable(g: &mut Gl, index: GLuint, on: bool) {
    state(g, |s| s.enable_vertex_attrib_array(index, on)).unwrap();
}

/// `glGetVertexAttribiv` of attribute `index`.
fn attr(g: &mut Gl, index: GLuint, pname: GLenum) -> i32 {
    state(g, |s| s.vertex_attrib_query(index, pname)).flatten().expect("a value").integers().0[0]
}

fn current(g: &mut Gl, index: GLuint) -> [f32; 4] {
    let (v, _) = state(g, |s| s.vertex_attrib_query(index, GL_CURRENT_VERTEX_ATTRIB)).flatten().unwrap().floats();
    [v[0], v[1], v[2], v[3]]
}

fn binding(g: &mut Gl) -> i32 {
    ints(g, GL_VERTEX_ARRAY_BINDING)[0]
}

/// Buffer `name`'s executor buffer.
fn exec(g: &mut Gl, name: GLuint) -> u32 {
    with_context(g, |c, _| c.gl.buffer(name).exec().expect("a store")).unwrap()
}

/// The vertex array records in `commands`.
fn attrib_records(commands: &[Command]) -> Vec<Command> {
    commands
        .iter()
        .filter(|c| {
            matches!(c, Command::AttribPointer(_) | Command::AttribEnable { .. } | Command::AttribCurrent { .. })
        })
        .copied()
        .collect()
}

/// The executor buffers `commands` destroy, in order.
fn destroyed(commands: &[Command]) -> Vec<u32> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::BufferDestroy { buffer } => Some(*buffer),
            _ => None,
        })
        .collect()
}

#[test]
fn an_es2_context_refuses_vertex_array_objects() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut name = 7;
    unsafe { gen_vertex_arrays(&mut g, 1, &mut name) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(name, 7, "nothing is written");
    bind_vertex_array(&mut g, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    delete_array(&mut g, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(is_vertex_array(&mut g, 0), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // GL_VERTEX_ARRAY_BINDING is not an ES 2.0 pname.
    assert!(get(&mut g, GL_VERTEX_ARRAY_BINDING).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // ES 2.0's default arrays take client memory, as before.
    let client = [0.0f32; 4];
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, client.as_ptr() as usize);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // And a deleted buffer is unbound from the arrays and destroyed.
    let buffer = array_buffer(&mut g, &floats(&[0.0; 4]));
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    let held = exec(&mut g, buffer);
    let from = g.dev.log().len();
    delete_buffer(&mut g, buffer);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), 0);
    assert_eq!(destroyed(&sent_since(&mut g, from)), [held]);
    assert!(diags().is_empty());
}

#[test]
fn names_are_created_at_first_bind_and_deleting_the_bound_one_binds_zero() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(binding(&mut g), 0);
    assert_eq!(is_vertex_array(&mut g, 0), GL_FALSE, "the default object has no name");
    let mut names = [0; 2];
    unsafe { gen_vertex_arrays(&mut g, -1, names.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { gen_vertex_arrays(&mut g, 2, names.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let [a, b] = names;
    assert!(a != 0 && b != 0 && a != b, "{names:?}");
    // A generated name is no object until it is bound (§2.10).
    assert_eq!(is_vertex_array(&mut g, a), GL_FALSE);
    bind_vertex_array(&mut g, a);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(is_vertex_array(&mut g, a), GL_TRUE);
    assert_eq!(binding(&mut g), a as i32);
    // A name no call returned is GL_INVALID_OPERATION, and binds nothing.
    bind_vertex_array(&mut g, 999);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(binding(&mut g), a as i32);
    // Generated names are not handed out again while in use or reserved.
    let c = gen_array(&mut g);
    assert!(c != a && c != b);
    // Deleting the bound object binds the default one; its name is then
    // unused, so binding it is an error.
    delete_array(&mut g, a);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(binding(&mut g), 0);
    assert_eq!(is_vertex_array(&mut g, a), GL_FALSE);
    bind_vertex_array(&mut g, a);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // Deleting a reserved name frees it.
    delete_array(&mut g, b);
    bind_vertex_array(&mut g, b);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // 0 and unused names are ignored; a negative count is not.
    unsafe { delete_vertex_arrays(&mut g, 3, [0, 999, a].as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    unsafe { delete_vertex_arrays(&mut g, -1, [c].as_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // Deleting an object not bound leaves the binding alone.
    bind_vertex_array(&mut g, c);
    bind_vertex_array(&mut g, 0);
    delete_array(&mut g, c);
    assert_eq!((binding(&mut g), is_vertex_array(&mut g, c)), (0, GL_FALSE));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn each_object_keeps_its_arrays_and_the_context_keeps_current_values() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (a, x) = (array_buffer(&mut g, &floats(&[0.0; 8])), element_buffer(&mut g, &[0; 6]));
    vertex_attrib_pointer(&mut g, 0, 3, GL_FLOAT, false, 12, 0);
    enable(&mut g, 0, true);
    let v = gen_array(&mut g);
    bind_vertex_array(&mut g, v);
    // A new object's state is the initial state (Table 6.2).
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_ENABLED), 0);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_SIZE), 4);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_STRIDE), 0);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), 0);
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [0]);
    // The array buffer binding is the context's, not the object's.
    assert_eq!(ints(&mut g, GL_ARRAY_BUFFER_BINDING), [a as i32]);
    // A current value set in one object is seen from every object.
    state(&mut g, |s| s.vertex_attrib(0, [1.0, 2.0, 3.0, 4.0])).unwrap();
    let b = array_buffer(&mut g, &floats(&[0.0; 8]));
    vertex_attrib_pointer(&mut g, 1, 2, GL_FLOAT, true, 8, 4);
    enable(&mut g, 1, true);
    let y = element_buffer(&mut g, &[0; 6]);
    bind_vertex_array(&mut g, 0);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_ENABLED), 1);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_SIZE), 3);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_STRIDE), 12);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), a as i32);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_ENABLED), 0);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), 0);
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [x as i32]);
    assert_eq!(current(&mut g, 0), [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(ints(&mut g, GL_ARRAY_BUFFER_BINDING), [b as i32]);
    bind_vertex_array(&mut g, v);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_ENABLED), 0);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_ENABLED), 1);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_SIZE), 2);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_STRIDE), 8);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_NORMALIZED), 1);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), b as i32);
    let pointer = state(&mut g, |s| s.vertex_attrib_pointer_query(1, GL_VERTEX_ATTRIB_ARRAY_POINTER)).flatten();
    assert_eq!(pointer, Some(4));
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [y as i32]);
    assert_eq!(current(&mut g, 0), [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn a_draw_after_switching_objects_sends_only_what_differs() {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let a = array_buffer(&mut g, &floats(&[0.0; 12]));
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    enable(&mut g, 0, true);
    let exec_a = exec(&mut g, a);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(
        attrib_records(&sent_since(&mut g, from)),
        [attrib(0, exec_a, 4, vtx::FLOAT, 16, 0), Command::AttribEnable { index: 0, enabled: true }]
    );
    let v = gen_array(&mut g);
    bind_vertex_array(&mut g, v);
    let b = array_buffer(&mut g, &floats(&[0.0; 12]));
    let exec_b = exec(&mut g, b);
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    vertex_attrib_pointer(&mut g, 1, 2, GL_FLOAT, false, 8, 0);
    enable(&mut g, 0, true);
    enable(&mut g, 1, true);
    // Binding encodes nothing; the draw sends the object's arrays.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(
        attrib_records(&sent_since(&mut g, from)),
        [
            attrib(0, exec_b, 4, vtx::FLOAT, 16, 0),
            attrib(1, exec_b, 2, vtx::FLOAT, 8, 0),
            Command::AttribEnable { index: 1, enabled: true },
        ]
    );
    // Back to the default object: its array, location 1 disabled, and
    // location 1's current value, which the executor no longer knows
    // after a draw read the array there.
    bind_vertex_array(&mut g, 0);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(
        attrib_records(&sent_since(&mut g, from)),
        [
            attrib(0, exec_a, 4, vtx::FLOAT, 16, 0),
            Command::AttribEnable { index: 1, enabled: false },
            Command::AttribCurrent { index: 1, value: [0.0, 0.0, 0.0, 1.0] },
        ]
    );
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(attrib_records(&sent_since(&mut g, from)), []);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn an_object_other_than_the_default_refuses_client_arrays() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let client = [0.0f32; 4];
    let address = client.as_ptr() as usize;
    // The default object takes client memory.
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, address);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let v = gen_array(&mut g);
    bind_vertex_array(&mut g, v);
    // §2.9.6: no buffer and a non-NULL pointer, and the array is unchanged.
    vertex_attrib_pointer(&mut g, 0, 2, GL_FLOAT, false, 0, address);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_SIZE), 4);
    // A NULL pointer with no buffer is accepted, and so is a buffer.
    vertex_attrib_pointer(&mut g, 0, 2, GL_FLOAT, false, 0, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let b = array_buffer(&mut g, &floats(&[0.0; 4]));
    vertex_attrib_pointer(&mut g, 0, 2, GL_FLOAT, false, 0, 8);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), b as i32);
}

#[test]
fn a_buffer_an_unbound_object_holds_outlives_its_deletion() {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let v = gen_array(&mut g);
    bind_vertex_array(&mut g, v);
    let a = array_buffer(&mut g, &floats(&[0.0; 12]));
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    enable(&mut g, 0, true);
    let e = element_buffer(&mut g, &[0, 0, 1, 0, 2, 0]);
    let (exec_a, exec_e) = (exec(&mut g, a), exec(&mut g, e));
    // The default object holds `a` too, and loses it at the deletion; `v`,
    // not bound, keeps both buffers.
    bind_vertex_array(&mut g, 0);
    vertex_attrib_pointer(&mut g, 3, 4, GL_FLOAT, false, 0, 0);
    let from = g.dev.log().len();
    delete_buffer(&mut g, a);
    delete_buffer(&mut g, e);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(destroyed(&sent_since(&mut g, from)), []);
    assert_eq!(attr(&mut g, 3, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), 0);
    assert_eq!(ints(&mut g, GL_ARRAY_BUFFER_BINDING), [0]);
    // The names are gone: no buffer, and a second deletion does nothing.
    // `v`'s bindings still refer to the objects by those names.
    assert_eq!((is_buffer(&mut g, a), is_buffer(&mut g, e)), (GL_FALSE, GL_FALSE));
    delete_buffer(&mut g, a);
    bind_vertex_array(&mut g, v);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), a as i32);
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [e as i32]);
    // `v` still draws from both.
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&attrib(0, exec_a, 4, vtx::FLOAT, 16, 0)), "{sent:?}");
    assert!(
        matches!(sent.last(), Some(Command::DrawIndexed { buffer, count: 3, .. }) if *buffer == exec_e),
        "{sent:?}"
    );
    assert_eq!(destroyed(&sent), []);
    // Deleting `v` lets go of both: their executor buffers are destroyed.
    bind_vertex_array(&mut g, 0);
    let from = g.dev.log().len();
    delete_array(&mut g, v);
    let mut gone = destroyed(&sent_since(&mut g, from));
    gone.sort_unstable();
    let mut want = [exec_a, exec_e];
    want.sort_unstable();
    assert_eq!(gone, want);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn an_orphan_is_destroyed_when_its_last_binding_is_replaced() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let v = gen_array(&mut g);
    bind_vertex_array(&mut g, v);
    let a = array_buffer(&mut g, &floats(&[0.0; 4]));
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    vertex_attrib_pointer(&mut g, 1, 4, GL_FLOAT, false, 0, 0);
    let e = element_buffer(&mut g, &[0; 6]);
    let (exec_a, exec_e) = (exec(&mut g, a), exec(&mut g, e));
    bind_vertex_array(&mut g, 0);
    delete_buffer(&mut g, a);
    delete_buffer(&mut g, e);
    bind_vertex_array(&mut g, v);
    // Binding moves the holders, so nothing is let go.
    let from = g.dev.log().len();
    let b = array_buffer(&mut g, &floats(&[0.0; 4]));
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    // Location 1 still holds `a`.
    assert_eq!(destroyed(&sent_since(&mut g, from)), []);
    vertex_attrib_pointer(&mut g, 1, 4, GL_FLOAT, false, 0, 0);
    assert_eq!(destroyed(&sent_since(&mut g, from)), [exec_a]);
    let from = g.dev.log().len();
    bind_buffer(&mut g, GL_ELEMENT_ARRAY_BUFFER, 0);
    assert_eq!(destroyed(&sent_since(&mut g, from)), [exec_e]);
    assert_eq!(attr(&mut g, 1, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), b as i32);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn binding_an_orphans_old_name_makes_a_new_buffer() {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let v = gen_array(&mut g);
    bind_vertex_array(&mut g, v);
    let a = array_buffer(&mut g, &floats(&[0.0; 12]));
    vertex_attrib_pointer(&mut g, 0, 4, GL_FLOAT, false, 0, 0);
    enable(&mut g, 0, true);
    let e = element_buffer(&mut g, &[0, 0, 1, 0, 2, 0]);
    let (exec_a, exec_e) = (exec(&mut g, a), exec(&mut g, e));
    bind_vertex_array(&mut g, 0);
    delete_buffer(&mut g, a);
    delete_buffer(&mut g, e);
    // The deleted name is unused, so binding it creates a buffer (§2.9),
    // which is not the orphan `v` holds.
    bind_buffer(&mut g, GL_ARRAY_BUFFER, a);
    assert_eq!(is_buffer(&mut g, a), GL_TRUE);
    let fresh = floats(&[1.0; 4]);
    unsafe { buffer_data(&mut g, GL_ARRAY_BUFFER, 16, fresh.as_ptr().cast(), GL_STATIC_DRAW) };
    let exec_new = exec(&mut g, a);
    assert_ne!(exec_new, exec_a);
    assert_eq!(state(&mut g, |s| s.buffer(a).size).unwrap(), 16);
    // `v` still reads the orphan, and reports the name it was deleted
    // under, though the new buffer now has it.
    bind_vertex_array(&mut g, v);
    assert_eq!(attr(&mut g, 0, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING), a as i32);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&attrib(0, exec_a, 4, vtx::FLOAT, 16, 0)), "{sent:?}");
    // Binding the element orphan's old name while `v` holds the orphan
    // there replaces it: the orphan is let go, the new buffer bound.
    let from = g.dev.log().len();
    bind_buffer(&mut g, GL_ELEMENT_ARRAY_BUFFER, e);
    assert_eq!(destroyed(&sent_since(&mut g, from)), [exec_e]);
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [e as i32]);
    assert_eq!(is_buffer(&mut g, e), GL_TRUE);
    // Deleting `v` destroys the array orphan, and not the new `a`.
    bind_vertex_array(&mut g, 0);
    let from = g.dev.log().len();
    delete_array(&mut g, v);
    assert_eq!(destroyed(&sent_since(&mut g, from)), [exec_a]);
    assert_eq!(is_buffer(&mut g, a), GL_TRUE);
    assert_eq!(exec(&mut g, a), exec_new);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}
