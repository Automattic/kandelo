//! Mapped buffers over `FakeDevice` (OpenGL ES 3.0.6 §2.10.3): the errors
//! of each call, what a view starts with, when its bytes reach the store,
//! and the calls a mapping refuses.

use super::buffer_es3_tests::{bind, buffer_with, contents, data, exec, gpu_store};
use super::draw::{draw_arrays, draw_elements};
use super::draw_tests::{GL_TRIANGLES_MODE, program, sent_since};
use super::es3::*;
use super::tests::Gl;
use super::*;
use crate::kgpu::Call;
use std::vec::Vec;

const READ: GLbitfield = GL_MAP_READ_BIT;
const WRITE: GLbitfield = GL_MAP_WRITE_BIT;

fn map(g: &mut Gl, target: GLenum, offset: GLintptr, length: GLsizeiptr, access: GLbitfield) -> *mut u8 {
    map_buffer_range(g, target, offset, length, access).cast()
}

/// The `length` bytes of a view.
fn view(ptr: *mut u8, length: usize) -> Vec<u8> {
    unsafe { core::slice::from_raw_parts(ptr, length) }.to_vec()
}

fn write(ptr: *mut u8, at: usize, bytes: &[u8]) {
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.add(at), bytes.len()) };
}

fn waits_since(g: &Gl, from: usize) -> usize {
    g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Wait { .. })).count()
}

/// The `BufferSubData` records into buffer `name`'s executor buffer since
/// `from` log entries: (offset, size) each.
fn uploads_since(g: &mut Gl, from: usize, name: GLuint) -> Vec<(u32, u32)> {
    let exec = exec(g, name);
    sent_since(g, from)
        .iter()
        .filter_map(|c| match *c {
            Command::BufferSubData { buffer, offset, size, .. } if buffer == exec => Some((offset, size)),
            _ => None,
        })
        .collect()
}

/// The bound buffer's mapping state: access flags, mapped, length,
/// offset, from `glGetBufferParameteriv`, checked against
/// `glGetBufferParameteri64v`.
fn map_state(g: &mut Gl, target: GLenum) -> [GLint; 4] {
    let pnames = [GL_BUFFER_ACCESS_FLAGS, GL_BUFFER_MAPPED, GL_BUFFER_MAP_LENGTH, GL_BUFFER_MAP_OFFSET];
    pnames.map(|pname| {
        let v = get_buffer_parameter(g, target, pname).expect("a value");
        assert_eq!(get_buffer_parameter64(g, target, pname), Some(GLint64::from(v)));
        v
    })
}

#[test]
fn map_errors_follow_es3() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 8]);
    assert!(map(&mut g, GL_ARRAY_BUFFER, 0, 4, READ).is_null());
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);

    let (mut g, _) = Gl::current_es3(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 8]);
    let cases: &[(GLenum, GLintptr, GLsizeiptr, GLbitfield, GLenum)] = &[
        (GL_TEXTURE_2D, 0, 4, READ, GL_INVALID_ENUM),
        (GL_ARRAY_BUFFER, -1, 4, READ, GL_INVALID_VALUE),
        (GL_ARRAY_BUFFER, 0, -1, READ, GL_INVALID_VALUE),
        (GL_ARRAY_BUFFER, 0, 4, READ | 0x40, GL_INVALID_VALUE),
        (GL_ARRAY_BUFFER, 6, 4, READ, GL_INVALID_VALUE),
        (GL_COPY_READ_BUFFER, 0, 4, READ, GL_INVALID_OPERATION),
        (GL_ARRAY_BUFFER, 0, 0, READ, GL_INVALID_OPERATION),
        (GL_ARRAY_BUFFER, 0, 4, GL_MAP_INVALIDATE_RANGE_BIT, GL_INVALID_OPERATION),
        (GL_ARRAY_BUFFER, 0, 4, READ | GL_MAP_INVALIDATE_RANGE_BIT, GL_INVALID_OPERATION),
        (GL_ARRAY_BUFFER, 0, 4, READ | GL_MAP_INVALIDATE_BUFFER_BIT, GL_INVALID_OPERATION),
        (GL_ARRAY_BUFFER, 0, 4, READ | GL_MAP_UNSYNCHRONIZED_BIT, GL_INVALID_OPERATION),
        (GL_ARRAY_BUFFER, 0, 4, READ | GL_MAP_FLUSH_EXPLICIT_BIT, GL_INVALID_OPERATION),
    ];
    for &(target, offset, length, access, error) in cases {
        assert!(map(&mut g, target, offset, length, access).is_null());
        assert_eq!(get_error(&mut g), error, "{target:#x} {offset} {length} {access:#x}");
    }
    assert_eq!(map_state(&mut g, GL_ARRAY_BUFFER), [0, 0, 0, 0]);
    // The whole store maps, once.
    assert!(!map(&mut g, GL_ARRAY_BUFFER, 0, 8, WRITE | GL_MAP_INVALIDATE_BUFFER_BIT).is_null());
    assert!(map(&mut g, GL_ARRAY_BUFFER, 0, 4, WRITE).is_null());
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn a_read_map_reads_the_range_and_unmaps_without_writing() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // A vertex buffer has no shadow: its bytes come from the executor.
    let vertices = buffer_with(&mut g, GL_ARRAY_BUFFER, &[1, 2, 3, 4, 5, 6, 7, 8]);
    let from = g.dev.log().len();
    let ptr = map(&mut g, GL_ARRAY_BUFFER, 2, 4, READ);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(view(ptr, 4), [3, 4, 5, 6]);
    assert_eq!(waits_since(&g, from), 1);
    assert_eq!(map_state(&mut g, GL_ARRAY_BUFFER), [READ as GLint, 1, 4, 2]);
    assert_eq!(get_buffer_pointer(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_MAP_POINTER), Some(ptr.cast()));
    assert_eq!(get_buffer_pointer(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    let from = g.dev.log().len();
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_TRUE);
    assert_eq!(uploads_since(&mut g, from, vertices), []);
    assert_eq!(map_state(&mut g, GL_ARRAY_BUFFER), [0, 0, 0, 0]);
    assert_eq!(get_buffer_pointer(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_MAP_POINTER), Some(core::ptr::null_mut()));
    // Unmapping a buffer that is not mapped is an error.
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // An index buffer's shadow answers with no wait.
    buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &[9, 8, 7]);
    let from = g.dev.log().len();
    let ptr = map(&mut g, GL_ELEMENT_ARRAY_BUFFER, 1, 2, READ);
    assert_eq!(view(ptr, 2), [8, 7]);
    assert_eq!(waits_since(&g, from), 0);
    assert_eq!(unmap_buffer(&mut g, GL_ELEMENT_ARRAY_BUFFER), GL_TRUE);
}

