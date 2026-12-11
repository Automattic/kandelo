//! Indexed draws in an OpenGL ES 3.0 context over `FakeDevice` (OpenGL ES
//! 3.0.6 §2.9.1, §2.9.3): `GL_UNSIGNED_INT` indices, fixed-index
//! primitive restart, `glDrawRangeElements`, and the element limits with
//! `glGetInteger64v`.

use super::draw::{draw_elements, draw_range_elements};
use super::draw_tests::{GL_TRIANGLES_MODE, array_buffer, element_buffer, floats, program, sent_since};
use super::es3::{GL_MAX_ELEMENT_INDEX, GL_MAX_ELEMENTS_INDICES, GL_MAX_ELEMENTS_VERTICES, GL_PRIMITIVE_RESTART_FIXED_INDEX};
use super::state::{MAX_ELEMENTS_INDICES, MAX_ELEMENTS_VERTICES};
use super::tests::{Gl, diags};
use super::*;
use kgpu_stream::draw::UNSIGNED_INT;
use std::vec::Vec;

fn le16(v: &[u16]) -> Vec<u8> {
    v.iter().flat_map(|i| i.to_le_bytes()).collect()
}

fn le32(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|i| i.to_le_bytes()).collect()
}

/// An ES 3.0 context whose program reads `a_pos` (location 0) from a
/// FLOAT buffer of `vertices` vertices, flushed.
fn es3_arrays(vertices: usize) -> Gl {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    array_buffer(&mut g, &floats(&std::vec![0.0; 4 * vertices]));
    state(&mut g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(&mut g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    diags();
    g
}

fn restart(g: &mut Gl, on: bool) {
    state(g, |s| s.enable(GL_PRIMITIVE_RESTART_FIXED_INDEX, on)).unwrap();
}

/// Draws `count` client indices of `type_` from `indices`, and returns the
/// indexed draw it sent (type, count), if any, after checking no GL error.
fn draw(g: &mut Gl, type_: GLenum, count: GLsizei, indices: &[u8]) -> Option<(u32, u32)> {
    let from = g.dev.log().len();
    unsafe { draw_elements(g, GL_TRIANGLES_MODE, count, type_, indices.as_ptr().cast()) };
    assert_eq!(get_error(g), GL_NO_ERROR);
    sent_draw(g, from)
}

/// The indexed draw (type, count) sent since `from` log entries, if any.
fn sent_draw(g: &mut Gl, from: usize) -> Option<(u32, u32)> {
    let sent = sent_since(g, from);
    let draws: Vec<_> = sent
        .iter()
        .filter_map(|c| match *c {
            Command::DrawIndexed { type_, count, .. } => Some((type_, count)),
            _ => None,
        })
        .collect();
    assert!(draws.len() <= 1, "{sent:?}");
    draws.first().copied()
}

#[test]
fn an_es3_context_draws_unsigned_int_indices() {
    let mut g = es3_arrays(8);
    assert_eq!(draw(&mut g, GL_UNSIGNED_INT, 3, &le32(&[0, 7, 3])), Some((UNSIGNED_INT, 3)));
    // From an element buffer, read in place at an aligned offset.
    let indices = element_buffer(&mut g, &le32(&[1, 2, 3, 4]));
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_INT, 4 as *const core::ffi::c_void) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(indices).exec()).flatten();
    let sent = sent_since(&mut g, from);
    assert!(
        sent.iter().any(|c| matches!(*c, Command::DrawIndexed { type_: UNSIGNED_INT, count: 3, offset: 4, buffer, .. }
            if Some(buffer) == exec)),
        "{sent:?}"
    );
    state(&mut g, |s| s.bind_buffer(GL_ELEMENT_ARRAY_BUFFER, 0)).unwrap();
    // An index past the arrays is skipped as any other read past a buffer.
    assert_eq!(draw(&mut g, GL_UNSIGNED_INT, 3, &le32(&[0, 8, 1])), None);
}

