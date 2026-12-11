//! OpenGL ES 3.0's buffer calls over `FakeDevice` (OpenGL ES 3.0.6
//! §2.10): the general binding points, the read and copy usages, and
//! `glCopyBufferSubData`, with the stores the executor would hold and the
//! driver's copies of them.

use super::draw::draw_elements;
use super::draw_tests::{GL_TRIANGLES_MODE, program, sent_since};
use super::es3::*;
use super::state::GENERAL_BUFFER_TARGETS;
use super::tests::{Gl, ints};
use super::*;
use core::ffi::c_void;
use kgpu_stream::buf;
use std::vec::Vec;

const NULL: *const c_void = core::ptr::null();

pub(super) fn gen_one(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_buffers(g, 1, &mut name) };
    name
}

pub(super) fn bind(g: &mut Gl, target: GLenum, name: GLuint) {
    super::vertex_array::bind_buffer(g, target, name);
}

pub(super) fn data(g: &mut Gl, target: GLenum, bytes: &[u8], usage: GLenum) {
    unsafe { buffer_data(g, target, bytes.len() as GLsizeiptr, bytes.as_ptr().cast(), usage) }
}

/// A new buffer bound to `target` holding `bytes`.
pub(super) fn buffer_with(g: &mut Gl, target: GLenum, bytes: &[u8]) -> GLuint {
    let name = gen_one(g);
    bind(g, target, name);
    data(g, target, bytes, GL_STATIC_DRAW);
    name
}

fn copy(g: &mut Gl, read: GLenum, write: GLenum, read_offset: GLintptr, write_offset: GLintptr, size: GLsizeiptr) {
    copy_buffer_sub_data(g, read, write, read_offset, write_offset, size)
}

/// Buffer `name`'s executor buffer.
pub(super) fn exec(g: &mut Gl, name: GLuint) -> u32 {
    state(g, |s| s.buffer(name).exec().expect("a store")).unwrap()
}

/// Buffer `name`'s contents as the driver holds them, if it does.
pub(super) fn contents(g: &mut Gl, name: GLuint) -> Option<Vec<u8>> {
    state(g, |s| s.buffer(name).contents().map(<[u8]>::to_vec)).unwrap()
}

/// Buffer `name`'s store as the executor holds it once the queued work
/// is submitted.
pub(super) fn gpu_store(g: &mut Gl, name: GLuint) -> Vec<u8> {
    let exec = exec(g, name);
    flush(g);
    g.dev.exec_store(exec).expect("a store the executor holds").to_vec()
}

#[test]
fn general_targets_bind_fill_and_query_in_es3() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut names = Vec::new();
    for (target, binding) in GENERAL_BUFFER_TARGETS {
        assert_eq!(ints(&mut g, binding), [0]);
        let name = buffer_with(&mut g, target, &[1, 2, 3, 4]);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert_eq!(ints(&mut g, binding), [name as i32]);
        unsafe { buffer_sub_data(&mut g, target, 1, 2, [8u8, 9].as_ptr().cast()) };
        assert_eq!(get_buffer_parameter(&mut g, target, GL_BUFFER_SIZE), Some(4));
        assert_eq!(get_buffer_parameter(&mut g, target, GL_BUFFER_USAGE), Some(GL_STATIC_DRAW as GLint));
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert_eq!(gpu_store(&mut g, name), [1, 8, 9, 4]);
        names.push(name);
    }
    // Each target binds its own buffer; the array binding is untouched.
    assert_eq!(ints(&mut g, GL_ARRAY_BUFFER_BINDING), [0]);
    // Deleting a buffer reverts every binding to it (ES 3.0.6 §2.10.1).
    unsafe { delete_buffers(&mut g, 1, &names[2]) };
    for (i, (_, binding)) in GENERAL_BUFFER_TARGETS.into_iter().enumerate() {
        assert_eq!(ints(&mut g, binding), [if i == 2 { 0 } else { names[i] as i32 }]);
    }
    // With 0 bound, the calls on a target are GL_INVALID_OPERATION.
    bind(&mut g, GL_COPY_READ_BUFFER, 0);
    data(&mut g, GL_COPY_READ_BUFFER, &[0], GL_STATIC_DRAW);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn general_targets_are_invalid_enums_in_es2() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    for (target, binding) in GENERAL_BUFFER_TARGETS {
        bind(&mut g, target, name);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        data(&mut g, target, &[0], GL_STATIC_DRAW);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        assert_eq!(get_buffer_parameter(&mut g, target, GL_BUFFER_SIZE), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
        assert!(get(&mut g, binding).is_none());
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    }
    // ES 2.0 has no glCopyBufferSubData.
    copy(&mut g, GL_ARRAY_BUFFER, GL_ARRAY_BUFFER, 0, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn read_and_copy_usages_are_es3_only() {
    let es3_usages = &buf::USAGES[buf::ES2_USAGES..];
    let (mut g, _) = Gl::current_es3(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 4]);
    for &usage in es3_usages {
        let from = g.dev.log().len();
        data(&mut g, GL_ARRAY_BUFFER, &[0; 4], usage);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert_eq!(get_buffer_parameter(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_USAGE), Some(usage as GLint));
        let sent = sent_since(&mut g, from);
        assert!(sent.iter().any(|c| matches!(c, Command::BufferData { usage: u, .. } if *u == usage)), "{sent:?}");
    }
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 4]);
    for &usage in es3_usages {
        data(&mut g, GL_ARRAY_BUFFER, &[0; 4], usage);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    }
    assert_eq!(get_buffer_parameter(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_USAGE), Some(GL_STATIC_DRAW as GLint));
}