#[test]
fn a_write_map_uploads_its_range_at_unmap() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let vertices = buffer_with(&mut g, GL_ARRAY_BUFFER, &[1, 2, 3, 4, 5, 6, 7, 8]);
    // Without an invalidate bit the view keeps the bytes the program does
    // not write, so it is read first.
    let from = g.dev.log().len();
    let ptr = map(&mut g, GL_ARRAY_BUFFER, 4, 4, WRITE);
    assert_eq!(waits_since(&g, from), 1);
    write(ptr, 1, &[60]);
    let from = g.dev.log().len();
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_TRUE);
    assert_eq!(uploads_since(&mut g, from, vertices), [(4, 4)]);
    assert_eq!(gpu_store(&mut g, vertices), [1, 2, 3, 4, 5, 60, 7, 8]);
    // An invalidated range is undefined until written: no read.
    for invalidate in [GL_MAP_INVALIDATE_RANGE_BIT, GL_MAP_INVALIDATE_BUFFER_BIT] {
        let from = g.dev.log().len();
        let ptr = map(&mut g, GL_ARRAY_BUFFER, 0, 2, WRITE | invalidate | GL_MAP_UNSYNCHRONIZED_BIT);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert_eq!(waits_since(&g, from), 0);
        write(ptr, 0, &[10, 20]);
        assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_TRUE);
        assert_eq!(uploads_since(&mut g, from, vertices), [(0, 2)]);
    }
    assert_eq!(gpu_store(&mut g, vertices), [10, 20, 3, 4, 5, 60, 7, 8]);
    // An index buffer's shadow follows the upload.
    let indices = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &[0, 1, 2, 3]);
    let ptr = map(&mut g, GL_ELEMENT_ARRAY_BUFFER, 2, 2, READ | WRITE);
    write(ptr, 0, &[5]);
    assert_eq!(unmap_buffer(&mut g, GL_ELEMENT_ARRAY_BUFFER), GL_TRUE);
    assert_eq!(contents(&mut g, indices).unwrap(), [0, 1, 5, 3]);
    assert_eq!(gpu_store(&mut g, indices), [0, 1, 5, 3]);
}