#[test]
fn primitive_restart_is_es3_state() {
    let mut g = es3_arrays(3);
    let enabled = |g: &mut Gl| state(g, |s| s.is_enabled(GL_PRIMITIVE_RESTART_FIXED_INDEX)).unwrap();
    assert_eq!(enabled(&mut g), GL_FALSE);
    restart(&mut g, true);
    assert_eq!(enabled(&mut g), GL_TRUE);
    let value = get(&mut g, GL_PRIMITIVE_RESTART_FIXED_INDEX).expect("an ES 3.0 query");
    assert_eq!(value.booleans().0[0], GL_TRUE);
    restart(&mut g, false);
    assert_eq!(enabled(&mut g), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // ES 2.0 has no such capability.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    restart(&mut g2, true);
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
    assert_eq!(enabled(&mut g2), GL_FALSE);
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
}

#[test]
fn restart_on_passes_the_restart_index_and_leaves_it_out_of_the_range() {
    // Three vertices; each type's largest value would read past them as a
    // vertex, but with restart on it only ends a primitive.
    let mut g = es3_arrays(3);
    restart(&mut g, true);
    for (type_, indices) in [
        (GL_UNSIGNED_BYTE, std::vec![0u8, 1, 2, 255, 2, 1, 0]),
        (GL_UNSIGNED_SHORT, le16(&[0, 1, 2, 0xffff, 2, 1, 0])),
        (GL_UNSIGNED_INT, le32(&[0, 1, 2, u32::MAX, 2, 1, 0])),
    ] {
        let reads = g.dev.reads().len();
        let wire = if type_ == GL_UNSIGNED_INT { UNSIGNED_INT } else { type_ };
        assert_eq!(draw(&mut g, type_, 7, &indices), Some((wire, 7)), "{type_:#x}");
        // The indices are uploaded as they are, not widened.
        assert!(g.dev.reads()[reads..].contains(&indices), "{type_:#x}");
    }
    assert!(diags().is_empty());
    // With restart off the same bytes name vertex 255, past the arrays.
    restart(&mut g, false);
    assert_eq!(draw(&mut g, GL_UNSIGNED_BYTE, 7, &[0, 1, 2, 255, 2, 1, 0]), None);
    assert!(diags().iter().any(|d| d.contains("reads past the end")));
}

#[test]
fn restart_off_widens_as_es2_does() {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let client = std::vec![0f32; 256 * 4];
    state(&mut g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, client.as_ptr() as usize)).unwrap();
    state(&mut g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    assert_eq!(draw(&mut g, GL_UNSIGNED_BYTE, 3, &[0, 255, 7]), Some((GL_UNSIGNED_SHORT, 3)));
}

#[test]
fn only_restart_indices_draw_nothing() {
    let mut g = es3_arrays(3);
    restart(&mut g, true);
    assert_eq!(draw(&mut g, GL_UNSIGNED_SHORT, 3, &le16(&[0xffff; 3])), None);
    assert!(diags().is_empty());
}

#[test]
fn the_unsigned_int_restart_value_without_restart_is_skipped() {
    // 2^32 - 1 is past GL_MAX_ELEMENT_INDEX, and WebGL 2 would restart at
    // it, so it cannot be drawn as the vertex a disabled restart makes it.
    let mut g = es3_arrays(3);
    assert_eq!(draw(&mut g, GL_UNSIGNED_INT, 3, &le32(&[0, 1, u32::MAX])), None);
    let reported = diags();
    assert!(reported.iter().any(|d| d.contains("GL_MAX_ELEMENT_INDEX")), "{reported:?}");
    // Once per context.
    assert_eq!(draw(&mut g, GL_UNSIGNED_INT, 3, &le32(&[0, 1, u32::MAX])), None);
    assert!(diags().is_empty());
}

#[test]
fn draw_range_elements_checks_its_range_and_draws() {
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    let indices = [0u8, 1, 2];
    unsafe { draw_range_elements(&mut g2, GL_TRIANGLES_MODE, 0, 2, 3, GL_UNSIGNED_BYTE, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);

    let mut g = es3_arrays(3);
    let from = g.dev.log().len();
    unsafe { draw_range_elements(&mut g, GL_TRIANGLES_MODE, 2, 1, 3, GL_UNSIGNED_BYTE, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(sent_draw(&mut g, from), None);
    unsafe { draw_range_elements(&mut g, GL_TRIANGLES_MODE, 0, 2, 3, GL_FLOAT, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // The range is a hint: indices outside it are drawn, without an error.
    let from = g.dev.log().len();
    unsafe { draw_range_elements(&mut g, GL_TRIANGLES_MODE, 0, 1, 3, GL_UNSIGNED_BYTE, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(sent_draw(&mut g, from), Some((GL_UNSIGNED_BYTE, 3)));
}

#[test]
fn element_limits_and_64_bit_queries() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let max = get_es3(&mut g, GL_MAX_ELEMENT_INDEX).expect("an ES 3.0 query");
    assert_eq!(max.integers64().0[0], 4_294_967_294);
    // glGetIntegerv clamps it (§6.1.2).
    assert_eq!(max.integers().0[0], i32::MAX);
    assert_eq!(get(&mut g, GL_MAX_ELEMENTS_VERTICES).unwrap().integers().0[0], MAX_ELEMENTS_VERTICES);
    assert_eq!(get(&mut g, GL_MAX_ELEMENTS_INDICES).unwrap().integers().0[0], MAX_ELEMENTS_INDICES);
    let (v, n) = get_es3(&mut g, GL_VIEWPORT).unwrap().integers64();
    assert_eq!(&v[..n], &[0, 0, 4, 4]);
    state(&mut g, |s| s.polygon_offset(-2.6, 0.0)).unwrap();
    assert_eq!(get_es3(&mut g, GL_POLYGON_OFFSET_FACTOR).unwrap().integers64().0[0], -3);
    assert_eq!(get_es3(&mut g, 0xdead), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // ES 2.0 has neither the call nor the limits.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(get_es3(&mut g2, GL_VIEWPORT), None);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
    assert_eq!(get(&mut g2, GL_MAX_ELEMENT_INDEX), None);
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
}