#[test]
fn copy_errors_follow_es3() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let a = buffer_with(&mut g, GL_COPY_READ_BUFFER, &[1, 2, 3, 4, 5, 6, 7, 8]);
    let b = buffer_with(&mut g, GL_COPY_WRITE_BUFFER, &[0; 4]);
    flush(&mut g);
    let from = g.dev.log().len();
    let cases: &[(GLenum, GLenum, GLintptr, GLintptr, GLsizeiptr, GLenum)] = &[
        (GL_TEXTURE_2D, GL_COPY_WRITE_BUFFER, 0, 0, 1, GL_INVALID_ENUM),
        (GL_COPY_READ_BUFFER, GL_RENDERBUFFER, 0, 0, 1, GL_INVALID_ENUM),
        (GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, -1, 0, 1, GL_INVALID_VALUE),
        (GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, 0, -1, 1, GL_INVALID_VALUE),
        (GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, 0, 0, -1, GL_INVALID_VALUE),
        // Past the read buffer, and past the write buffer.
        (GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, 5, 0, 4, GL_INVALID_VALUE),
        (GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, 0, 1, 4, GL_INVALID_VALUE),
        // Overlapping ranges of one buffer.
        (GL_COPY_READ_BUFFER, GL_COPY_READ_BUFFER, 0, 3, 4, GL_INVALID_VALUE),
        (GL_COPY_READ_BUFFER, GL_COPY_READ_BUFFER, 3, 0, 4, GL_INVALID_VALUE),
        // Nothing bound to a target.
        (GL_COPY_READ_BUFFER, GL_PIXEL_PACK_BUFFER, 0, 0, 1, GL_INVALID_OPERATION),
        (GL_UNIFORM_BUFFER, GL_COPY_WRITE_BUFFER, 0, 0, 1, GL_INVALID_OPERATION),
    ];
    for &(read, write, ro, wo, size, error) in cases {
        copy(&mut g, read, write, ro, wo, size);
        assert_eq!(get_error(&mut g), error, "{read:#x} {write:#x} {ro} {wo} {size}");
    }
    // Ranges that only touch are no overlap, and the whole store fits.
    copy(&mut g, GL_COPY_READ_BUFFER, GL_COPY_READ_BUFFER, 0, 4, 4);
    copy(&mut g, GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, 4, 0, 4);
    // A zero-size copy, even of overlapping ranges, copies nothing.
    copy(&mut g, GL_COPY_READ_BUFFER, GL_COPY_READ_BUFFER, 2, 2, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent: Vec<Command> = sent_since(&mut g, from);
    let (ea, eb) = (exec(&mut g, a), exec(&mut g, b));
    assert_eq!(
        sent,
        [
            Command::BufferCopy { read: ea, write: ea, read_offset: 0, write_offset: 4, size: 4 },
            Command::BufferCopy { read: ea, write: eb, read_offset: 4, write_offset: 0, size: 4 },
        ]
    );
    assert_eq!(gpu_store(&mut g, a), [1, 2, 3, 4, 1, 2, 3, 4]);
    assert_eq!(gpu_store(&mut g, b), [1, 2, 3, 4]);
}