#[test]
fn explicit_flushes_upload_each_range() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let vertices = buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 8]);
    // Not mapped, and in an ES 2.0 context.
    flush_mapped_buffer_range(&mut g, GL_ARRAY_BUFFER, 0, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A mapping without the flush bit refuses flushes.
    map(&mut g, GL_ARRAY_BUFFER, 0, 8, WRITE | GL_MAP_INVALIDATE_RANGE_BIT);
    flush_mapped_buffer_range(&mut g, GL_ARRAY_BUFFER, 0, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_TRUE);
    flush(&mut g);
    // An explicit-flush map reads nothing back: the bytes it does not
    // flush never reach the store.
    let from = g.dev.log().len();
    let ptr = map(&mut g, GL_ARRAY_BUFFER, 2, 6, WRITE | GL_MAP_FLUSH_EXPLICIT_BIT);
    assert_eq!(waits_since(&g, from), 0);
    write(ptr, 0, &[1, 2, 3, 4, 5, 6]);
    let cases: &[(GLintptr, GLsizeiptr, GLenum)] =
        &[(-1, 1, GL_INVALID_VALUE), (0, -1, GL_INVALID_VALUE), (4, 3, GL_INVALID_VALUE), (0, 0, GL_NO_ERROR)];
    for &(offset, length, error) in cases {
        flush_mapped_buffer_range(&mut g, GL_ARRAY_BUFFER, offset, length);
        assert_eq!(get_error(&mut g), error, "{offset} {length}");
    }
    flush_mapped_buffer_range(&mut g, GL_TEXTURE_2D, 0, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    let from = g.dev.log().len();
    flush_mapped_buffer_range(&mut g, GL_ARRAY_BUFFER, 1, 2);
    flush_mapped_buffer_range(&mut g, GL_ARRAY_BUFFER, 5, 1);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(uploads_since(&mut g, from, vertices), [(3, 2), (7, 1)]);
    let from = g.dev.log().len();
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_TRUE);
    assert_eq!(uploads_since(&mut g, from, vertices), []);
    assert_eq!(gpu_store(&mut g, vertices), [0, 0, 0, 2, 3, 0, 0, 6]);

    let (mut g, _) = Gl::current_pbuffer(4, 4);
    flush_mapped_buffer_range(&mut g, GL_ARRAY_BUFFER, 0, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(get_buffer_pointer(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_MAP_POINTER), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
}

#[test]
fn a_mapped_store_refuses_other_use() {
    let (mut g, _) = Gl::current_es3(4, 4);
    program(&mut g);
    let floats = [0u8; 64];
    let vertices = buffer_with(&mut g, GL_ARRAY_BUFFER, &floats);
    state(&mut g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(&mut g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    let indices = buffer_with(&mut g, GL_ELEMENT_ARRAY_BUFFER, &[0, 1, 2]);
    let other = buffer_with(&mut g, GL_COPY_WRITE_BUFFER, &[0; 4]);
    assert!(!map(&mut g, GL_ARRAY_BUFFER, 0, 4, READ).is_null());
    let from = g.dev.log().len();
    unsafe { buffer_sub_data(&mut g, GL_ARRAY_BUFFER, 0, 1, [1u8].as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    copy_buffer_sub_data(&mut g, GL_ARRAY_BUFFER, GL_COPY_WRITE_BUFFER, 0, 0, 4);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    copy_buffer_sub_data(&mut g, GL_COPY_WRITE_BUFFER, GL_ARRAY_BUFFER, 0, 8, 4);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A draw sourcing it through an enabled array.
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(!sent_since(&mut g, from).iter().any(|c| matches!(c, Command::Draw { .. } | Command::DrawIndexed { .. })));
    assert_eq!(unmap_buffer(&mut g, GL_ARRAY_BUFFER), GL_TRUE);
    // A mapped element array buffer stops only indexed draws.
    assert!(!map(&mut g, GL_ELEMENT_ARRAY_BUFFER, 0, 3, READ).is_null());
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A new store unmaps the buffer.
    data(&mut g, GL_ELEMENT_ARRAY_BUFFER, &[2, 1, 0], GL_STATIC_DRAW);
    assert_eq!(map_state(&mut g, GL_ELEMENT_ARRAY_BUFFER)[1], 0);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Deleting a mapped buffer unmaps it: a new buffer under the name is
    // not mapped.
    assert!(!map(&mut g, GL_COPY_WRITE_BUFFER, 0, 4, WRITE).is_null());
    unsafe { delete_buffers(&mut g, 1, &other) };
    bind(&mut g, GL_COPY_WRITE_BUFFER, other);
    assert_eq!(map_state(&mut g, GL_COPY_WRITE_BUFFER), [0, 0, 0, 0]);
    let _ = (vertices, indices);
}

#[test]
fn mapping_queries_are_es3_only() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 4]);
    for pname in [GL_BUFFER_ACCESS_FLAGS, GL_BUFFER_MAPPED, GL_BUFFER_MAP_LENGTH, GL_BUFFER_MAP_OFFSET] {
        assert_eq!(get_buffer_parameter(&mut g, GL_ARRAY_BUFFER, pname), None);
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    }
    assert_eq!(get_buffer_parameter64(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    let (mut g, _) = Gl::current_es3(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 4]);
    assert_eq!(get_buffer_parameter64(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(4));
    assert_eq!(get_buffer_parameter(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_MAP_POINTER), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
}

#[test]
fn a_view_that_cannot_be_allocated_is_out_of_memory() {
    let (mut g, _) = Gl::current_es3(4, 4);
    buffer_with(&mut g, GL_ARRAY_BUFFER, &[0; 4]);
    // Both tries: the first, and the one after reclaiming retired work.
    format::fail_staging(2);
    assert!(map(&mut g, GL_ARRAY_BUFFER, 0, 4, WRITE).is_null());
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(map_state(&mut g, GL_ARRAY_BUFFER)[1], 0);
}