#[test]
fn copies_keep_the_driver_copies_true() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // An index buffer keeps a shadow; a vertex buffer does not.
    let indices = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &[0, 1, 2, 3, 4, 5]);
    let vertices = buffer_with(&mut g, GL_ARRAY_BUFFER, &[9, 8, 7, 6]);
    assert_eq!(contents(&mut g, vertices), None);
    // Within one buffer, the shadow copies its own bytes.
    bind(&mut g, GL_COPY_WRITE_BUFFER, indices);
    copy(&mut g, GL_ELEMENT_ARRAY_BUFFER, GL_COPY_WRITE_BUFFER, 0, 4, 2);
    assert_eq!(contents(&mut g, indices).unwrap(), [0, 1, 2, 3, 0, 1]);
    // From a buffer with a shadow, the destination's takes the bytes.
    let more = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &[0; 4]);
    bind(&mut g, GL_COPY_READ_BUFFER, indices);
    copy(&mut g, GL_COPY_READ_BUFFER, GL_ELEMENT_ARRAY_BUFFER, 1, 0, 3);
    assert_eq!(contents(&mut g, more).unwrap(), [1, 2, 3, 0]);
    // From one without, the destination's is dropped: only the executor
    // holds the result, and the next indexed draw reads it back.
    bind(&mut g, GL_COPY_READ_BUFFER, vertices);
    copy(&mut g, GL_COPY_READ_BUFFER, GL_ELEMENT_ARRAY_BUFFER, 0, 2, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(contents(&mut g, more), None);
    assert_eq!(gpu_store(&mut g, more), [1, 2, 9, 8]);
    program(&mut g);
    let client = std::vec![0f32; 16 * 4];
    state(&mut g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, client.as_ptr() as usize)).unwrap();
    state(&mut g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, 1 as *const c_void) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(contents(&mut g, more).unwrap(), [1, 2, 9, 8]);
    // The source's shadow is unchanged by the copy.
    assert_eq!(contents(&mut g, indices).unwrap(), [0, 1, 2, 3, 0, 1]);
}

#[test]
fn a_copy_into_widened_indices_patches_them() {
    // An index buffer whose restart-valued indices were widened for a
    // draw keeps its widened copy fresh across a copy from a buffer with
    // a shadow, as across glBufferSubData, and lets it go stale across one
    // from a buffer without.
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let client = std::vec![0f32; 65536 * 4];
    state(&mut g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, client.as_ptr() as usize)).unwrap();
    state(&mut g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    let le = |v: &[u16]| -> Vec<u8> { v.iter().flat_map(|i| i.to_le_bytes()).collect() };
    let source = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &le(&[3, 4]));
    let vertices = buffer_with(&mut g, GL_COPY_READ_BUFFER, &le(&[5, 6]));
    let elements = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &le(&[0, 1, 65535, 2]));
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, NULL) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let widened = |g: &mut Gl| state(g, |s| s.buffer(elements).widened()).unwrap().expect("a widened copy");
    let wide = widened(&mut g).exec;
    bind(&mut g, GL_COPY_WRITE_BUFFER, elements);
    bind(&mut g, GL_ELEMENT_ARRAY_BUFFER, source);
    let reads = g.dev.reads().len();
    let from = g.dev.log().len();
    copy(&mut g, GL_ELEMENT_ARRAY_BUFFER, GL_COPY_WRITE_BUFFER, 2, 0, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let patch = |c: &Command| matches!(c, Command::BufferSubData { buffer, offset: 0, size: 4, .. } if *buffer == wide);
    assert!(sent.iter().any(patch), "{sent:?}");
    assert!(g.dev.reads()[reads..].contains(&4u32.to_le_bytes().to_vec()));
    assert!(widened(&mut g).fresh);
    assert_eq!(gpu_store(&mut g, elements), le(&[4, 1, 65535, 2]));
    copy(&mut g, GL_COPY_READ_BUFFER, GL_COPY_WRITE_BUFFER, 0, 2, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(!widened(&mut g).fresh);
    assert_eq!(contents(&mut g, elements), None);
    assert_eq!(gpu_store(&mut g, elements), le(&[4, 5, 65535, 2]));
    assert_eq!(contents(&mut g, vertices), None);
}
